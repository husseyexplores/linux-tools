#include "monitor.h"

#include "common.h"

#include <arpa/inet.h>
#include <cerrno>
#include <cmath>
#include <csignal>
#include <ctime>
#include <fcntl.h>
#include <netinet/in.h>
#include <spawn.h>
#include <sys/wait.h>
#include <unistd.h>

#include <algorithm>
#include <climits>

extern char **environ;

static const size_t PING_WINDOW = 20;       // probes per check kept for loss / average
static const double PING_TIMEOUT = 2000;    // ms until a probe counts as lost
static const double DNS_INTERVAL = 5000, DNS_TIMEOUT = 2500;
static const double WIFI_INTERVAL = 2000, ROUTE_INTERVAL = 3000;
static const size_t MAX_BATCH = 200000;     // flows per batch accepted from the helper
static const size_t MAX_HELPER_BUF = 8 << 20;
static const char *OTHER_KEY = "\x01other";

// ---------------------------------------------------------------- formatting

std::string fmt_rate(double v, bool bits) {
    if (!(v >= 0) || v > 1e15) v = 0;
    const char *u[] = {bits ? "b/s" : "B/s", bits ? "kb/s" : "KB/s", bits ? "Mb/s" : "MB/s", bits ? "Gb/s" : "GB/s"};
    if (bits) v *= 8;
    int i = 0;
    while (v >= 999.5 && i < 3) v /= 1000, i++;
    char buf[32];
    if (i == 0) snprintf(buf, sizeof buf, "%.0f %s", v, u[i]);
    else snprintf(buf, sizeof buf, v < 9.95 ? "%.1f %s" : "%.0f %s", v, u[i]);
    return buf;
}

std::string fmt_ms(double ms) {
    char buf[32];
    if (ms < 0) return "-";
    snprintf(buf, sizeof buf, ms < 9.95 ? "%.1f ms" : "%.0f ms", ms);
    return buf;
}

size_t Monitor::FlowHash::operator()(const FlowKey &k) const {
    uint64_t h = 1469598103934665603ull;
    auto mix = [&](uint8_t b) { h = (h ^ b) * 1099511628211ull; };
    mix(k.proto);
    mix((uint8_t)k.lport), mix((uint8_t)(k.lport >> 8)), mix((uint8_t)k.rport), mix((uint8_t)(k.rport >> 8));
    for (uint8_t b : k.laddr.b) mix(b);
    for (uint8_t b : k.raddr.b) mix(b);
    return (size_t)h;
}

// ---------------------------------------------------------------- start / stop

void Monitor::start(const Config &cfg, double now) {
    if (running_) return;
    running_ = true;
    cfg_ = cfg;
    me_ = getuid();
    s_ = Snapshot{};
    s_.dns_server = cfg.dns_server.empty() ? system_dns_server() : cfg.dns_server;
    s_.dns.target = s_.dns_server;

    ping_ok_ = pinger_.open();
    ping_errno_ = ping_ok_ ? 0 : errno;
    in_addr a{};
    ping_inet_ = Pinged{};
    ping_router_ = Pinged{};
    s_.internet.target = cfg.ping_host;
    if (inet_pton(AF_INET, cfg.ping_host.c_str(), &a) == 1) ping_inet_.addr = a.s_addr;
    else s_.internet.note = "ping_host: not an IPv4 address";

    spawn_helper();
    s_.mode = hpid_ > 0 ? CAP_STARTING : CAP_TCP;
    refresh_route(now);
    refresh_wifi();
    samples_ = 0;
    tcp_baseline_ = false;
    have_dev_ = false;
    have_retr_ = false;
    prev_fin_t_ = 0;
    iface_rx_acc_ = iface_tx_acc_ = 0;
    t_sample_ = t_ping_ = t_dns_ = now;
    t_wifi_ = now + WIFI_INTERVAL;
    t_route_ = now + ROUTE_INTERVAL;
    refresh_checks();
    changed_ = true;
}

void Monitor::stop() {
    if (!running_) return;
    running_ = false;
    kill_helper();
    dev_.close();
    diag_.close();
    nl_.close();
    pinger_.close();
    dnsq_.close();
    dns_pending_ = false;
    // Give the memory back: nothing of this is needed while the window is hidden.
    std::vector<IfCounters>().swap(ifs_);
    std::vector<Sock>().swap(socks_);
    std::vector<Sock>().swap(cap_socks_);
    std::vector<Pending>().swap(pending_);
    std::vector<uint64_t>().swap(missing_);
    cap_socks_t_ = -1e9;
    last_full_scan_ = -1;
    decltype(prev_tcp_)().swap(prev_tcp_);
    decltype(active_)().swap(active_);
    std::vector<Sock>().swap(active_list_);
    since_full_ = 0;
    decltype(next_tcp_)().swap(next_tcp_);
    decltype(inode_pid_)().swap(inode_pid_);
    decltype(unknown_)().swap(unknown_);
    decltype(pid_name_)().swap(pid_name_);
    decltype(groups_)().swap(groups_);
    decltype(exact_)().swap(exact_);
    decltype(wild_)().swap(wild_);
    std::vector<FlowRec>().swap(batch_);
    std::deque<double>().swap(dns_hist_);
    fast_ping_ = false;
    std::vector<double>().swap(inet_rtts_);
    ping_router_ = Pinged{};
    ping_inet_ = Pinged{};
    s_ = Snapshot{};
}

// ---------------------------------------------------------------- the capture helper

