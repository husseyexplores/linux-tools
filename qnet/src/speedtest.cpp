#include "speedtest.h"

#include <algorithm>
#include <cerrno>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <spawn.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static const double RAMP_MS = 1500;  // left out of the result: TCP is still speeding up
static const double TICK_MS = 250;
static const double PICK_MS = 3500;  // longest the server probes may take

// ---------------------------------------------------------------- servers

// Public LibreSpeed servers (librespeed.org/backend-servers): open-source speed test backends run
// for any client. garbage.php sends random data, empty.php takes uploads and answers pings.
static const struct {
    const char *name, *base;
} LIBRESPEED[] = {
    {"Frankfurt, Germany (FS IT)", "https://speed.fs-it.systems/backend/"},
    {"Frankfurt, Germany (Clouvider)", "https://fra.speedtest.clouvider.net/backend/"},
    {"Amsterdam, Netherlands (Clouvider)", "https://ams.speedtest.clouvider.net/backend/"},
    {"Amsterdam, Netherlands (Sharktech)", "https://amsspeed.sharktech.net/backend/"},
    {"London, UK (Clouvider)", "https://lon.speedtest.clouvider.net/backend/"},
    {"Rome, Italy (GARR)", "https://st-be-rm2.infra.garr.it/"},
    {"Prague, Czechia (CESNET)", "https://speedtest.cesnet.cz/backend/"},
    {"Prague, Czechia (Turris)", "https://librespeed.turris.cz/backend/"},
    {"Poznan, Poland (INEA)", "https://speedtest.kamilszczepanski.com/"},
    {"Belgrade, Serbia (SOX)", "https://speedtest1.sox.rs/librespeed/backend/"},
    {"Argalasti, Greece (Cosmote)", "https://argalasti.skoultsos.eu/backend/"},
    {"New York, USA (Clouvider)", "https://nyc.speedtest.clouvider.net/backend/"},
    {"Atlanta, USA (Clouvider)", "https://atl.speedtest.clouvider.net/backend/"},
    {"Chicago, USA (Sharktech)", "https://chispeed.sharktech.net/backend/"},
    {"Detroit, USA (RackGenius)", "https://librespeed-dtw.rackgenius.com/backend/"},
    {"Denver, USA (Sharktech)", "https://denspeed.sharktech.net/backend/"},
    {"Las Vegas, USA (Sharktech)", "https://lasspeed.sharktech.net/backend/"},
    {"Los Angeles, USA (Clouvider)", "https://la.speedtest.clouvider.net/backend/"},
    {"Los Angeles, USA (Sharktech)", "https://laxspeed.sharktech.net/backend/"},
};

static std::string url_host(const std::string &u) {
    size_t a = u.find("://");
    a = a == std::string::npos ? 0 : a + 3;
    size_t e = u.find_first_of("/:?", a);
    return u.substr(a, e == std::string::npos ? std::string::npos : e - a);
}

std::vector<SpeedServer> speed_servers(const Config &cfg) {
    std::vector<SpeedServer> v;
    if (!cfg.speed_test_down_url.empty() && !cfg.speed_test_up_url.empty()) {
        std::string ping = cfg.speed_test_ping_url.empty() ? cfg.speed_test_up_url : cfg.speed_test_ping_url;
        v.push_back({"Custom (" + printable(url_host(cfg.speed_test_down_url), 48) + ")", cfg.speed_test_down_url,
                     cfg.speed_test_up_url, ping, 4000000});
    }
    // Cloudflare's speed test (what speed.cloudflare.com uses): a data center in most cities. It
    // rate-limits heavy use per connection for an hour or so; auto then moves on.
    v.push_back({"Cloudflare (nearest data center)", "https://speed.cloudflare.com/__down?bytes=25000000",
                 "https://speed.cloudflare.com/__up", "https://speed.cloudflare.com/__down?bytes=0", 25000000});
    for (const auto &s : LIBRESPEED) {
        std::string b = s.base;
        // 4 MB uploads: some servers refuse bigger requests (HTTP 413)
        v.push_back({s.name, b + "garbage.php?ckSize=100", b + "empty.php", b + "empty.php", 4000000});
    }
    return v;
}

// ---------------------------------------------------------------- running

