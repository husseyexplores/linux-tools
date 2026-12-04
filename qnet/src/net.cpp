#include "net.h"

#include "store.h"

#include <arpa/inet.h>
#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <dirent.h>
#include <fcntl.h>
#include <ifaddrs.h>
#include <linux/genetlink.h>
#include <linux/inet_diag.h>
#include <linux/netlink.h>
#include <linux/nl80211.h>
#include <linux/sock_diag.h>
#include <linux/tcp.h>
#include <net/if.h>
#include <netinet/in.h>
#include <netinet/ip_icmp.h>
#include <pwd.h>
#include <sys/random.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <unistd.h>

#include <algorithm>
#include <ctime>

// ---------------------------------------------------------------- addresses

static const uint8_t V4_PREFIX[12] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff};

bool Addr::is_v4() const { return !memcmp(b, V4_PREFIX, 12); }
bool Addr::is_any() const {
    static const uint8_t z[16] = {};
    return !memcmp(b, z, 16) || (is_v4() && !memcmp(b + 12, z, 4));
}
bool Addr::is_loopback() const {
    static const uint8_t one[16] = {0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1};
    return !memcmp(b, one, 16) || (is_v4() && b[12] == 127);
}
Addr Addr::v4(uint32_t net_order) {
    Addr a;
    memcpy(a.b, V4_PREFIX, 12);
    memcpy(a.b + 12, &net_order, 4);
    return a;
}
std::string Addr::str() const {
    char s[INET6_ADDRSTRLEN] = "";
    if (is_v4()) inet_ntop(AF_INET, b + 12, s, sizeof s);
    else inet_ntop(AF_INET6, b, s, sizeof s);
    return s;
}

static std::string trim(const std::string &s) {
    size_t a = s.find_first_not_of(" \t\r\n"), z = s.find_last_not_of(" \t\r\n");
    return a == std::string::npos ? "" : s.substr(a, z - a + 1);
}

// Interface names go into /sys paths: only accept what the kernel allows (no '/', < IFNAMSIZ).
static bool valid_ifname(const std::string &n) {
    if (n.empty() || n.size() >= IFNAMSIZ || n == "." || n == "..") return false;
    for (char c : n)
        if (c == '/' || (unsigned char)c <= ' ') return false;
    return true;
}

// Calls f(line) for each line of text.
template <class F> static void each_line(const std::string &text, F f) {
    size_t pos = 0;
    while (pos < text.size()) {
        size_t nl = text.find('\n', pos);
        if (nl == std::string::npos) nl = text.size();
        f(text.substr(pos, nl - pos));
        pos = nl + 1;
    }
}

// ---------------------------------------------------------------- /proc/net/dev

bool DevReader::read(std::vector<IfCounters> &out) {
    out.clear();
    if (fd_ < 0) fd_ = open("/proc/net/dev", O_RDONLY | O_CLOEXEC);
    if (fd_ < 0) return false;
    if (lseek(fd_, 0, SEEK_SET) != 0) return false;
    buf_.clear();
    char tmp[8192];
    while (buf_.size() < (1u << 20)) {
        ssize_t n = ::read(fd_, tmp, sizeof tmp);
        if (n < 0) {
            if (errno == EINTR) continue;
            return false;
        }
        if (n == 0) break;
        buf_.append(tmp, (size_t)n);
    }
    int line_no = 0;
    each_line(buf_, [&](const std::string &line) {
        if (line_no++ < 2) return;  // two header lines
        size_t colon = line.find(':');
        if (colon == std::string::npos) return;
        IfCounters c;
        c.name = trim(line.substr(0, colon));
        std::string rest = line.substr(colon + 1);
        const char *p = rest.c_str();
        unsigned long long v[16];
        int k = 0;
        for (; k < 16; k++) {
            char *end;
            errno = 0;
            v[k] = strtoull(p, &end, 10);
            if (end == p || errno) break;
            p = end;
        }
        if (k < 9 || c.name.empty()) return;  // rx: 8 fields, then tx bytes
        c.rx = v[0];
        c.tx = v[8];
        out.push_back(std::move(c));
    });
    return true;
}

void DevReader::close() {
    if (fd_ >= 0) ::close(fd_);
    fd_ = -1;
    std::string().swap(buf_);
}

// ---------------------------------------------------------------- routes

static bool hex_nibble(char c, int &v) {
    if (c >= '0' && c <= '9') v = c - '0';
    else if (c >= 'a' && c <= 'f') v = c - 'a' + 10;
    else if (c >= 'A' && c <= 'F') v = c - 'A' + 10;
    else return false;
    return true;
}