void Monitor::spawn_helper() {
    std::string path;
    const char *env = getenv("QNET_CAP");  // for testing a build that isn't installed
    if (env && *env == '/') path = env;
    else {
        char exe[4096];
        ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
        if (n <= 0) return helper_failed(ENOENT);
        exe[n] = 0;
        char *slash = strrchr(exe, '/');
        if (!slash) return helper_failed(ENOENT);
        slash[1] = 0;
        path = std::string(exe) + "qnet-cap";
    }
    if (access(path.c_str(), X_OK) != 0) return helper_failed(ENOENT);
    int in[2], out[2];
    if (pipe2(in, O_CLOEXEC) != 0) return helper_failed(errno);
    if (pipe2(out, O_CLOEXEC) != 0) {
        close(in[0]);
        close(in[1]);
        return helper_failed(errno);
    }
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_adddup2(&fa, in[0], 0);
    posix_spawn_file_actions_adddup2(&fa, out[1], 1);
    char arg0[] = "qnet-cap";
    char *argv[] = {arg0, nullptr};
    pid_t pid = -1;
    int rc = posix_spawn(&pid, path.c_str(), &fa, nullptr, argv, environ);
    posix_spawn_file_actions_destroy(&fa);
    close(in[0]);
    close(out[1]);
    if (rc != 0) {
        close(in[1]);
        close(out[0]);
        return helper_failed(rc);
    }
    hpid_ = pid;
    hin_ = in[1];
    hout_ = out[0];
    fcntl(hin_, F_SETFL, fcntl(hin_, F_GETFL) | O_NONBLOCK);
    fcntl(hout_, F_SETFL, fcntl(hout_, F_GETFL) | O_NONBLOCK);
    batch_baseline_ = true;
    tick_pending_ = false;
    hbuf_.clear();
}

void Monitor::kill_helper() {
    if (hin_ >= 0) close(hin_);
    if (hout_ >= 0) close(hout_);
    hin_ = hout_ = -1;
    if (hpid_ > 0) {
        // It exits by itself when its stdin closes (well under a millisecond). Wait briefly
        // (QNET_CAP_GRACE ms when testing it under valgrind), then make sure.
        const char *g = getenv("QNET_CAP_GRACE");
        int grace = g ? std::clamp(atoi(g), 0, 60000) : 200;
        bool gone = false;
        for (int waited = 0; waited <= grace && !gone; waited += 2) {
            pid_t r = waitpid(hpid_, nullptr, WNOHANG);
            gone = r == hpid_ || (r < 0 && errno != EINTR);
            if (!gone) usleep(2000);
        }
        if (!gone) {
            kill(hpid_, SIGKILL);
            while (waitpid(hpid_, nullptr, 0) < 0 && errno == EINTR) {
            }
        }
    }
    hpid_ = -1;
    tick_pending_ = false;
    std::string().swap(hbuf_);
    batch_.clear();
}

void Monitor::helper_failed(int err) {
    kill_helper();
    tcp_baseline_ = s_.mode == CAP_ALL ? false : tcp_baseline_;  // counters weren't followed while capturing
    s_.mode = CAP_TCP;
    s_.cap_error = err ? err : EIO;
    changed_ = true;
}

void Monitor::read_helper(double now) {
    char buf[65536];
    for (;;) {
        ssize_t n = read(hout_, buf, sizeof buf);
        if (n < 0) {
            if (errno == EINTR) continue;
            if (errno == EAGAIN || errno == EWOULDBLOCK) break;
            return helper_failed(errno);
        }
        if (n == 0) return helper_failed(s_.mode == CAP_STARTING ? EPERM : EPIPE);  // it exited
        hbuf_.append(buf, (size_t)n);
        if (hbuf_.size() > MAX_HELPER_BUF) return helper_failed(EPROTO);
    }
    size_t off = 0;
    while (hout_ >= 0 && hbuf_.size() - off >= sizeof(qc_rec)) {
        qc_rec r;
        memcpy(&r, hbuf_.data() + off, sizeof r);
        off += sizeof r;
        switch (r.kind) {
        case QC_HELLO:
            if (r.rx == 0) {
                s_.mode = CAP_ALL;
                s_.cap_error = 0;
                changed_ = true;
            } else return helper_failed((int)std::min<uint64_t>(r.rx, INT_MAX));
            break;
        case QC_FLOW4:
        case QC_FLOW6:
            if (batch_.size() < MAX_BATCH) {
                FlowRec f;
                f.k.proto = r.proto;
                f.k.lport = r.lport;
                f.k.rport = r.rport;
                memcpy(f.k.laddr.b, r.laddr, 16);
                memcpy(f.k.raddr.b, r.raddr, 16);
                f.rx = r.rx;
                f.tx = r.tx;
                batch_.push_back(f);
            } else batch_overflow_ += r.rx + r.tx;
            break;
        case QC_STATS: s_.cap_drops = r.rx; break;
        case QC_END:
            batch_overflow_ += r.rx + r.tx;
            apply_batch(now);
            break;
        default: return helper_failed(EPROTO);
        }
    }
    if (hout_ >= 0) hbuf_.erase(0, off);
}

// ---------------------------------------------------------------- attribution

Monitor::Group &Monitor::other_group() {
    Group &g = groups_[OTHER_KEY];
    g.other = true;
    g.own = false;
    g.name = s_.mode == CAP_ALL ? "other traffic" : "other (UDP, system)";
    return g;
}