void SpeedTest::start(const Config &cfg, const std::vector<SpeedServer> &servers, int choice, const std::string &ifname,
                      double idle, double now) {
    kill_all();
    cfg_ = cfg;
    servers_ = servers;
    ifname_ = ifname;
    stopped = false;
    down = up = -1;
    live = progress = 0;
    idle_ms = idle;
    loaded_down_ms = loaded_up_ms = -1;
    error.clear();
    server.clear();
    skipped.clear();
    order_.clear();
    probes_.clear();
    cur_ = 0;
    changed_ = true;
    if (ifname.empty()) {
        phase = FAILED;
        error = "No network connection";
        return;
    }
    if (servers_.empty()) {
        phase = FAILED;
        error = "No speed test server configured";
        return;
    }
    if (choice >= 0 && (size_t)choice < servers_.size()) {
        order_.push_back(choice);
        begin_phase(DOWN, now);
    } else begin_phase(PICK, now);
}

// Runs curl with stdout in a fresh memfd, so its -w output (HTTP status, connect time) can be read
// once it exits. stdin: in_fd, or /dev/null.
bool SpeedTest::spawn(const std::vector<std::string> &args, int in_fd, int srv) {
    int out = memfd_create("qnet-curl", MFD_CLOEXEC);
    if (out < 0) return false;
    std::vector<std::string> a = args;  // execve wants char*, not const char*
    std::vector<char *> argv;
    for (auto &s : a) argv.push_back(s.data());
    argv.push_back(nullptr);
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    if (in_fd >= 0) posix_spawn_file_actions_adddup2(&fa, in_fd, 0);
    else posix_spawn_file_actions_addopen(&fa, 0, "/dev/null", O_RDONLY, 0);
    posix_spawn_file_actions_adddup2(&fa, out, 1);
    posix_spawn_file_actions_addopen(&fa, 2, "/dev/null", O_WRONLY, 0);
    pid_t pid = -1;
    int rc = posix_spawnp(&pid, "curl", &fa, nullptr, argv.data(), environ);
    posix_spawn_file_actions_destroy(&fa);
    if (rc != 0) {
        close(out);
        errno = rc;
        return false;
    }
    kids_.push_back({pid, out, srv});
    spawned_++;
    return true;
}

// One stream: a curl that makes request after request to the current server over one connection
// (--next), so a fast link isn't slowed by a new connection and TLS handshake every few MB. Each
// request writes its HTTP status on a line. An upload reads a sparse in-memory file of zeros
// (ftruncate only: it takes no memory); each request reopens it through /proc/self/fd/0, so it
// starts from the beginning.
static const int CHAIN = 60;  // requests per curl; the phase ends long before on any real link

bool SpeedTest::spawn_stream() {
    const SpeedServer &s = servers_[(size_t)order_[cur_]];
    bool upload = phase == UP;
    std::vector<std::string> args = {"curl"};
    std::string tmax = std::to_string(cfg_.speed_test_seconds + 5);
    for (int k = 0; k < CHAIN; k++) {
        if (k) args.push_back("--next");
        for (const char *x : {"-s", "-f", "-o", "/dev/null", "-w", "%{http_code}\n", "-H", "Cache-Control: no-cache", "--max-time"})
            args.push_back(x);
        args.push_back(tmax);
        if (upload)
            for (const char *x : {"-X", "POST", "-H", "Content-Type: application/octet-stream", "-T", "/proc/self/fd/0"})
                args.push_back(x);
        args.push_back(upload ? s.up : s.down);
    }
    if (!upload) return spawn(args, -1, order_[cur_]);
    int fd = memfd_create("qnet-upload", MFD_CLOEXEC);
    if (fd < 0 || ftruncate(fd, (off_t)s.up_bytes) != 0) {
        int e = errno;
        if (fd >= 0) close(fd);
        errno = e;
        return false;
    }
    bool ok = spawn(args, fd, order_[cur_]);
    int e = errno;
    close(fd);
    errno = e;
    return ok;
}

void SpeedTest::begin_phase(Phase p, double now) {
    phase = p;
    phase_t0_ = now;
    phase_end_ = now + (p == PICK ? PICK_MS : cfg_.speed_test_seconds * 1000.0);
    have_base_ = false;
    recent_.clear();
    rtts_.clear();
    live = 0;
    spawned_ = failures_ = 0;
    last_http_ = last_exit_ = 0;
    next_ = now;
    changed_ = true;
    bool ok = true;
    if (p == PICK) {  // the connect time to every server, all at once
        progress = 0;
        for (size_t i = 0; i < servers_.size() && ok; i++)
            ok = spawn({"curl", "-s", "-o", "/dev/null", "-w", "%{http_code} %{time_namelookup} %{time_connect}", "--max-time", "3",
                        servers_[i].ping},
                       -1, (int)i);
    } else {
        server = servers_[(size_t)order_[cur_]].name;
        for (int i = 0; i < cfg_.speed_test_streams && ok; i++) ok = spawn_stream();
    }
    if (!ok) {
        int e = errno;
        kill_all();
        phase = FAILED;
        error = e == ENOENT ? "The speed test needs curl, which isn't installed" : std::string("Can't start curl: ") + strerror(e);
    }
}