Route read_default_route() {
    Route best;
    unsigned long best_metric = ~0ul;
    std::string text;
    if (read_file("/proc/net/route", text, 1 << 20)) {
        int line_no = 0;
        each_line(text, [&](const std::string &line) {
            if (line_no++ == 0) return;
            char ifn[IFNAMSIZ + 1] = "";
            unsigned int dest = 0, gw = 0, flags = 0, refcnt = 0, use = 0, metric = 0, mask = 0;
            if (sscanf(line.c_str(), "%16s %x %x %x %u %u %u %x", ifn, &dest, &gw, &flags, &refcnt, &use, &metric,
                       &mask) != 8)
                return;
            if (dest != 0 || mask != 0 || !(flags & 0x1) || (flags & 0x200)) return;  // RTF_UP, not RTF_REJECT
            if (!valid_ifname(ifn) || metric >= best_metric) return;
            best_metric = metric;
            best.ok = true;
            best.ifname = ifn;
            best.gw4 = (flags & 0x2) ? gw : 0;  // the file holds it in network order already
            best.gw = best.gw4 ? Addr::v4(best.gw4).str() : "";
        });
    }
    if (best.ok) return best;
    if (read_file("/proc/net/ipv6_route", text, 4 << 20)) {
        each_line(text, [&](const std::string &line) {
            char dst[33] = "", src[33] = "", nh[33] = "", ifn[IFNAMSIZ + 1] = "";
            unsigned int dlen = 0, slen = 0, metric = 0, refcnt = 0, use = 0, flags = 0;
            if (sscanf(line.c_str(), "%32s %x %32s %x %32s %x %x %x %x %16s", dst, &dlen, src, &slen, nh, &metric,
                       &refcnt, &use, &flags, ifn) != 10)
                return;
            if (dlen != 0 || strspn(dst, "0") != 32 || !(flags & 0x1) || (flags & 0x200)) return;
            if (!valid_ifname(ifn) || !strcmp(ifn, "lo") || metric >= best_metric || strlen(nh) != 32) return;
            Addr a;
            for (int i = 0; i < 16; i++) {
                int hi, lo;
                if (!hex_nibble(nh[2 * i], hi) || !hex_nibble(nh[2 * i + 1], lo)) return;
                a.b[i] = (uint8_t)(hi << 4 | lo);
            }
            best_metric = metric;
            best.ok = true;
            best.ifname = ifn;
            best.gw4 = 0;
            best.gw = (flags & 0x2) && !a.is_any() ? a.str() : "";
        });
    }
    return best;
}

// ---------------------------------------------------------------- interface details

IfInfo read_if_info(const std::string &ifname) {
    IfInfo r;
    if (!valid_ifname(ifname)) return r;
    r.ifindex = (int)if_nametoindex(ifname.c_str());
    ifaddrs *ifa = nullptr;
    int v6_rank = 0;  // 2 = global unicast, 1 = unique local
    if (getifaddrs(&ifa) == 0) {
        for (ifaddrs *i = ifa; i; i = i->ifa_next) {
            if (!i->ifa_addr || !i->ifa_name || ifname != i->ifa_name) continue;
            char s[INET6_ADDRSTRLEN] = "";
            if (i->ifa_addr->sa_family == AF_INET && r.ip4.empty()) {
                auto *sin = (sockaddr_in *)i->ifa_addr;
                inet_ntop(AF_INET, &sin->sin_addr, s, sizeof s);
                r.ip4 = s;
                if (i->ifa_netmask) r.prefix4 = __builtin_popcount(((sockaddr_in *)i->ifa_netmask)->sin_addr.s_addr);
            } else if (i->ifa_addr->sa_family == AF_INET6) {
                auto *sin6 = (sockaddr_in6 *)i->ifa_addr;
                const uint8_t *b = sin6->sin6_addr.s6_addr;
                int rank = (b[0] & 0xe0) == 0x20 ? 2 : (b[0] & 0xfe) == 0xfc ? 1 : 0;
                if (rank > v6_rank) {
                    v6_rank = rank;
                    inet_ntop(AF_INET6, b, s, sizeof s);
                    r.ip6 = s;
                }
            }
        }
        freeifaddrs(ifa);
    }
    std::string sys = "/sys/class/net/" + ifname;
    struct stat st;
    r.wireless = stat((sys + "/wireless").c_str(), &st) == 0 || stat((sys + "/phy80211").c_str(), &st) == 0;
    std::string sp;
    if (!r.wireless && read_file(sys + "/speed", sp, 64)) {
        long v = strtol(sp.c_str(), nullptr, 10);
        if (v > 0 && v < 10000000) r.speed = (int)v;
    }
    return r;
}

// ---------------------------------------------------------------- netlink plumbing

// Calls f(type, payload, len) for each attribute in [p, p + len). Stops at the first malformed one.
template <class F> static void each_attr(const uint8_t *p, size_t len, F f) {
    while (len >= 4) {
        uint16_t alen, type;
        memcpy(&alen, p, 2);
        memcpy(&type, p + 2, 2);
        if (alen < 4 || alen > len) break;
        f((uint16_t)(type & NLA_TYPE_MASK), p + 4, (size_t)alen - 4);
        size_t adv = NLA_ALIGN((size_t)alen);
        if (adv >= len) break;
        p += adv;
        len -= adv;
    }
}

static bool attr_u32(const uint8_t *p, size_t n, uint32_t &v) {
    if (n < 4) return false;
    memcpy(&v, p, 4);
    return true;
}
static bool attr_u16(const uint8_t *p, size_t n, uint16_t &v) {
    if (n < 2) return false;
    memcpy(&v, p, 2);
    return true;
}