// Finds the processes owning the sockets in `inodes` that aren't known yet. The processes that
// already carry traffic are looked at first (a browser opening another connection), one at a time
// until every socket is found; all processes only if that fails: at once the first time, then
// at most every 5 s for a busy socket and every 15 s for a quiet one.
void Monitor::resolve(std::vector<std::pair<uint64_t, double>> &inodes, double now) {
    // Only sockets that moved real data are worth a search: short-lived ones (a DNS lookup over
    // TCP, a tracking pixel) would otherwise cost a scan every second for nothing.
    missing_.clear();
    bool big = false;
    for (auto &[ino, bytes] : inodes)
        if (ino && bytes >= 256 && !inode_pid_.count(ino)) {
            auto u = unknown_.find(ino);
            if (u != unknown_.end() && now - u->second < 60000) continue;
            missing_.push_back(ino);
            big |= bytes >= 8192;
        }
    if (missing_.empty()) return;
    std::sort(missing_.begin(), missing_.end());
    missing_.erase(std::unique(missing_.begin(), missing_.end()), missing_.end());
    auto all_found = [&] {
        missing_.erase(std::remove_if(missing_.begin(), missing_.end(), [&](uint64_t i) { return inode_pid_.count(i) > 0; }),
                       missing_.end());
        return missing_.empty();
    };
    std::vector<std::pair<double, int>> hot;
    for (auto &kv : groups_)
        if (kv.second.own)
            for (int pid : kv.second.last_pids) hot.emplace_back(kv.second.down + kv.second.up, pid);
    std::sort(hot.begin(), hot.end(), [](auto &a, auto &b) { return a.first > b.first; });
    int tried = 0;
    for (size_t i = 0; i < hot.size() && tried < 32; i++) {
        bool dup = false;
        for (size_t k = 0; k < i; k++) dup |= hot[k].second == hot[i].second;
        if (dup) continue;
        tried++;
        scan_pid_sockets(hot[i].second, inode_pid_);
        if (all_found()) return;
    }
    if (last_full_scan_ < 0 || now - last_full_scan_ >= (big ? 5000 : 15000)) {
        scan_socket_inodes(inode_pid_);
        last_full_scan_ = now;
        for (auto it = unknown_.begin(); it != unknown_.end();) it = now - it->second >= 60000 ? unknown_.erase(it) : std::next(it);
        pid_name_.clear();  // pids may have been reused since the last scan
        if (all_found()) return;
    }
    // Not found anywhere: a process whose fds we can't read (another user's, or one that made
    // itself undumpable). Don't search for it again for a minute.
    if (unknown_.size() > 4096) unknown_.clear();
    for (uint64_t ino : missing_) unknown_[ino] = now;
}

Monitor::Group &Monitor::group_for(uint32_t uid, uint64_t inode) {
    if (inode == 0) return other_group();
    if (uid == me_ || me_ == 0) {
        auto it = inode_pid_.find(inode);
        if (it != inode_pid_.end()) {
            int pid = it->second;
            auto nm = pid_name_.find(pid);
            if (nm == pid_name_.end()) nm = pid_name_.emplace(pid, proc_name(pid)).first;
            Group &g = groups_["p" + nm->second];
            if (g.name.empty()) g.name = nm->second;
            if (std::find(g.pids.begin(), g.pids.end(), pid) == g.pids.end() && g.pids.size() < 256) g.pids.push_back(pid);
            return g;
        }
        if (uid == me_) return other_group();  // closed or handed off before we could look
    }
    Group &g = groups_["u" + std::to_string(uid)];
    if (g.name.empty()) {
        auto un = user_names_.find(uid);
        if (un == user_names_.end()) un = user_names_.emplace(uid, user_name(uid)).first;
        g.name = un->second;
        g.own = false;
    }
    return g;
}

void Monitor::attribute_all(std::vector<Pending> &items, double now) {
    std::vector<std::pair<uint64_t, double>> own;
    for (const Pending &p : items)
        if (p.uid == me_ || me_ == 0) own.emplace_back(p.inode, p.rx + p.tx);
    resolve(own, now);
    for (const Pending &p : items) {
        Group &g = group_for(p.uid, p.inode);
        g.acc_rx += p.rx;
        g.acc_tx += p.tx;
    }
    items.clear();
}

void Monitor::index_socks() {
    exact_.clear();
    wild_.clear();
    for (size_t i = 0; i < cap_socks_.size(); i++) {
        const Sock &k = cap_socks_[i];
        if (k.raddr.is_any() && k.rport == 0) wild_[(uint32_t)k.proto << 16 | k.lport].push_back(i);
        else exact_.emplace(FlowKey{k.proto, k.lport, k.rport, k.laddr, k.raddr}, i);
    }
}

const Sock *Monitor::match(const FlowKey &k) const {
    auto it = exact_.find(k);
    if (it != exact_.end()) return &cap_socks_[it->second];
    const Sock *sk = nullptr;
    auto w = wild_.find((uint32_t)k.proto << 16 | k.lport);
    if (w != wild_.end())
        for (size_t i : w->second) {
            const Sock &c = cap_socks_[i];
            if (c.laddr == k.laddr) return &c;  // a socket bound to this address beats a wildcard one
            if (c.laddr.is_any()) sk = &c;
        }
    return sk;
}

