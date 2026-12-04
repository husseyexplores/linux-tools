// What qnet reads from the system: interface counters, routes, addresses, Wi-Fi (nl80211),
// sockets (sock_diag), processes (/proc), and the ICMP / DNS health probes.
// Everything here works without privileges. All parsing of /proc text and netlink data is
// bounds-checked against the bytes actually read.
#pragma once
#include <cstdint>
#include <cstring>
#include <string>
#include <unordered_map>
#include <vector>

// An address in IPv6 form; IPv4 is stored IPv4-mapped (::ffff:a.b.c.d).
struct Addr {
    uint8_t b[16] = {};
    bool operator==(const Addr &o) const { return !memcmp(b, o.b, 16); }
    bool is_v4() const;
    bool is_any() const;  // :: or 0.0.0.0
    bool is_loopback() const;  // 127.0.0.0/8 or ::1
    static Addr v4(uint32_t net_order);
    std::string str() const;
};

// ---- interfaces

struct IfCounters {
    std::string name;
    uint64_t rx = 0, tx = 0;
};
// /proc/net/dev. The file stays open; each call is one pread.
class DevReader {
  public:
    DevReader() = default;
    DevReader(const DevReader &) = delete;  // owns a file descriptor
    DevReader &operator=(const DevReader &) = delete;
    bool read(std::vector<IfCounters> &out);
    void close();
    ~DevReader() { close(); }

  private:
    int fd_ = -1;
    std::string buf_;
};

struct Route {
    bool ok = false;
    std::string ifname;
    std::string gw;  // empty when the route has no gateway (point-to-point, VPN)
    uint32_t gw4 = 0;  // network byte order, 0 = none
};
// The default route with the lowest metric: IPv4 (/proc/net/route), else IPv6.
Route read_default_route();

struct IfInfo {
    std::string ip4, ip6;  // first IPv4, first global IPv6
    int prefix4 = 0;
    bool wireless = false;
    int speed = 0;         // Mb/s (wired), 0 = unknown
    int ifindex = 0;
};
IfInfo read_if_info(const std::string &ifname);

struct Wifi {
    bool ok = false;        // associated, data below is valid
    std::string ssid;       // raw bytes from the AP (made printable by the UI)
    int freq = 0;           // MHz
    int signal = 0;         // dBm, 0 = unknown
    double tx_rate = 0, rx_rate = 0;  // Mb/s
    uint32_t tx_packets = 0, tx_retries = 0, tx_failed = 0;
    bool have_retries = false;
};
// nl80211 over generic netlink (no libnl). Falls back to /proc/net/wireless for the signal.
class Nl80211 {
  public:
    Nl80211() = default;
    Nl80211(const Nl80211 &) = delete;  // owns a file descriptor
    Nl80211 &operator=(const Nl80211 &) = delete;
    bool query(int ifindex, const std::string &ifname, Wifi &out);
    void close();
    ~Nl80211() { close(); }

  private:
    bool open();
    int fd_ = -1, family_ = -1;
    uint32_t seq_ = 0;
};

// ---- sockets

struct Sock {
    uint8_t proto = 0, state = 0;
    uint16_t lport = 0, rport = 0;  // host order
    Addr laddr, raddr;
    uint32_t uid = 0;
    uint64_t inode = 0, cookie = 0;
    uint64_t rx = 0, tx = 0;  // TCP only: bytes received / sent so far (tcp_info)
    bool have_bytes = false;
    uint8_t family = 0;    // AF_INET / AF_INET6, and the kernel's id: enough to ask for this one
    uint8_t raw_id[48] = {};  // socket again without a dump (struct inet_diag_sockid)
};

class SockDiag {
  public:
    SockDiag() = default;
    SockDiag(const SockDiag &) = delete;  // owns a file descriptor
    SockDiag &operator=(const SockDiag &) = delete;
    // All TCP sockets (with byte counters) and, if udp, all UDP sockets, IPv4 and IPv6.
    bool dump(std::vector<Sock> &out, bool udp);
    // Fresh counters for these TCP sockets only: one hash lookup each in the kernel instead of
    // walking every socket. Sockets that are gone are left out. Batched in one send.
    bool query(const std::vector<Sock> &which, std::vector<Sock> &out);
    void close();
    ~SockDiag() { close(); }

  private:
    bool dump_one(int family, int proto, std::vector<Sock> &out);
    int fd_ = -1;
    uint32_t seq_ = 0;
    std::vector<char> buf_;
};

// ---- processes

// Socket inode -> pid, for every process whose /proc/<pid>/fd we may read (our own).
// When several processes share a socket, the newest (highest pid) wins. Costly with many open
// files (a readlink per fd), so qnet scans the processes it already knows first.
void scan_socket_inodes(std::unordered_map<uint64_t, int> &out);
// The same for one process, added to out.
void scan_pid_sockets(int pid, std::unordered_map<uint64_t, int> &out);
// Short printable program name: basename of argv[0], or comm for processes that rewrote it.
std::string proc_name(int pid);
int proc_ppid(int pid);  // 0 if unknown
std::string user_name(uint32_t uid);

// ---- probes

// ICMP echo with an unprivileged ping socket (net.ipv4.ping_group_range). IPv4.
class Pinger {
  public:
    Pinger() = default;
    Pinger(const Pinger &) = delete;  // owns a file descriptor
    Pinger &operator=(const Pinger &) = delete;
    bool open();  // false (and errno) if ping sockets are not allowed
    void close();
    int fd() const { return fd_; }
    // sent_ms: CLOCK_REALTIME in ms just before sending, to compare with the kernel's timestamp.
    bool send(uint32_t dst_net_order, uint16_t seq, double &sent_ms);
    // One reply, if any: true, its source, sequence number and the kernel's receive time
    // (CLOCK_REALTIME ms, or -1), so a busy main loop doesn't add to the round trip.
    bool recv(uint32_t &src, uint16_t &seq, double &recv_ms);
    ~Pinger() { close(); }

  private:
    int fd_ = -1;
};

// One DNS query (type A) over UDP at a time.
class DnsProbe {
  public:
    DnsProbe() = default;
    DnsProbe(const DnsProbe &) = delete;  // owns a file descriptor
    DnsProbe &operator=(const DnsProbe &) = delete;
    bool start(const std::string &server, const std::string &name, double &sent_ms);  // false: bad server/name
    void close();
    int fd() const { return fd_; }
    // A reply to the query in flight: true, rcode set (0 = ok, 3 = no such name, -1 = error) and
    // the kernel's receive time (CLOCK_REALTIME ms, or -1).
    bool recv(int &rcode, double &recv_ms);
    ~DnsProbe() { close(); }

  private:
    int fd_ = -1;
    uint16_t id_ = 0;
};

double realtime_ms();

// The resolver the system uses: systemd-resolved's first upstream server when it runs (the stub
// at 127.0.0.53 answers from its cache), else the first nameserver in /etc/resolv.conf.
std::string system_dns_server();

// Make bytes safe to show: valid UTF-8, control characters replaced, at most max_bytes.
std::string printable(const std::string &s, size_t max_bytes);
