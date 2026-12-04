// The speed test: download, then upload, for a few seconds each, over several parallel HTTPS
// streams run by curl (so qnet needs no TLS code of its own). Throughput comes from the
// interface's byte counters, like the rest of qnet; the first seconds of each phase (TCP ramping
// up) are left out of the result. Nothing runs until started, and stop() ends it at once.
//
// Servers: Cloudflare's speed test endpoints and public LibreSpeed servers (built in), or your
// own URLs from the config. "Auto" first measures the connect time to each server (about a
// second) and uses the nearest; a server that refuses or rate-limits is skipped for the next one.
#pragma once
#include "net.h"
#include "store.h"

#include <string>
#include <sys/types.h>
#include <vector>

struct SpeedServer {
    std::string name;
    std::string down, up, ping;  // URLs: a big download, a POST target, a tiny request
    long up_bytes;               // size of each upload request
};

// The servers to choose from: the config's own URLs first (when set), then the built-in ones.
std::vector<SpeedServer> speed_servers(const Config &cfg);

class SpeedTest {
  public:
    SpeedTest() = default;
    SpeedTest(const SpeedTest &) = delete;  // owns child processes
    SpeedTest &operator=(const SpeedTest &) = delete;
    enum Phase { IDLE, PICK, DOWN, UP, DONE, FAILED };

    // choice: index into servers, or -1 = auto (nearest). idle_ms: the internet round trip
    // measured before the test (-1 = unknown).
    void start(const Config &cfg, const std::vector<SpeedServer> &servers, int choice, const std::string &ifname,
               double idle_ms, double now);
    void stop();   // ends a running test; what was measured so far stays, marked "stopped"
    void reset();  // forgets the result
    // Advance: ping round trips taken since the last call (internet check) go into the
    // loaded-latency figures.
    void tick(double now, const std::vector<double> &rtts);
    double next_due() const;  // 0 = nothing scheduled
    bool running() const { return phase == PICK || phase == DOWN || phase == UP; }
    bool loading() const { return phase == DOWN || phase == UP; }  // the link is being filled
    bool take_changed() {
        bool c = changed_;
        changed_ = false;
        return c;
    }
    ~SpeedTest() { kill_all(); }

    // results (bytes per second, ms)
    Phase phase = IDLE;
    bool stopped = false;      // ended by the user before it finished
    double down = -1, up = -1;  // final rates, -1 = not measured
    double live = 0;           // rate of the running phase over the last second
    double progress = 0;       // 0..1 over the whole test
    double idle_ms = -1;
    double loaded_down_ms = -1, loaded_up_ms = -1;  // median round trip while loaded
    std::string error;
    std::string server;        // the server measured against (empty while picking)
    std::string skipped;       // servers passed over after an error, for the result line

  private:
    struct Kid {
        pid_t pid;
        int out;     // memfd holding curl's -w output (the HTTP status), -1 = none
        int server;  // PICK: which server this probes
    };
    void begin_phase(Phase p, double now);
    void end_phase(double now);
    bool spawn(const std::vector<std::string> &args, int in_fd, int server);
    bool spawn_stream();
    void reap(double now);
    void finish_pick(double now);
    bool next_server(const std::string &why, double now);
    void kill_all();
    double median(std::vector<double> &v);

    Config cfg_;
    std::vector<SpeedServer> servers_;
    std::vector<int> order_;  // servers to try, best first
    size_t cur_ = 0;          // index into order_
    std::vector<std::pair<double, int>> probes_;  // PICK: (connect ms, server)
    std::string ifname_;
    DevReader dev_;
    std::vector<IfCounters> ifs_;
    std::vector<Kid> kids_;
    double phase_t0_ = 0, phase_end_ = 0, next_ = 0;
    uint64_t base_bytes_ = 0;  // counter at the end of the ramp-up
    double base_t_ = 0;
    bool have_base_ = false;
    uint64_t last_bytes_ = 0;
    double last_t_ = 0;
    std::vector<std::pair<double, uint64_t>> recent_;  // (time, counter) over the last second
    std::vector<double> rtts_;
    int spawned_ = 0, failures_ = 0, last_exit_ = 0, last_http_ = 0;
    bool changed_ = false;
};