void Monitor::apply_batch(double now) {
    tick_pending_ = false;
    if (batch_baseline_) {  // flows since the helper started: only marks the start
        batch_baseline_ = false;
        batch_.clear();
        batch_overflow_ = 0;
        prev_fin_t_ = tick_t_;
        return;
    }
    // The socket table is dumped again only when a flow has no socket in it (a new connection),
    // or every 10 s, so a steady download costs no netlink dumps at all.
    bool fresh = false;
    auto refresh = [&] {
        if (diag_.dump(cap_socks_, true)) cap_socks_t_ = now;
        else cap_socks_.clear();
        index_socks();
        fresh = true;
    };
    if (now - cap_socks_t_ > 10000) refresh();
    for (const FlowRec &f : batch_) {
        const Sock *sk = match(f.k);
        bool has_ports = (f.k.proto == IPPROTO_TCP || f.k.proto == IPPROTO_UDP) && f.k.lport;
        if (!sk && has_ports && !fresh) {
            refresh();
            sk = match(f.k);
        }
        if (sk) pending_.push_back({sk->uid, sk->inode, (double)f.rx, (double)f.tx});
        else {
            Group &o = other_group();
            o.acc_rx += (double)f.rx;
            o.acc_tx += (double)f.tx;
        }
    }
    attribute_all(pending_, now);
    if (batch_overflow_) other_group().acc_rx += (double)batch_overflow_;
    batch_overflow_ = 0;
    batch_.clear();
    double dt = (tick_t_ - prev_fin_t_) / 1000;
    prev_fin_t_ = tick_t_;
    finalize(dt, false, now);
}

void Monitor::finalize(double dt, bool tcp_mode, double now) {
    if (dt < 0.05) {
        for (auto &kv : groups_) kv.second.acc_rx = kv.second.acc_tx = 0, kv.second.pids.clear();
        iface_rx_acc_ = iface_tx_acc_ = 0;
        return;
    }
    if (tcp_mode) {  // what the interface carried that no TCP socket accounts for
        double rx = 0, tx = 0;
        for (auto &kv : groups_)
            if (!kv.second.other) rx += kv.second.acc_rx, tx += kv.second.acc_tx;
        // A connection first seen by a full dump brings all its bytes so far at once (it may have
        // started a few samples ago). Processes can't have moved more than the interface did, so
        // scale such an interval down to it (headers make the interface count a bit higher).
        auto cap = [&](double sum, double iface, double Group::*acc) {
            if (sum <= iface * 1.02 || sum <= 0) return;
            double k = iface / sum;
            for (auto &kv : groups_)
                if (!kv.second.other) kv.second.*acc *= k;
        };
        cap(rx, iface_rx_acc_, &Group::acc_rx);
        cap(tx, iface_tx_acc_, &Group::acc_tx);
        rx = std::min(rx, iface_rx_acc_);
        tx = std::min(tx, iface_tx_acc_);
        Group &o = other_group();
        o.acc_rx = std::max(0.0, iface_rx_acc_ - rx);
        o.acc_tx = std::max(0.0, iface_tx_acc_ - tx);
    }
    iface_rx_acc_ = iface_tx_acc_ = 0;
    const double a = 0.6;  // weight of the newest interval: responsive, still not jumpy
    for (auto it = groups_.begin(); it != groups_.end();) {
        Group &g = it->second;
        double rx = g.acc_rx / dt, tx = g.acc_tx / dt;
        g.down = g.rated ? a * rx + (1 - a) * g.down : rx;
        g.up = g.rated ? a * tx + (1 - a) * g.up : tx;
        g.rated = true;
        if (g.acc_rx + g.acc_tx > 0) {
            g.last_active = now;
            if (!g.pids.empty()) g.last_pids = g.pids;
        }
        g.acc_rx = g.acc_tx = 0;
        g.pids.clear();
        if (g.down < 1) g.down = 0;
        if (g.up < 1) g.up = 0;
        if (g.down + g.up == 0 && now - g.last_active > 10000) it = groups_.erase(it);
        else ++it;
    }
    s_.procs.clear();
    for (auto &kv : groups_) {
        const Group &g = kv.second;
        bool show = g.other ? g.down + g.up >= 512 : (g.down + g.up >= 1 || now - g.last_active < 3000);
        if (!show) continue;
        ProcRow r;
        r.key = kv.first;
        r.name = g.name;
        r.pids = g.last_pids;
        r.own = g.own && !g.other;
        r.other = g.other;
        r.down = g.down;
        r.up = g.up;
        s_.procs.push_back(std::move(r));
    }
    std::sort(s_.procs.begin(), s_.procs.end(), [](const ProcRow &x, const ProcRow &y) {
        if (x.other != y.other) return y.other;
        if (x.down + x.up != y.down + y.up) return x.down + x.up > y.down + y.up;
        return x.name < y.name;
    });
    diagnose();
    changed_ = true;
}

// ---------------------------------------------------------------- sampling