// A request being built: header first, attributes appended.
struct NlReq {
    alignas(8) uint8_t d[256];
    size_t n = 0;
    bool ok = true;
    void header(uint16_t type, uint16_t flags, uint32_t seq) {
        nlmsghdr h{};
        h.nlmsg_type = type;
        h.nlmsg_flags = flags;
        h.nlmsg_seq = seq;
        memcpy(d, &h, sizeof h);
        n = NLMSG_HDRLEN;
    }
    void put(const void *p, size_t len) {  // raw bytes, padded to 4
        size_t al = NLA_ALIGN(len);
        if (n + al > sizeof d) {
            ok = false;
            return;
        }
        memcpy(d + n, p, len);
        memset(d + n + len, 0, al - len);
        n += al;
    }
    void attr(uint16_t type, const void *p, size_t len) {
        if (len > 0xffff - 4) {
            ok = false;
            return;
        }
        uint16_t hdr[2] = {(uint16_t)(len + 4), type};
        put(hdr, 4);
        put(p, len);
    }
    bool send(int fd) {
        if (!ok) return false;
        uint32_t len = (uint32_t)n;
        memcpy(d, &len, 4);  // nlmsg_len
        sockaddr_nl k{};
        k.nl_family = AF_NETLINK;
        return sendto(fd, d, n, 0, (sockaddr *)&k, sizeof k) == (ssize_t)n;
    }
};

static int nl_socket(int proto) {
    int fd = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, proto);
    if (fd < 0) return -1;
    timeval tv{0, 300 * 1000};  // replies come at once; never hang the UI on a stuck kernel
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    return fd;
}

// Receives the replies to request `seq`; f(hdr, payload, len) for each data message.
// Returns false on error, timeout or a truncated message.
template <class F> static bool nl_receive(int fd, uint32_t seq, std::vector<char> &buf, bool dump, F f) {
    if (buf.size() < 65536) buf.resize(65536);
    for (int rounds = 0; rounds < 100000; rounds++) {
        iovec iov{buf.data(), buf.size()};
        sockaddr_nl from{};
        msghdr mh{};
        mh.msg_name = &from;
        mh.msg_namelen = sizeof from;
        mh.msg_iov = &iov;
        mh.msg_iovlen = 1;
        ssize_t got = recvmsg(fd, &mh, 0);
        if (got < 0) {
            if (errno == EINTR) continue;
            return false;
        }
        if (mh.msg_flags & MSG_TRUNC) return false;
        if (from.nl_pid != 0) continue;  // only the kernel
        size_t left = (size_t)got;
        const char *p = buf.data();
        bool done = false;
        while (left >= sizeof(nlmsghdr)) {
            nlmsghdr h;
            memcpy(&h, p, sizeof h);
            if (h.nlmsg_len < sizeof h || h.nlmsg_len > left) return false;
            if (h.nlmsg_seq == seq) {
                if (h.nlmsg_type == NLMSG_DONE) done = true;
                else if (h.nlmsg_type == NLMSG_ERROR) {
                    int err = -1;
                    if (h.nlmsg_len >= NLMSG_LENGTH(sizeof(int))) memcpy(&err, p + NLMSG_HDRLEN, sizeof err);
                    if (err != 0) return false;
                    done = true;  // an ack
                } else f(h, (const uint8_t *)p + NLMSG_HDRLEN, (size_t)h.nlmsg_len - NLMSG_HDRLEN);
                if (!dump && !(h.nlmsg_flags & NLM_F_MULTI)) done = true;
            }
            size_t adv = NLMSG_ALIGN((size_t)h.nlmsg_len);
            if (adv >= left) break;
            p += adv;
            left -= adv;
        }
        if (done) return true;
    }
    return false;
}

// ---------------------------------------------------------------- nl80211

bool Nl80211::open() {
    if (fd_ >= 0 && family_ > 0) return true;
    close();
    fd_ = nl_socket(NETLINK_GENERIC);
    if (fd_ < 0) return false;
    NlReq q;
    q.header(GENL_ID_CTRL, NLM_F_REQUEST, ++seq_);
    genlmsghdr g{};
    g.cmd = CTRL_CMD_GETFAMILY;
    g.version = 1;
    q.put(&g, sizeof g);
    q.attr(CTRL_ATTR_FAMILY_NAME, "nl80211", 8);
    std::vector<char> buf;
    if (!q.send(fd_)) return false;
    nl_receive(fd_, seq_, buf, false, [&](const nlmsghdr &, const uint8_t *p, size_t n) {
        if (n < GENL_HDRLEN) return;
        each_attr(p + GENL_HDRLEN, n - GENL_HDRLEN, [&](uint16_t t, const uint8_t *a, size_t al) {
            uint16_t id;
            if (t == CTRL_ATTR_FAMILY_ID && attr_u16(a, al, id)) family_ = id;
        });
    });
    return family_ > 0;
}

void Nl80211::close() {
    if (fd_ >= 0) ::close(fd_);
    fd_ = -1;
    family_ = -1;
}

static double rate_mbps(const uint8_t *p, size_t n) {
    uint32_t r32 = 0;
    uint16_t r16 = 0;
    double r = 0;
    each_attr(p, n, [&](uint16_t t, const uint8_t *a, size_t al) {
        if (t == NL80211_RATE_INFO_BITRATE32 && attr_u32(a, al, r32)) r = r32 / 10.0;
        else if (t == NL80211_RATE_INFO_BITRATE && r == 0 && attr_u16(a, al, r16)) r = r16 / 10.0;
    });
    return r;  // the kernel's unit is 100 kbit/s
}