static std::string curl_error(int code, int http) {
    if (http == 429) return "rate-limited (too many tests from this connection, try later)";
    if (http >= 400) return "refused the request (HTTP " + std::to_string(http) + ")";
    switch (code) {
    case 6: return "name not found (DNS)";
    case 7: return "can't connect";
    case 28: return "timed out";
    case 35:
    case 60: return "TLS error";
    }
    return "curl exit " + std::to_string(code);
}

// Gives up on the current server. With auto, the test starts over on the next nearest one.
bool SpeedTest::next_server(const std::string &why, double now) {
    kill_all();
    const std::string name = servers_[(size_t)order_[cur_]].name;
    if (cur_ + 1 < order_.size()) {
        skipped += (skipped.empty() ? "" : ", ") + name + ": " + why;
        cur_++;
        down = up = -1;
        loaded_down_ms = loaded_up_ms = -1;
        begin_phase(DOWN, now);
        return true;
    }
    phase = FAILED;
    error = name + ": " + why;
    changed_ = true;
    return false;
}

void SpeedTest::finish_pick(double now) {
    kill_all();  // probes that didn't answer in time
    std::sort(probes_.begin(), probes_.end());
    order_.clear();
    for (auto &p : probes_) order_.push_back(p.second);
    probes_.clear();
    if (order_.empty()) {
        phase = FAILED;
        error = "No speed test server answered";
        changed_ = true;
        return;
    }
    if (order_.size() > 5) order_.resize(5);  // the nearest few are worth trying
    cur_ = 0;
    begin_phase(DOWN, now);
}

// Collects finished curls. A transfer that completed before the phase ends is replaced, so the
// link stays busy. A server that answers with an HTTP error (rate limit, refusal) is given up at
// once; other failures are retried a few times.
void SpeedTest::reap(double now) {
    for (size_t i = 0; i < kids_.size();) {
        int st = 0;
        pid_t r = waitpid(kids_[i].pid, &st, WNOHANG);
        if (r == 0 || (r < 0 && errno == EINTR)) {
            i++;
            continue;
        }
        Kid k = kids_[i];
        kids_.erase(kids_.begin() + (long)i);
        char out[1024] = "";  // CHAIN lines of "200\n", or "200 0.012" for a probe
        ssize_t n = k.out >= 0 ? pread(k.out, out, sizeof out - 1, 0) : -1;
        out[n > 0 ? n : 0] = 0;
        if (k.out >= 0) close(k.out);
        if (r < 0) continue;  // not our child anymore (ECHILD)
        int http = atoi(out);
        for (const char *line = out; *line;) {  // the first error status wins
            int code = atoi(line);
            if (code >= 400) {
                http = code;
                break;
            }
            const char *nl = strchr(line, '\n');
            if (!nl) break;
            line = nl + 1;
        }
        bool ok = WIFEXITED(st) && WEXITSTATUS(st) == 0;
        if (phase == PICK) {
            double connect = -1;
            // the TCP handshake alone (one round trip): curl's connect time includes the DNS lookup
            double dns = -1, conn = -1;
            if (sscanf(out, "%*d %lf %lf", &dns, &conn) == 2 && dns >= 0 && conn >= dns) connect = conn - dns;
            if (ok && http >= 200 && http < 300 && connect >= 0) probes_.emplace_back(connect, k.server);
            continue;
        }
        if (http >= 400) ok = false;  // a chained request failed, even if curl went on
        if (!ok) {
            failures_++;
            last_exit_ = WIFEXITED(st) ? WEXITSTATUS(st) : 128 + WTERMSIG(st);
            last_http_ = http;
            if (http >= 400) {  // the server says no: no point in asking again
                next_server(curl_error(last_exit_, http), now);
                return;
            }
        }
        bool time_left = now < phase_end_ - 500;
        if (time_left && failures_ < 3 * cfg_.speed_test_streams && spawned_ < 200 && !spawn_stream()) {
            next_server("can't start curl", now);
            return;
        }
    }
    if (phase == PICK && kids_.empty()) finish_pick(now);
    else if (loading() && kids_.empty() && failures_ > 0) next_server(curl_error(last_exit_, last_http_), now);
}