void Monitor::sample(double now) {
    samples_++;
    bool found = false;
    if (s_.connected && dev_.read(ifs_)) {
        for (const IfCounters &c : ifs_) {
            if (c.name != s_.ifname) continue;
            found = true;
            if (have_dev_) {
                double drx = c.rx >= prev_rx_ ? (double)(c.rx - prev_rx_) : 0;
                double dtx = c.tx >= prev_tx_ ? (double)(c.tx - prev_tx_) : 0;
                double dt = (now - prev_dev_t_) / 1000;
                iface_rx_acc_ += drx;
                iface_tx_acc_ += dtx;
                if (dt > 0.05) {
                    s_.down = drx / dt;
                    s_.up = dtx / dt;
                    s_.have_rate = true;
                }
            }
            prev_rx_ = c.rx;
            prev_tx_ = c.tx;
            prev_dev_t_ = now;
            have_dev_ = true;
            break;
        }
    }
    if (!found) {
        have_dev_ = false;
        s_.down = s_.up = 0;
    }
    if (samples_ > 1) {
        s_.hist_down.push_back((float)s_.down);
        s_.hist_up.push_back((float)s_.up);
        while (s_.hist_down.size() > (size_t)cfg_.history) s_.hist_down.pop_front();
        while (s_.hist_up.size() > (size_t)cfg_.history) s_.hist_up.pop_front();
    }

    // TCP counters. Walking every socket in the kernel (a dump) costs milliseconds, so it runs
    // every third sample to find new connections; in between, only the sockets that moved data in
    // the last 10 s are asked for, by id. Capture mode keeps its own table (apply_batch).
    bool capture = s_.mode == CAP_ALL;
    bool ok = true, full = false;
    socks_.clear();
    if (!capture) {
        full = !tcp_baseline_ || ++since_full_ >= 3;
        if (!full) {
            active_list_.clear();
            for (auto it = active_.begin(); it != active_.end();) {
                if (now - it->second.t > 10000) it = active_.erase(it);
                else active_list_.push_back(it->second.s), ++it;
            }
            if (!diag_.query(active_list_, socks_)) full = true;
        }
        if (full) {
            ok = diag_.dump(socks_, false);
            since_full_ = 0;
        }
    }
    if (full || capture) next_tcp_.clear();
    else next_tcp_ = prev_tcp_;  // sockets not asked about keep their last counters
    for (const Sock &k : socks_) {
        if (!k.have_bytes || k.laddr.is_loopback()) continue;  // loopback never touches the interface
        next_tcp_[k.cookie] = {k.rx, k.tx};
        if (capture) continue;
        if (!tcp_baseline_) {  // the first dump: every socket may be the busy one
            active_[k.cookie] = {k, now};
            continue;
        }
        uint64_t drx = k.rx, dtx = k.tx;  // a socket new since the last sample: all of it is new
        auto it = prev_tcp_.find(k.cookie);
        if (it != prev_tcp_.end()) {
            drx = k.rx >= it->second.first ? k.rx - it->second.first : 0;
            dtx = k.tx >= it->second.second ? k.tx - it->second.second : 0;
        }
        if (drx || dtx) {
            pending_.push_back({k.uid, k.inode, (double)drx, (double)dtx});
            active_[k.cookie] = {k, now};
        }
    }
    if (full)  // forget active sockets that closed
        for (auto it = active_.begin(); it != active_.end();) it = next_tcp_.count(it->first) ? std::next(it) : active_.erase(it);
    attribute_all(pending_, now);
    prev_tcp_.swap(next_tcp_);
    bool had_baseline = tcp_baseline_;
    tcp_baseline_ = ok && !capture;

    if (hin_ >= 0 && !tick_pending_) {  // ask the helper for the flows since the last batch
        if (write(hin_, "t", 1) == 1) {
            tick_pending_ = true;
            tick_t_ = now;
        }
    }
    if (!capture) {
        double dt = prev_fin_t_ > 0 && had_baseline ? (now - prev_fin_t_) / 1000 : 0;
        prev_fin_t_ = now;
        if (dt > 0) finalize(dt, true, now);
        else {
            for (auto &kv : groups_) kv.second.acc_rx = kv.second.acc_tx = 0, kv.second.pids.clear();
            iface_rx_acc_ = iface_tx_acc_ = 0;
        }
    }
    changed_ = true;
}

void Monitor::refresh_route(double now) {
    Route r = read_default_route();
    if (!r.ok) {
        bool was = s_.connected;
        s_.connected = false;
        s_.ifname.clear();
        s_.ip4.clear();
        s_.ip6.clear();
        s_.gw.clear();
        s_.wireless = false;
        s_.wifi = Wifi{};
        ping_router_ = Pinged{};
        s_.router = Check{};
        have_dev_ = false;
        if (was) changed_ = true;
        diagnose();
        return;
    }
    if (r.ifname != s_.ifname) {
        have_dev_ = false;
        have_retr_ = false;
        s_.retry_pct = -1;
        t_wifi_ = now;  // look at the new link right away
    }
    s_.connected = true;
    s_.ifname = r.ifname;
    s_.gw = r.gw;
    IfInfo inf = read_if_info(r.ifname);
    s_.ip4 = inf.ip4;
    s_.ip6 = inf.ip6;
    s_.prefix4 = inf.prefix4;
    s_.wireless = inf.wireless;
    s_.speed = inf.speed;
    ifindex_ = inf.ifindex;
    if (r.gw4 != ping_router_.addr) {
        ping_router_ = Pinged{};
        ping_router_.addr = r.gw4;
        s_.router = Check{};
        t_ping_ = now;
    }
    s_.router.target = r.gw;
    if (!r.gw.empty() && !r.gw4) s_.router.note = "IPv6 router: not probed";
}

void Monitor::refresh_wifi() {
    if (!s_.connected || !s_.wireless) {
        s_.wifi = Wifi{};
        return;
    }
    nl_.query(ifindex_, s_.ifname, s_.wifi);
    const Wifi &w = s_.wifi;
    if (w.have_retries) {
        if (have_retr_ && w.tx_packets >= prev_txp_ && w.tx_retries >= prev_retr_) {
            uint32_t dp = w.tx_packets - prev_txp_, dr = w.tx_retries - prev_retr_;
            if (dp >= 50) s_.retry_pct = std::min(100.0, 100.0 * dr / dp);  // too few packets say nothing
        }
        prev_txp_ = w.tx_packets;
        prev_retr_ = w.tx_retries;
        have_retr_ = true;
    }
}