// /proc/net/wireless: "wlp3s0: 0000   44.  -66.  -256 ..." (link quality, signal dBm, noise).
static int proc_wireless_signal(const std::string &ifname) {
    std::string text;
    if (!read_file("/proc/net/wireless", text, 65536)) return 0;
    int sig = 0;
    each_line(text, [&](const std::string &line) {
        size_t colon = line.find(':');
        if (colon == std::string::npos || trim(line.substr(0, colon)) != ifname) return;
        unsigned status = 0;
        double link = 0, level = 0;
        if (sscanf(line.c_str() + colon + 1, " %x %lf %lf", &status, &link, &level) == 3 && level < 0 && level > -150)
            sig = (int)level;
    });
    return sig;
}

bool Nl80211::query(int ifindex, const std::string &ifname, Wifi &w) {
    w = Wifi{};
    if (ifindex <= 0) return false;
    if (open()) {
        std::vector<char> buf;
        uint32_t idx = (uint32_t)ifindex;
        NlReq q;
        q.header((uint16_t)family_, NLM_F_REQUEST, ++seq_);
        genlmsghdr g{};
        g.cmd = NL80211_CMD_GET_INTERFACE;
        q.put(&g, sizeof g);
        q.attr(NL80211_ATTR_IFINDEX, &idx, 4);
        bool ok = q.send(fd_) && nl_receive(fd_, seq_, buf, false, [&](const nlmsghdr &, const uint8_t *p, size_t n) {
            if (n < GENL_HDRLEN) return;
            each_attr(p + GENL_HDRLEN, n - GENL_HDRLEN, [&](uint16_t t, const uint8_t *a, size_t al) {
                uint32_t v;
                if (t == NL80211_ATTR_SSID && al <= 32) w.ssid.assign((const char *)a, al);
                else if (t == NL80211_ATTR_WIPHY_FREQ && attr_u32(a, al, v)) w.freq = (int)v;
            });
        });
        if (!ok) close();  // e.g. the socket broke; reopen next time

        bool have_sta = false;
        if (ok) {
            NlReq s;
            s.header((uint16_t)family_, NLM_F_REQUEST | NLM_F_DUMP, ++seq_);
            genlmsghdr g2{};
            g2.cmd = NL80211_CMD_GET_STATION;
            s.put(&g2, sizeof g2);
            s.attr(NL80211_ATTR_IFINDEX, &idx, 4);
            ok = s.send(fd_) && nl_receive(fd_, seq_, buf, true, [&](const nlmsghdr &, const uint8_t *p, size_t n) {
                if (n < GENL_HDRLEN || have_sta) return;  // a station interface has one peer: the AP
                each_attr(p + GENL_HDRLEN, n - GENL_HDRLEN, [&](uint16_t t, const uint8_t *a, size_t al) {
                    if (t != NL80211_ATTR_STA_INFO) return;
                    have_sta = true;
                    each_attr(a, al, [&](uint16_t st, const uint8_t *b, size_t bl) {
                        uint32_t v;
                        if ((st == NL80211_STA_INFO_SIGNAL_AVG || (st == NL80211_STA_INFO_SIGNAL && w.signal == 0)) &&
                            bl >= 1) {
                            int8_t s8;
                            memcpy(&s8, b, 1);
                            if (s8 < 0) w.signal = s8;
                        } else if (st == NL80211_STA_INFO_TX_BITRATE) w.tx_rate = rate_mbps(b, bl);
                        else if (st == NL80211_STA_INFO_RX_BITRATE) w.rx_rate = rate_mbps(b, bl);
                        else if (st == NL80211_STA_INFO_TX_PACKETS && attr_u32(b, bl, v)) w.tx_packets = v;
                        else if (st == NL80211_STA_INFO_TX_RETRIES && attr_u32(b, bl, v)) {
                            w.tx_retries = v;
                            w.have_retries = true;
                        } else if (st == NL80211_STA_INFO_TX_FAILED && attr_u32(b, bl, v)) w.tx_failed = v;
                    });
                });
            });
            if (!ok) close();
        }
        w.ok = have_sta;
    }
    if (w.signal == 0) {
        w.signal = proc_wireless_signal(ifname);
        if (w.signal) w.ok = true;
    }
    return w.ok;
}

// ---------------------------------------------------------------- sock_diag

static const int ST_LISTEN = 10;
// TCP states with an owner that can move data: ESTABLISHED, SYN_SENT, FIN_WAIT1/2, CLOSE_WAIT,
// LAST_ACK, CLOSING. Leaving out LISTEN and TIME_WAIT skips whole kernel tables in the dump.
static const uint32_t TCP_ACTIVE = 1u << 1 | 1u << 2 | 1u << 4 | 1u << 5 | 1u << 8 | 1u << 9 | 1u << 11;

static_assert(sizeof(inet_diag_sockid) == sizeof(Sock::raw_id), "inet_diag_sockid size");