double SpeedTest::median(std::vector<double> &v) {
    if (v.empty()) return -1;
    std::sort(v.begin(), v.end());
    return v[v.size() / 2];
}

void SpeedTest::tick(double now, const std::vector<double> &rtts) {
    if (!running()) return;
    if (loading() && now - phase_t0_ >= RAMP_MS)  // latency under load, once the link is busy
        for (double r : rtts)
            if (rtts_.size() < 1000) rtts_.push_back(r);
    reap(now);
    if (phase == PICK && running() && now >= phase_end_) finish_pick(now);
    if (!loading()) {
        next_ = now + TICK_MS;
        return;
    }
    if (dev_.read(ifs_)) {
        for (const IfCounters &c : ifs_) {
            if (c.name != ifname_) continue;
            uint64_t v = phase == DOWN ? c.rx : c.tx;
            recent_.emplace_back(now, v);
            while (recent_.size() > 2 && now - recent_.front().first > 1000) recent_.erase(recent_.begin());
            double dt = (now - recent_.front().first) / 1000;
            if (dt > 0.1 && v >= recent_.front().second) live = (double)(v - recent_.front().second) / dt;
            if (!have_base_ && now - phase_t0_ >= RAMP_MS) {
                have_base_ = true;
                base_bytes_ = v;
                base_t_ = now;
            }
            last_bytes_ = v;
            last_t_ = now;
            break;
        }
    }
    double frac = std::clamp((now - phase_t0_) / (phase_end_ - phase_t0_), 0.0, 1.0);
    progress = ((phase == UP ? 1 : 0) + frac) / 2;
    changed_ = true;
    if (now >= phase_end_) end_phase(now);
    next_ = now + TICK_MS;
}

// The phase's result: bytes since the end of the ramp-up over that time (or, for a phase stopped
// early, the last second's rate).
void SpeedTest::end_phase(double now) {
    double rate = live;
    if (have_base_ && last_t_ - base_t_ >= 500 && last_bytes_ >= base_bytes_)
        rate = (double)(last_bytes_ - base_bytes_) / ((last_t_ - base_t_) / 1000);
    kill_all();
    if (phase == DOWN) {
        down = rate;
        loaded_down_ms = median(rtts_);
        begin_phase(UP, now);
    } else {
        up = rate;
        loaded_up_ms = median(rtts_);
        phase = DONE;
        progress = 1;
        live = 0;
    }
    changed_ = true;
}

void SpeedTest::stop() {
    if (!running()) return;
    if (phase == PICK) {
        kill_all();
        phase = IDLE;  // nothing measured yet
        changed_ = true;
        return;
    }
    bool was_down = phase == DOWN;
    double rate = live;
    if (have_base_ && last_t_ - base_t_ >= 500 && last_bytes_ >= base_bytes_)
        rate = (double)(last_bytes_ - base_bytes_) / ((last_t_ - base_t_) / 1000);
    kill_all();
    if (was_down) {
        down = rate > 0 ? rate : -1;
        loaded_down_ms = median(rtts_);
    } else {
        up = rate > 0 ? rate : -1;
        loaded_up_ms = median(rtts_);
    }
    phase = DONE;
    stopped = true;
    live = 0;
    changed_ = true;
}

void SpeedTest::reset() {
    kill_all();
    phase = IDLE;
    stopped = false;
    down = up = -1;
    live = progress = 0;
    idle_ms = loaded_down_ms = loaded_up_ms = -1;
    error.clear();
    server.clear();
    skipped.clear();
    dev_.close();
    std::vector<IfCounters>().swap(ifs_);
    std::vector<std::pair<double, uint64_t>>().swap(recent_);
    std::vector<double>().swap(rtts_);
    changed_ = true;
}

// curl exits at once on SIGKILL; waiting for it here keeps no zombies around.
void SpeedTest::kill_all() {
    for (const Kid &k : kids_) {
        kill(k.pid, SIGKILL);
        while (waitpid(k.pid, nullptr, 0) < 0 && errno == EINTR) {
        }
        if (k.out >= 0) close(k.out);
    }
    kids_.clear();
}

double SpeedTest::next_due() const { return running() ? next_ : 0; }
