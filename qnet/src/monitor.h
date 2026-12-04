// The model behind the window: samples the system while the window is open, attributes traffic
// to processes and runs the health checks. Nothing runs (and nothing is held open) while stopped.
#pragma once
#include "net.h"
#include "store.h"

#include <deque>
#include <poll.h>
#include <string>
#include <unordered_map>
#include <vector>

struct Check {
    std::string target;     // address probed, empty = nothing to probe
    std::string note;       // shown instead of numbers ("no reply", "ping not allowed", ...)
    double last = -1, avg = -1, jitter = -1;  // ms, -1 = none yet
    int done = 0, lost = 0;  // probes answered or timed out, in the window
    int level = -1;          // -1 unknown, 0 good, 1 warn, 2 bad
};

struct ProcRow {
    std::string key, name;
    std::vector<int> pids;  // processes whose sockets carried traffic recently
    bool own = true;        // ours (can be ended); false = another user's or "other"
    bool other = false;     // the "other traffic" row
    double down = 0, up = 0;  // byte/s, smoothed
};

enum CaptureMode { CAP_STARTING, CAP_ALL, CAP_TCP };

struct Snapshot {
    bool connected = false;
    std::string ifname, ip4, ip6, gw;
    int prefix4 = 0;
    bool wireless = false;
    Wifi wifi;
    double retry_pct = -1;  // Wi-Fi transmit retries, % of packets, -1 = unknown
    int speed = 0;          // wired link speed, Mb/s
    double down = 0, up = 0;  // byte/s on the default-route interface
    bool have_rate = false;
    std::deque<float> hist_down, hist_up;
    std::vector<ProcRow> procs;  // sorted, busiest first; "other" last
    CaptureMode mode = CAP_STARTING;
    int cap_error = 0;          // errno from the helper when mode == CAP_TCP
    uint64_t cap_drops = 0;     // packets the kernel dropped in the last batch
    Check router, internet, dns;
    std::string dns_server;
    int hint_level = -1;        // like Check::level
    std::string hint;
};

// "1.2 MB/s" (decimal units) or "9.6 Mb/s" with bits.
std::string fmt_rate(double bytes_per_s, bool bits);
std::string fmt_ms(double ms);

class Monitor {
  public:
    Monitor() = default;
    Monitor(const Monitor &) = delete;  // owns sockets and the helper process
    Monitor &operator=(const Monitor &) = delete;
    void start(const Config &cfg, double now);
    void stop();
    bool running() const { return running_; }
    // poll() integration: add fds, then hand back the results. next_due() is the next timer (ms).
    void add_fds(std::vector<pollfd> &fds);
    void handle(const std::vector<pollfd> &fds, size_t first, double now);
    double next_due() const;
    void tick(double now);
    bool take_changed() {
        bool c = changed_;
        changed_ = false;
        return c;
    }
    const Snapshot &snap() const { return s_; }
    void set_bits(bool b) { cfg_.bits = b; }
    // During a speed test: ping 4x a second, and hand over each internet round trip (ms).
    void set_fast_ping(bool on, double now);
    void take_inet_rtts(std::vector<double> &out) {
        out.swap(inet_rtts_);
        inet_rtts_.clear();
    }
    std::string report() const;
    ~Monitor() { stop(); }

  private:
    struct Probe {
        uint16_t seq;
        double sent, sent_real, rtt;  // monotonic / realtime send time (ms); rtt: -1 pending, -2 lost
    };
    struct Pinged {
        uint32_t addr = 0;  // network order, 0 = not probing
        std::deque<Probe> win;
        int count = 0;  // probes sent since start (the first few go out faster)
    };
    struct Group {
        std::string name;
        bool own = true, other = false;
        std::vector<int> pids, last_pids;
        double acc_rx = 0, acc_tx = 0;  // bytes in the current interval
        double down = 0, up = 0;        // smoothed rates
        bool rated = false;
        double last_active = 0;
    };
    struct FlowKey {
        uint8_t proto;
        uint16_t lport, rport;
        Addr laddr, raddr;
        bool operator==(const FlowKey &o) const {
            return proto == o.proto && lport == o.lport && rport == o.rport && laddr == o.laddr && raddr == o.raddr;
        }
    };
    struct FlowHash {
        size_t operator()(const FlowKey &k) const;
    };