// One reply message (inet_diag_msg + attributes, n bytes) into s. False if it isn't one.
static bool parse_diag(int proto, const uint8_t *p, size_t n, Sock &s) {
    if (n < sizeof(inet_diag_msg)) return false;
    inet_diag_msg m;
    memcpy(&m, p, sizeof m);
    s = Sock{};
    s.proto = (uint8_t)proto;
    s.state = m.idiag_state;
    s.family = m.idiag_family;
    memcpy(s.raw_id, &m.id, sizeof s.raw_id);
    s.lport = ntohs(m.id.idiag_sport);
    s.rport = ntohs(m.id.idiag_dport);
    if (m.idiag_family == AF_INET) {
        s.laddr = Addr::v4(m.id.idiag_src[0]);
        s.raddr = Addr::v4(m.id.idiag_dst[0]);
    } else if (m.idiag_family == AF_INET6) {
        memcpy(s.laddr.b, m.id.idiag_src, 16);
        memcpy(s.raddr.b, m.id.idiag_dst, 16);
    } else return false;
    s.uid = m.idiag_uid;
    s.inode = m.idiag_inode;
    s.cookie = (uint64_t)m.id.idiag_cookie[0] | (uint64_t)m.id.idiag_cookie[1] << 32;
    size_t off = NLMSG_ALIGN(sizeof m);
    if (n > off)
        each_attr(p + off, n - off, [&](uint16_t t, const uint8_t *a, size_t al) {
            if (t != INET_DIAG_INFO) return;
            // tcp_info grows with kernel versions: read only the fields the reply has.
            const size_t o_acked = offsetof(tcp_info, tcpi_bytes_acked), o_recv = offsetof(tcp_info, tcpi_bytes_received),
                         o_sent = offsetof(tcp_info, tcpi_bytes_sent);
            if (al < o_recv + 8) return;
            uint64_t acked = 0, recvd = 0, sent = 0;
            memcpy(&acked, a + o_acked, 8);
            memcpy(&recvd, a + o_recv, 8);
            if (al >= o_sent + 8) memcpy(&sent, a + o_sent, 8);
            s.rx = recvd;
            s.tx = sent ? sent : acked;  // bytes_sent counts retransmissions too, like the wire
            s.have_bytes = true;
        });
    if (s.state == ST_LISTEN && proto == IPPROTO_TCP) s.have_bytes = false;
    return true;
}

bool SockDiag::dump_one(int family, int proto, std::vector<Sock> &out) {
    NlReq q;
    q.header(SOCK_DIAG_BY_FAMILY, NLM_F_REQUEST | NLM_F_DUMP, ++seq_);
    inet_diag_req_v2 r{};
    r.sdiag_family = (uint8_t)family;
    r.sdiag_protocol = (uint8_t)proto;
    // UDP: all (unconnected sockets are in CLOSE). TCP: listening sockets matter only for the
    // first packets of an incoming connection, which then gets its own socket.
    r.idiag_states = proto == IPPROTO_TCP ? TCP_ACTIVE : ~0u;
    if (proto == IPPROTO_TCP) r.idiag_ext = 1 << (INET_DIAG_INFO - 1);
    q.put(&r, sizeof r);
    if (!q.send(fd_)) return false;
    return nl_receive(fd_, seq_, buf_, true, [&](const nlmsghdr &h, const uint8_t *p, size_t n) {
        Sock s;
        if (h.nlmsg_type == SOCK_DIAG_BY_FAMILY && parse_diag(proto, p, n, s)) out.push_back(s);
    });
}

bool SockDiag::query(const std::vector<Sock> &which, std::vector<Sock> &out) {
    out.clear();
    if (which.empty()) return true;
    if (fd_ < 0) fd_ = nl_socket(NETLINK_SOCK_DIAG);
    if (fd_ < 0) return false;
    const size_t per = NLMSG_ALIGN(NLMSG_HDRLEN + sizeof(inet_diag_req_v2));
    const size_t batch = 128;  // replies to one batch fit the socket's receive buffer
    std::vector<char> req;
    for (size_t first = 0; first < which.size(); first += batch) {
        size_t cnt = std::min(batch, which.size() - first);
        req.assign(per * cnt, 0);
        uint32_t seq0 = seq_ + 1;
        for (size_t i = 0; i < cnt; i++) {
            const Sock &k = which[first + i];
            nlmsghdr h{};
            h.nlmsg_len = (uint32_t)(NLMSG_HDRLEN + sizeof(inet_diag_req_v2));
            h.nlmsg_type = SOCK_DIAG_BY_FAMILY;
            h.nlmsg_flags = NLM_F_REQUEST;
            h.nlmsg_seq = ++seq_;
            inet_diag_req_v2 r{};
            r.sdiag_family = k.family;
            r.sdiag_protocol = IPPROTO_TCP;
            r.idiag_states = ~0u;
            r.idiag_ext = 1 << (INET_DIAG_INFO - 1);
            memcpy(&r.id, k.raw_id, sizeof r.id);
            memcpy(req.data() + i * per, &h, sizeof h);
            memcpy(req.data() + i * per + NLMSG_HDRLEN, &r, sizeof r);
        }
        sockaddr_nl kn{};
        kn.nl_family = AF_NETLINK;
        if (sendto(fd_, req.data(), req.size(), 0, (sockaddr *)&kn, sizeof kn) != (ssize_t)req.size()) {
            close();
            return false;
        }
        // One answer per request: the socket, or an error (ENOENT: it closed).
        size_t answered = 0;
        if (buf_.size() < 65536) buf_.resize(65536);
        while (answered < cnt) {
            ssize_t got = recv(fd_, buf_.data(), buf_.size(), 0);
            if (got < 0) {
                if (errno == EINTR) continue;
                close();  // timeout or error: start over with a fresh socket next time
                return false;
            }
            size_t left = (size_t)got;
            const char *p = buf_.data();
            while (left >= sizeof(nlmsghdr)) {
                nlmsghdr h;
                memcpy(&h, p, sizeof h);
                if (h.nlmsg_len < sizeof h || h.nlmsg_len > left) break;
                if (h.nlmsg_seq >= seq0 && h.nlmsg_seq < seq0 + cnt) {
                    if (h.nlmsg_type == NLMSG_ERROR) answered++;
                    else if (h.nlmsg_type == SOCK_DIAG_BY_FAMILY) {
                        answered++;
                        Sock s;
                        if (parse_diag(IPPROTO_TCP, (const uint8_t *)p + NLMSG_HDRLEN, (size_t)h.nlmsg_len - NLMSG_HDRLEN, s))
                            out.push_back(s);
                    }
                }
                size_t adv = NLMSG_ALIGN((size_t)h.nlmsg_len);
                if (adv >= left) break;
                p += adv;
                left -= adv;
            }
        }
    }
    return true;
}