// ---------------------------------------------------------------- health checks

void Monitor::send_pings(double now) {
    int fewest = INT_MAX;
    for (Pinged *p : {&ping_router_, &ping_inet_}) {
        if (!p->addr || !ping_ok_) continue;
        uint16_t seq = ++seq_;
        p->win.push_back({seq, now, 0, -1});
        while (p->win.size() > PING_WINDOW) p->win.pop_front();
        p->count++;
        fewest = std::min(fewest, p->count);
        if (!pinger_.send(p->addr, seq, p->win.back().sent_real)) p->win.back().rtt = -2;  // e.g. no route: lost
    }
    t_ping_ = now + (fewest < 4 || fast_ping_ ? 250 : 1000);  // a fast start, so numbers show within a second
    refresh_checks();
}

void Monitor::on_ping_reply(uint32_t src, uint16_t seq, double recv_real) {
    for (Pinged *p : {&ping_router_, &ping_inet_}) {
        if (!p->addr || p->addr != src) continue;
        for (Probe &pr : p->win)
            if (pr.seq == seq && pr.rtt == -1) {
                pr.rtt = std::clamp(recv_real - pr.sent_real, 0.0, PING_TIMEOUT);
                if (fast_ping_ && p == &ping_inet_ && inet_rtts_.size() < 1000) inet_rtts_.push_back(pr.rtt);
            }
    }
}

void Monitor::set_fast_ping(bool on, double now) {
    if (on == fast_ping_) return;
    fast_ping_ = on;
    inet_rtts_.clear();
    if (on) t_ping_ = std::min(t_ping_, now);
    else {
        // The probes sent while the speed test filled the link say nothing about it now: start
        // the checks over (with their quick first burst) instead of showing "slow" for 20 s.
        for (Pinged *p : {&ping_router_, &ping_inet_}) {
            p->win.clear();
            p->count = 0;
        }
        t_ping_ = now;
        refresh_checks();
        changed_ = true;
    }
}

bool Monitor::expire(double now) {
    bool any = false;
    for (Pinged *p : {&ping_router_, &ping_inet_})
        for (Probe &pr : p->win)
            if (pr.rtt == -1 && now - pr.sent > PING_TIMEOUT) {
                pr.rtt = -2;
                any = true;
            }
    if (dns_pending_ && now - dns_sent_ > DNS_TIMEOUT) {
        dnsq_.close();
        dns_pending_ = false;
        dns_result(-1, false);
        any = true;
    }
    return any;
}

void Monitor::update_check(Check &c, const Pinged &p) {
    if (!p.addr) return;
    if (!ping_ok_) {
        c.note = ping_errno_ == EACCES || ping_errno_ == EPERM ? "ping not allowed" : "ping unavailable";
        c.level = -1;
        return;
    }
    c.note.clear();
    int done = 0, lost = 0, ok = 0;
    double sum = 0, jit = 0, prev = -1, last = -1;
    int njit = 0;
    for (const Probe &pr : p.win) {
        if (pr.rtt == -1) continue;
        done++;
        if (pr.rtt < 0) {
            lost++;
            continue;
        }
        ok++;
        sum += pr.rtt;
        if (prev >= 0) jit += std::fabs(pr.rtt - prev), njit++;
        prev = last = pr.rtt;
    }
    c.done = done;
    c.lost = lost;
    c.avg = ok ? sum / ok : -1;
    c.jitter = njit ? jit / njit : -1;
    c.last = last;
    if (done < 2) c.level = -1;
    else {
        double loss = 100.0 * lost / done;
        bool router = &c == &s_.router;
        double slow = router ? 30 : 150, shaky = router ? 20 : 40;
        if (loss >= 50) c.level = 2;
        else if (loss >= (router ? 10 : 5) || c.avg > slow || c.jitter > shaky) c.level = 1;
        else c.level = 0;
    }
}

void Monitor::start_dns(double now) {
    if (dns_pending_) return;
    if (s_.dns_server.empty()) {
        s_.dns.note = "no DNS server found";
        return;
    }
    if (!dnsq_.start(s_.dns_server, cfg_.dns_name, dns_sent_real_)) {
        dns_result(-1, false);
        s_.dns.note = "can't query (dns_server / dns_name?)";
        return;
    }
    dns_pending_ = true;
    dns_sent_ = now;
}

void Monitor::dns_result(double ms, bool ok) {
    dns_hist_.push_back(ok ? ms : -1);
    while (dns_hist_.size() > 4) dns_hist_.pop_front();
    Check &c = s_.dns;
    c.done = (int)dns_hist_.size();
    c.lost = 0;
    double sum = 0;
    int n = 0;
    for (double v : dns_hist_) {
        if (v < 0) c.lost++;
        else sum += v, n++;
    }
    c.last = ok ? ms : -1;
    c.avg = n ? sum / n : -1;
    c.note = ok ? "" : "no answer";
    bool prev_failed = dns_hist_.size() >= 2 && dns_hist_[dns_hist_.size() - 2] < 0;
    if (!ok) c.level = prev_failed ? 2 : 1;
    else c.level = ms > 300 ? 1 : 0;
    refresh_checks();
    changed_ = true;
}