    void sample(double now);
    void refresh_route(double now);
    void refresh_wifi();
    void send_pings(double now);
    void expire_pings(double now);
    void on_ping_reply(uint32_t src, uint16_t seq, double recv_real);
    void update_check(Check &c, const Pinged &p);
    void start_dns(double now);
    void dns_result(double ms, bool ok);
    void spawn_helper();
    void kill_helper();
    void read_helper(double now);
    void helper_failed(int err);
    void apply_batch(double now);
    void resolve(std::vector<std::pair<uint64_t, double>> &inodes, double now);
    Group &group_for(uint32_t uid, uint64_t inode);
    Group &other_group();
    struct Pending {
        uint32_t uid;
        uint64_t inode;
        double rx, tx;
    };
    void attribute_all(std::vector<Pending> &items, double now);
    std::vector<Pending> pending_;
    void index_socks();
    const Sock *match(const FlowKey &k) const;
    void finalize(double dt, bool tcp_mode, double now);
    bool expire(double now);
    void refresh_checks();
    void diagnose();

    bool running_ = false, changed_ = false;
    Config cfg_;
    Snapshot s_;
    uid_t me_ = 0;

    DevReader dev_;
    std::vector<IfCounters> ifs_;
    uint64_t prev_rx_ = 0, prev_tx_ = 0;
    double prev_dev_t_ = 0;
    bool have_dev_ = false;
    double iface_rx_acc_ = 0, iface_tx_acc_ = 0;  // interface bytes since the last finalize

    SockDiag diag_;
    std::vector<Sock> socks_;
    std::unordered_map<uint64_t, std::pair<uint64_t, uint64_t>> prev_tcp_, next_tcp_;  // cookie -> rx, tx
    bool tcp_baseline_ = false;
    struct Active {
        Sock s;
        double t;  // last time it moved data
    };
    std::unordered_map<uint64_t, Active> active_;  // cookie -> socket
    std::vector<Sock> active_list_;
    int since_full_ = 0;
    double prev_fin_t_ = 0;

    std::unordered_map<uint64_t, int> inode_pid_;
    std::unordered_map<uint64_t, double> unknown_;  // own socket inodes no scan found -> when
    std::unordered_map<int, std::string> pid_name_;
    double last_full_scan_ = -1;  // < 0: never
    std::vector<uint64_t> missing_;
    std::unordered_map<std::string, Group> groups_;
    std::unordered_map<uint32_t, std::string> user_names_;

    // capture helper
    int hpid_ = -1, hin_ = -1, hout_ = -1;
    std::string hbuf_;
    struct FlowRec {
        FlowKey k;
        uint64_t rx, tx;
    };
    std::vector<FlowRec> batch_;
    uint64_t batch_overflow_ = 0;
    bool batch_baseline_ = true;   // the first batch only marks the start
    bool tick_pending_ = false;    // a batch was asked for and hasn't arrived
    double tick_t_ = 0, prev_tick_t_ = 0;
    std::vector<Sock> cap_socks_;  // socket table for matching flows; dumped again when a flow doesn't match
    double cap_socks_t_ = -1e9;
    std::unordered_map<FlowKey, size_t, FlowHash> exact_;
    std::unordered_map<uint32_t, std::vector<size_t>> wild_;  // proto << 16 | lport -> unconnected sockets

    Nl80211 nl_;
    int ifindex_ = 0;
    uint32_t prev_txp_ = 0, prev_retr_ = 0;
    bool have_retr_ = false;

    Pinger pinger_;
    bool ping_ok_ = false;
    int ping_errno_ = 0;
    Pinged ping_router_, ping_inet_;
    uint16_t seq_ = 0;
    bool fast_ping_ = false;
    std::vector<double> inet_rtts_;  // collected only while fast_ping_

    DnsProbe dnsq_;
    bool dns_pending_ = false;
    double dns_sent_ = 0, dns_sent_real_ = 0;
    std::deque<double> dns_hist_;  // ms, -1 = failed

    double t_sample_ = 0, t_route_ = 0, t_wifi_ = 0, t_ping_ = 0, t_dns_ = 0;
    int samples_ = 0;
};