bool SockDiag::dump(std::vector<Sock> &out, bool udp) {
    out.clear();
    if (fd_ < 0) fd_ = nl_socket(NETLINK_SOCK_DIAG);
    if (fd_ < 0) return false;
    bool ok = dump_one(AF_INET, IPPROTO_TCP, out) && dump_one(AF_INET6, IPPROTO_TCP, out);
    if (ok && udp) ok = dump_one(AF_INET, IPPROTO_UDP, out) && dump_one(AF_INET6, IPPROTO_UDP, out);
    if (!ok) close();  // leftovers of a failed dump would confuse the next one
    return ok;
}

void SockDiag::close() {
    if (fd_ >= 0) ::close(fd_);
    fd_ = -1;
    std::vector<char>().swap(buf_);
}

// ---------------------------------------------------------------- processes

static bool all_digits(const char *s) {
    if (!*s) return false;
    for (; *s; s++)
        if (*s < '0' || *s > '9') return false;
    return true;
}

// Reads the socket inodes in one process's fd folder (opened relative to /proc).
static void scan_fds(int procfd, const char *pid_s, int pid, uid_t me, std::unordered_map<uint64_t, int> &out) {
    int pfd = openat(procfd, pid_s, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (pfd < 0) return;
    struct stat st;
    if (fstat(pfd, &st) != 0 || (me != 0 && st.st_uid != me)) {  // not ours: its fds are off limits
        close(pfd);
        return;
    }
    int fdd = openat(pfd, "fd", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    close(pfd);
    if (fdd < 0) return;
    DIR *fds = fdopendir(fdd);
    if (!fds) {
        close(fdd);
        return;
    }
    while (dirent *f = readdir(fds)) {
        if (f->d_name[0] == '.') continue;
        char link[64];
        ssize_t n = readlinkat(fdd, f->d_name, link, sizeof link - 1);
        if (n < 10 || memcmp(link, "socket:[", 8) != 0) continue;
        link[n] = 0;
        char *end;
        unsigned long long ino = strtoull(link + 8, &end, 10);
        if (*end != ']' || ino == 0) continue;
        auto it = out.find(ino);
        if (it == out.end()) out.emplace(ino, pid);
        else if (it->second < pid) it->second = pid;
    }
    closedir(fds);  // closes fdd
}

void scan_socket_inodes(std::unordered_map<uint64_t, int> &out) {
    out.clear();
    DIR *proc = opendir("/proc");
    if (!proc) return;
    uid_t me = getuid();
    while (dirent *e = readdir(proc)) {
        if (!all_digits(e->d_name)) continue;
        long pid = strtol(e->d_name, nullptr, 10);
        if (pid <= 0 || pid > 1 << 30) continue;
        scan_fds(dirfd(proc), e->d_name, (int)pid, me, out);
    }
    closedir(proc);
}

void scan_pid_sockets(int pid, std::unordered_map<uint64_t, int> &out) {
    if (pid <= 0) return;
    int procfd = open("/proc", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (procfd < 0) return;
    char s[16];
    snprintf(s, sizeof s, "%d", pid);
    scan_fds(procfd, s, pid, getuid(), out);
    close(procfd);
}

static std::string base_name(const std::string &p) {
    size_t s = p.find_last_of("/\\");
    return s == std::string::npos ? p : p.substr(s + 1);
}

std::string proc_name(int pid) {
    char path[64];
    snprintf(path, sizeof path, "/proc/%d/cmdline", pid);
    std::string cmd;
    std::string name;
    if (read_file(path, cmd, 4096) && !cmd.empty()) {
        std::string a0 = cmd.substr(0, strnlen(cmd.c_str(), cmd.size()));
        if (a0.find(' ') == std::string::npos && a0.find(':') == std::string::npos) name = base_name(a0);
        // Interpreters: show the script too ("python3 sync.py").
        static const char *interp[] = {"python", "python2", "python3", "perl", "ruby", "node", "bash", "sh", "lua"};
        bool is_interp = false;
        for (const char *i : interp) is_interp |= name == i || (name.rfind("python3.", 0) == 0 && name.size() < 12);
        if (is_interp && a0.size() + 1 < cmd.size()) {
            const char *a1 = cmd.c_str() + a0.size() + 1;
            std::string arg(a1, strnlen(a1, cmd.size() - a0.size() - 1));
            if (!arg.empty() && arg[0] != '-') name += " " + base_name(arg);
        }
    }
    if (name.empty()) {
        snprintf(path, sizeof path, "/proc/%d/comm", pid);
        if (read_file(path, name, 64)) name = trim(name);
    }
    if (name.empty()) name = "pid " + std::to_string(pid);
    return printable(name, 48);
}

int proc_ppid(int pid) {
    char path[64];
    snprintf(path, sizeof path, "/proc/%d/stat", pid);
    std::string st;
    if (!read_file(path, st, 4096)) return 0;
    size_t rp = st.rfind(')');  // the name may hold spaces and parentheses
    if (rp == std::string::npos || rp + 4 >= st.size()) return 0;
    char state;
    int ppid = 0;
    if (sscanf(st.c_str() + rp + 1, " %c %d", &state, &ppid) != 2) return 0;
    return ppid;
}

std::string user_name(uint32_t uid) {
    passwd pw, *res = nullptr;
    char buf[4096];
    if (getpwuid_r((uid_t)uid, &pw, buf, sizeof buf, &res) == 0 && res && res->pw_name)
        return printable(res->pw_name, 32);
    return "uid " + std::to_string(uid);
}

// ---------------------------------------------------------------- ping

double realtime_ms() {
    timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return ts.tv_sec * 1e3 + ts.tv_nsec / 1e6;
}

static void enable_timestamps(int fd) {
    int one = 1;
    setsockopt(fd, SOL_SOCKET, SO_TIMESTAMPNS, &one, sizeof one);
}

// recvmsg with the receive timestamp (SO_TIMESTAMPNS) taken out of the control data.
static ssize_t recv_stamped(int fd, void *buf, size_t len, sockaddr *from, socklen_t *fromlen, double &t_ms) {
    iovec iov{buf, len};
    alignas(cmsghdr) char ctl[CMSG_SPACE(sizeof(timespec)) + 64];
    msghdr mh{};
    mh.msg_name = from;
    mh.msg_namelen = from ? *fromlen : 0;
    mh.msg_iov = &iov;
    mh.msg_iovlen = 1;
    mh.msg_control = ctl;
    mh.msg_controllen = sizeof ctl;
    ssize_t n = recvmsg(fd, &mh, 0);
    t_ms = -1;
    if (n < 0) return n;
    if (fromlen) *fromlen = mh.msg_namelen;
    for (cmsghdr *c = CMSG_FIRSTHDR(&mh); c; c = CMSG_NXTHDR(&mh, c))
        if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_TIMESTAMPNS && c->cmsg_len >= CMSG_LEN(sizeof(timespec))) {
            timespec ts;
            memcpy(&ts, CMSG_DATA(c), sizeof ts);
            t_ms = ts.tv_sec * 1e3 + ts.tv_nsec / 1e6;
        }
    return n;
}

bool Pinger::open() {
    close();
    fd_ = socket(AF_INET, SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC, IPPROTO_ICMP);
    if (fd_ >= 0) enable_timestamps(fd_);
    return fd_ >= 0;
}

void Pinger::close() {
    if (fd_ >= 0) ::close(fd_);
    fd_ = -1;
}

bool Pinger::send(uint32_t dst, uint16_t seq, double &sent_ms) {
    if (fd_ < 0) return false;
    uint8_t pkt[24] = {};
    icmphdr h{};
    h.type = ICMP_ECHO;
    h.un.echo.sequence = htons(seq);  // the kernel fills in the id and the checksum
    memcpy(pkt, &h, sizeof h);
    memcpy(pkt + sizeof h, "qnet", 4);
    sockaddr_in to{};
    to.sin_family = AF_INET;
    to.sin_addr.s_addr = dst;
    sent_ms = realtime_ms();
    return sendto(fd_, pkt, sizeof pkt, 0, (sockaddr *)&to, sizeof to) == (ssize_t)sizeof pkt;
}

bool Pinger::recv(uint32_t &src, uint16_t &seq, double &recv_ms) {
    for (;;) {
        uint8_t buf[512];
        sockaddr_in from{};
        socklen_t fl = sizeof from;
        ssize_t n = recv_stamped(fd_, buf, sizeof buf, (sockaddr *)&from, &fl, recv_ms);
        if (n < 0) return false;  // EAGAIN: nothing more
        if ((size_t)n < sizeof(icmphdr) || fl < sizeof from) continue;
        icmphdr h;
        memcpy(&h, buf, sizeof h);
        if (h.type != ICMP_ECHOREPLY) continue;
        src = from.sin_addr.s_addr;
        seq = ntohs(h.un.echo.sequence);
        return true;
    }
}

// ---------------------------------------------------------------- DNS

bool DnsProbe::start(const std::string &server, const std::string &name, double &sent_ms) {
    close();
    sockaddr_storage ss{};
    socklen_t sl = 0;
    auto *s4 = (sockaddr_in *)&ss;
    auto *s6 = (sockaddr_in6 *)&ss;
    if (inet_pton(AF_INET, server.c_str(), &s4->sin_addr) == 1) {
        s4->sin_family = AF_INET;
        s4->sin_port = htons(53);
        sl = sizeof *s4;
    } else if (inet_pton(AF_INET6, server.c_str(), &s6->sin6_addr) == 1) {
        s6->sin6_family = AF_INET6;
        s6->sin6_port = htons(53);
        sl = sizeof *s6;
    } else return false;

    // Query: header, the name as length-prefixed labels, type A, class IN.
    uint8_t q[512];
    size_t n = 12;
    if (getrandom(&id_, sizeof id_, GRND_NONBLOCK) != (ssize_t)sizeof id_) id_ = (uint16_t)(getpid() ^ time(nullptr));
    uint16_t hdr[6] = {htons(id_), htons(0x0100), htons(1), 0, 0, 0};  // recursion desired, one question
    memcpy(q, hdr, 12);
    size_t pos = 0;
    while (pos < name.size()) {
        size_t dot = name.find('.', pos);
        if (dot == std::string::npos) dot = name.size();
        size_t len = dot - pos;
        if (len == 0 || len > 63 || n + 1 + len + 5 > sizeof q || name.size() > 253) return false;
        q[n++] = (uint8_t)len;
        memcpy(q + n, name.data() + pos, len);
        n += len;
        pos = dot + 1;
    }
    if (n == 12) return false;
    q[n++] = 0;
    uint16_t tail[2] = {htons(1), htons(1)};
    memcpy(q + n, tail, 4);
    n += 4;

    fd_ = socket(ss.ss_family, SOCK_DGRAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
    if (fd_ < 0) return false;
    enable_timestamps(fd_);
    if (connect(fd_, (sockaddr *)&ss, sl) != 0) {
        close();
        return false;
    }
    sent_ms = realtime_ms();
    if (::send(fd_, q, n, 0) != (ssize_t)n) {
        close();
        return false;
    }
    return true;
}

void DnsProbe::close() {
    if (fd_ >= 0) ::close(fd_);
    fd_ = -1;
}

bool DnsProbe::recv(int &rcode, double &recv_ms) {
    if (fd_ < 0) return false;
    for (;;) {
        uint8_t buf[1500];
        ssize_t n = recv_stamped(fd_, buf, sizeof buf, nullptr, nullptr, recv_ms);
        if (n < 0) {
            if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) return false;
            rcode = -1;  // e.g. ECONNREFUSED: nothing listens on port 53 there
            return true;
        }
        if (n < 12) continue;
        uint16_t id, flags;
        memcpy(&id, buf, 2);
        memcpy(&flags, buf + 2, 2);
        id = ntohs(id);
        flags = ntohs(flags);
        if (id != id_ || !(flags & 0x8000)) continue;  // not our answer
        rcode = flags & 0xf;
        return true;
    }
}

static std::string first_nameserver(const std::string &path) {
    std::string text, found;
    if (!read_file(path, text, 65536)) return "";
    each_line(text, [&](const std::string &raw) {
        if (!found.empty()) return;
        std::string line = trim(raw);
        if (line.rfind("nameserver", 0) != 0) return;
        std::string v = trim(line.substr(10));
        size_t sp = v.find_first_of(" \t#;");
        if (sp != std::string::npos) v = v.substr(0, sp);
        if (v.find('%') != std::string::npos) return;  // link-local with a scope: skip
        in6_addr a6;
        in_addr a4;
        if (inet_pton(AF_INET, v.c_str(), &a4) == 1 || inet_pton(AF_INET6, v.c_str(), &a6) == 1) found = v;
    });
    return found;
}

std::string system_dns_server() {
    std::string s = first_nameserver("/etc/resolv.conf");
    if (s == "127.0.0.53" || s == "127.0.0.54" || s.empty()) {
        std::string up = first_nameserver("/run/systemd/resolve/resolv.conf");
        if (!up.empty()) return up;
    }
    return s;
}

// ---------------------------------------------------------------- text

std::string printable(const std::string &s, size_t max_bytes) {
    std::string out;
    out.reserve(std::min(s.size(), max_bytes));
    size_t i = 0;
    while (i < s.size()) {
        unsigned char c = (unsigned char)s[i];
        size_t len = 0;
        uint32_t cp = 0;
        if (c < 0x80) len = 1, cp = c;
        else if ((c & 0xe0) == 0xc0) len = 2, cp = c & 0x1f;
        else if ((c & 0xf0) == 0xe0) len = 3, cp = c & 0x0f;
        else if ((c & 0xf8) == 0xf0) len = 4, cp = c & 0x07;
        bool ok = len > 0 && i + len <= s.size();
        for (size_t k = 1; ok && k < len; k++) {
            unsigned char cc = (unsigned char)s[i + k];
            if ((cc & 0xc0) != 0x80) ok = false;
            else cp = cp << 6 | (cc & 0x3f);
        }
        if (ok) {
            static const uint32_t min_cp[5] = {0, 0, 0x80, 0x800, 0x10000};
            if (cp < min_cp[len] || cp > 0x10ffff || (cp >= 0xd800 && cp <= 0xdfff)) ok = false;
        }
        if (!ok) len = 1;
        bool ctrl = !ok || cp < 0x20 || cp == 0x7f || (cp >= 0x80 && cp < 0xa0);
        size_t add = ctrl ? 1 : len;
        if (out.size() + add > max_bytes) break;
        if (ctrl) out += '?';
        else out.append(s, i, len);
        i += len;
    }
    return out;
}