// Redraws for new round-trip times ride along with the next sample (once a second); only a change
// a reader would act on (a status, the hint, the first numbers) asks for one right away.
void Monitor::refresh_checks() {
    auto sig = [&] {
        std::string g;
        for (const Check *c : {&s_.router, &s_.internet, &s_.dns})
            g += std::to_string(c->level) + (c->avg < 0 ? "-" : "+") + c->note + "|";
        return g + std::to_string(s_.hint_level) + s_.hint;
    };
    std::string before = sig();
    update_check(s_.router, ping_router_);
    update_check(s_.internet, ping_inet_);
    // Many routers don't answer ping. If the internet answers, that's what's going on.
    if (s_.router.done >= 4 && s_.router.lost == s_.router.done && s_.internet.level == 0) {
        s_.router.level = -1;
        s_.router.note = "no ping reply";
    }
    diagnose();
    if (sig() != before) changed_ = true;
}

// ---------------------------------------------------------------- the hint

void Monitor::diagnose() {
    auto set = [&](int lvl, std::string t) {
        s_.hint_level = lvl;
        s_.hint = std::move(t);
    };
    const Check &r = s_.router, &i = s_.internet, &d = s_.dns;
    char b[160];
    // The busiest process, if one dominates a busy link (a common cause of "slow internet").
    std::string hog;
    double total = s_.down + s_.up;
    if (!s_.procs.empty() && !s_.procs[0].other && total >= 500e3) {
        const ProcRow &p = s_.procs[0];
        if (p.down + p.up >= 0.6 * total) {
            snprintf(b, sizeof b, "%s is using %s", p.name.c_str(), fmt_rate(std::max(p.down, p.up), cfg_.bits).c_str());
            hog = b;
        }
    }
    if (!s_.connected) return set(2, "No network connection (no default route)");
    const Wifi &w = s_.wifi;
    bool weak = s_.wireless && w.signal && w.signal <= -75;
    if (r.level == 2) {
        snprintf(b, sizeof b, "%s: the router doesn't answer (%d%% loss)",
                 s_.wireless ? "Likely Wi-Fi" : "Likely the local network or router", r.done ? 100 * r.lost / r.done : 0);
        return set(2, b);
    }
    if (weak) {
        snprintf(b, sizeof b, "Likely Wi-Fi: weak signal (%d dBm)", w.signal);
        return set(w.signal <= -82 ? 2 : 1, b);
    }
    if (s_.wireless && s_.retry_pct >= 25) {
        snprintf(b, sizeof b, "Likely Wi-Fi: %.0f%% of packets are resent (interference or distance)", s_.retry_pct);
        return set(1, b);
    }
    if (r.level == 1) {
        snprintf(b, sizeof b, "%s: slow or unstable link to the router (%s, %d%% loss)",
                 s_.wireless ? "Likely Wi-Fi" : "Likely the local network", fmt_ms(r.avg).c_str(),
                 r.done ? 100 * r.lost / r.done : 0);
        return set(1, b);
    }
    if (i.level == 2) return set(2, "Likely the ISP: the router is fine, the internet doesn't answer");
    if (i.level == 1) {
        if (!hog.empty()) {
            snprintf(b, sizeof b, "Link busy: %s, latency up to %s", hog.c_str(), fmt_ms(i.avg).c_str());
            return set(1, b);
        }
        snprintf(b, sizeof b, "Likely the ISP: slow beyond the router (%s, %d%% loss)", fmt_ms(i.avg).c_str(),
                 i.done ? 100 * i.lost / i.done : 0);
        return set(1, b);
    }
    if (d.level == 2) return set(2, "Likely DNS: name lookups fail (" + s_.dns_server + ")");
    if (d.level == 1 && d.last < 0) return set(1, "Likely DNS: a lookup got no answer");
    if (d.level == 1) return set(1, "Likely DNS: lookups are slow (" + fmt_ms(d.last) + ")");
    if (r.level < 0 && i.level < 0 && d.level < 0) return set(-1, "Measuring…");
    if (!hog.empty()) return set(0, "Looks healthy. " + hog);
    set(0, "Looks healthy");
}

// ---------------------------------------------------------------- poll integration

void Monitor::add_fds(std::vector<pollfd> &fds) {
    if (!running_) return;
    if (hout_ >= 0) fds.push_back({hout_, POLLIN, 0});
    if (pinger_.fd() >= 0) fds.push_back({pinger_.fd(), POLLIN, 0});
    if (dns_pending_ && dnsq_.fd() >= 0) fds.push_back({dnsq_.fd(), POLLIN, 0});
}

void Monitor::handle(const std::vector<pollfd> &fds, size_t first, double now) {
    if (!running_) return;
    for (size_t k = first; k < fds.size(); k++) {
        const pollfd &p = fds[k];
        if (!p.revents) continue;
        if (p.fd == hout_ && hout_ >= 0) read_helper(now);
        else if (p.fd == pinger_.fd() && pinger_.fd() >= 0) {
            uint32_t src;
            uint16_t seq;
            double t;
            bool any = false;
            while (pinger_.recv(src, seq, t)) {
                on_ping_reply(src, seq, t >= 0 ? t : realtime_ms());
                any = true;
            }
            if (any) refresh_checks();
        } else if (dns_pending_ && p.fd == dnsq_.fd()) {
            int rcode = 0;
            double t;
            if (dnsq_.recv(rcode, t)) {
                dnsq_.close();
                dns_pending_ = false;
                // NXDOMAIN is an answer too; SERVFAIL, REFUSED or an ICMP error are not.
                bool ok = rcode == 0 || rcode == 3;
                dns_result(std::clamp((t >= 0 ? t : realtime_ms()) - dns_sent_real_, 0.0, DNS_TIMEOUT), ok);
                if (!ok && rcode > 0) s_.dns.note = "server error " + std::to_string(rcode);
            }
        }
    }
}

double Monitor::next_due() const {
    if (!running_) return 0;
    double t = std::min({t_sample_, t_dns_, t_route_});
    if (s_.wireless) t = std::min(t, t_wifi_);
    if (ping_ok_ && (ping_router_.addr || ping_inet_.addr)) t = std::min(t, t_ping_);
    for (const Pinged *p : {&ping_router_, &ping_inet_})
        for (const Probe &pr : p->win)
            if (pr.rtt == -1) t = std::min(t, pr.sent + PING_TIMEOUT + 1);
    if (dns_pending_) t = std::min(t, dns_sent_ + DNS_TIMEOUT + 1);
    if (tick_pending_) t = std::min(t, tick_t_ + 3000);
    return t;
}

void Monitor::tick(double now) {
    if (!running_) return;
    if (now >= t_route_) {
        refresh_route(now);
        t_route_ = now + ROUTE_INTERVAL;
    }
    if (now >= t_wifi_) {
        refresh_wifi();
        t_wifi_ = now + WIFI_INTERVAL;
    }
    if (now >= t_sample_) {
        sample(now);
        t_sample_ = now + (samples_ == 1 ? 500 : cfg_.interval);  // first rates after half a second
    }
    if (now >= t_ping_) {
        if (ping_ok_ && (ping_router_.addr || ping_inet_.addr)) send_pings(now);
        else t_ping_ = now + 1000;
    }
    if (now >= t_dns_) {
        start_dns(now);
        t_dns_ = now + DNS_INTERVAL;
    }
    if (expire(now)) refresh_checks();
    if (tick_pending_ && now - tick_t_ > 3000) helper_failed(ETIMEDOUT);  // the helper hangs
}

// ---------------------------------------------------------------- report

static std::string check_line(const char *label, const Check &c) {
    std::string s = label;
    if (!c.target.empty()) s += " " + c.target;
    s += ": ";
    if (!c.note.empty() && c.avg < 0) return s + c.note;
    if (c.done == 0) return s + "no data yet";
    char b[128];
    if (c.jitter >= 0)
        snprintf(b, sizeof b, "%s avg, jitter %s, %d%% loss (%d probes)", fmt_ms(c.avg).c_str(), fmt_ms(c.jitter).c_str(),
                 100 * c.lost / c.done, c.done);
    else snprintf(b, sizeof b, "%s, %d of %d failed", fmt_ms(c.avg).c_str(), c.lost, c.done);
    return s + b;
}

std::string Monitor::report() const {
    std::string r;
    char b[256];
    time_t t = time(nullptr);
    tm lt{};
    localtime_r(&t, &lt);
    strftime(b, sizeof b, "qnet report, %Y-%m-%d %H:%M:%S\n", &lt);
    r += b;
    if (!s_.connected) r += "Connection: none (no default route)\n";
    else if (s_.wireless) {
        const Wifi &w = s_.wifi;
        snprintf(b, sizeof b, "Connection: Wi-Fi \"%s\" on %s, %.1f GHz, signal %d dBm, rate %.0f/%.0f Mb/s (tx/rx)",
                 printable(w.ssid, 64).c_str(), s_.ifname.c_str(), w.freq / 1000.0, w.signal, w.tx_rate, w.rx_rate);
        r += b;
        if (s_.retry_pct >= 0) {
            snprintf(b, sizeof b, ", %.0f%% retries", s_.retry_pct);
            r += b;
        }
        r += "\n";
    } else {
        snprintf(b, sizeof b, "Connection: wired %s", s_.ifname.c_str());
        r += b;
        if (s_.speed) r += ", " + std::to_string(s_.speed) + " Mb/s";
        r += "\n";
    }
    if (s_.connected) {
        r += "Addresses: " + (s_.ip4.empty() ? std::string("no IPv4") : s_.ip4 + "/" + std::to_string(s_.prefix4));
        if (!s_.ip6.empty()) r += ", " + s_.ip6;
        if (!s_.gw.empty()) r += ", gateway " + s_.gw;
        r += "\n";
    }
    r += "Throughput: down " + fmt_rate(s_.down, cfg_.bits) + ", up " + fmt_rate(s_.up, cfg_.bits) + "\n";
    r += check_line("Router", s_.router) + "\n";
    r += check_line("Internet", s_.internet) + "\n";
    {
        std::string s = "DNS " + s_.dns_server + " (" + cfg_.dns_name + "): ";
        if (s_.dns.done == 0) s += s_.dns.note.empty() ? "no data yet" : s_.dns.note;
        else {
            snprintf(b, sizeof b, "last %s, %d of %d failed", fmt_ms(s_.dns.last).c_str(), s_.dns.lost, s_.dns.done);
            s += b;
        }
        r += s + "\n";
    }
    r += "Diagnosis: " + s_.hint + "\n";
    r += s_.mode == CAP_ALL ? "Processes (all traffic):\n" : "Processes (TCP only):\n";
    int n = 0;
    for (const ProcRow &p : s_.procs) {
        if (n++ >= 10) break;
        r += "  " + p.name + ": down " + fmt_rate(p.down, cfg_.bits) + ", up " + fmt_rate(p.up, cfg_.bits) + "\n";
    }
    return r;
}
