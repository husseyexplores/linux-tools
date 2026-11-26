/* qnet-cap: the only part of qnet with a privilege (cap_net_raw, set by install.sh with setcap).
 *
 * It opens a packet socket that sees every IPv4/IPv6 packet on the non-loopback interfaces,
 * then drops all capabilities before it reads a single packet. A filter attached in the kernel
 * (and locked, so it can't be removed later) passes only the first 128 bytes of each packet:
 * the IP and TCP/UDP headers, never payloads. Packets land in a memory-mapped ring
 * (TPACKET_V3), which the kernel fills in blocks, so a busy link costs a few wakeups per second
 * instead of one per packet.
 *
 * The helper adds up bytes per flow (local address/port, remote address/port, protocol) and
 * writes only those totals to stdout when qnetd asks (one byte on stdin per batch). qnetd, which
 * runs without privileges, maps flows to processes. It exits when stdin closes or qnetd dies.
 *
 * Depends on libc and kernel headers only. */
#include "common.h"

#include <errno.h>
#include <linux/capability.h>
#include <linux/filter.h>
#include <linux/if_ether.h>
#include <linux/if_packet.h>
#include <net/if.h>
#include <netinet/in.h>
#include <poll.h>
#include <signal.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/syscall.h>

#define SNAP 128             /* bytes of each packet the filter lets through */
#define BLOCK_SIZE (1 << 17) /* ring: 16 blocks of 128 KiB = 2 MiB, mapped only while qnet is open */
#define BLOCK_NR 16
#define FRAME_SIZE 2048
#define BLOCK_TIMEOUT_MS 100 /* a block that isn't full is handed over after this long */

#define TABLE_BITS 12 /* flow table: 4096 slots, filled to at most 3/4 per batch */
#define TABLE_SIZE (1u << TABLE_BITS)
#define TABLE_MAX (TABLE_SIZE / 4 * 3)

struct flow {
    uint8_t used, proto;
    uint16_t lport, rport;
    uint8_t laddr[16], raddr[16];
    uint64_t rx, tx;
};

static struct flow table[TABLE_SIZE];
static uint16_t used_slots[TABLE_MAX];
static unsigned n_used;
static uint64_t overflow_rx, overflow_tx, seen_packets;

static uint32_t hash_key(uint8_t proto, uint16_t lp, uint16_t rp, const uint8_t *la, const uint8_t *ra) {
    uint32_t h = 2166136261u;
#define MIX(b) h = (h ^ (uint8_t)(b)) * 16777619u
    MIX(proto);
    MIX(lp), MIX(lp >> 8), MIX(rp), MIX(rp >> 8);
    for (int i = 0; i < 16; i++) MIX(la[i]);
    for (int i = 0; i < 16; i++) MIX(ra[i]);
#undef MIX
    return h;
}

static void account(uint8_t proto, uint16_t lp, uint16_t rp, const uint8_t *la, const uint8_t *ra, uint64_t len,
                    int out) {
    seen_packets++;
    uint32_t i = hash_key(proto, lp, rp, la, ra) & (TABLE_SIZE - 1);
    for (unsigned probe = 0; probe < TABLE_SIZE; probe++, i = (i + 1) & (TABLE_SIZE - 1)) {
        struct flow *f = &table[i];
        if (!f->used) {
            if (n_used >= TABLE_MAX) break; /* full: count it as overflow */
            f->used = 1;
            f->proto = proto;
            f->lport = lp;
            f->rport = rp;
            memcpy(f->laddr, la, 16);
            memcpy(f->raddr, ra, 16);
            f->rx = f->tx = 0;
            used_slots[n_used++] = (uint16_t)i;
        } else if (f->proto != proto || f->lport != lp || f->rport != rp || memcmp(f->laddr, la, 16) ||
                   memcmp(f->raddr, ra, 16))
            continue;
        if (out) f->tx += len;
        else f->rx += len;
        return;
    }
    if (out) overflow_tx += len;
    else overflow_rx += len;
}

static uint16_t be16(const uint8_t *p) { return (uint16_t)((p[0] << 8) | p[1]); }

static void v4_mapped(uint8_t *dst, const uint8_t *v4) {
    memset(dst, 0, 10);
    dst[10] = dst[11] = 0xff;
    memcpy(dst + 12, v4, 4);
}

/* One packet: p points at the IP header, n bytes of it are present (n <= SNAP), len is the
 * packet's real length. Every read below is checked against n. */
static void parse(const uint8_t *p, size_t n, uint64_t len, int out) {
    uint8_t src[16], dst[16], proto;
    size_t l4;  /* offset of the TCP/UDP header, or 0 when there are no ports to read */
    if (n < 1) return;
    int ver = p[0] >> 4;
    if (ver == 4) {
        if (n < 20) return;
        size_t ihl = (size_t)(p[0] & 15) * 4;
        if (ihl < 20) return;
        proto = p[9];
        v4_mapped(src, p + 12);
        v4_mapped(dst, p + 16);
        int frag_off = be16(p + 6) & 0x1fff;
        l4 = frag_off ? 0 : ihl;
    } else if (ver == 6) {
        if (n < 40) return;
        memcpy(src, p + 8, 16);
        memcpy(dst, p + 24, 16);
        proto = p[6];
        l4 = 40;
        /* Skip extension headers (bounded: at most 8, and never past the captured bytes). */
        for (int k = 0; k < 8 && l4; k++) {
            if (proto == 0 || proto == 43 || proto == 60) { /* hop-by-hop, routing, destination */
                if (l4 + 2 > n) {
                    l4 = 0;
                    break;
                }
                size_t hl = ((size_t)p[l4 + 1] + 1) * 8;
                proto = p[l4];
                l4 += hl;
            } else if (proto == 44) { /* fragment: ports only in the first one */
                if (l4 + 8 > n) {
                    l4 = 0;
                    break;
                }
                int off = be16(p + l4 + 2) >> 3;
                proto = p[l4];
                l4 = off ? 0 : l4 + 8;
            } else if (proto == 51) { /* authentication header */
                if (l4 + 2 > n) {
                    l4 = 0;
                    break;
                }
                size_t hl = ((size_t)p[l4 + 1] + 2) * 4;
                proto = p[l4];
                l4 += hl;
            } else break;
        }
    } else return;

    uint16_t sp = 0, dp = 0;
    if ((proto == IPPROTO_TCP || proto == IPPROTO_UDP || proto == IPPROTO_UDPLITE || proto == IPPROTO_SCTP) && l4 &&
        l4 + 4 <= n) {
        sp = be16(p + l4);
        dp = be16(p + l4 + 2);
    } else if (proto != IPPROTO_TCP && proto != IPPROTO_UDP) {
        sp = dp = 0; /* ICMP and others: one flow per address pair */
    }
    if (out) account(proto, sp, dp, src, dst, len, 1);
    else account(proto, dp, sp, dst, src, len, 0);
}

static int write_all(int fd, const void *buf, size_t n) {
    const char *p = buf;
    while (n) {
        ssize_t k = write(fd, p, n);
        if (k < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        p += k;
        n -= (size_t)k;
    }
    return 0;
}

static int send_rec(uint8_t kind, uint64_t rx, uint64_t tx) {
    struct qc_rec r;
    memset(&r, 0, sizeof r);
    r.kind = kind;
    r.rx = rx;
    r.tx = tx;
    return write_all(1, &r, sizeof r);
}

/* Write the batch and reset the table. */
static int flush(int fd) {
    static struct qc_rec buf[256];
    unsigned nb = 0;
    for (unsigned k = 0; k < n_used; k++) {
        struct flow *f = &table[used_slots[k]];
        struct qc_rec *r = &buf[nb++];
        memset(r, 0, sizeof *r);
        int v4 = !memcmp(f->laddr, "\0\0\0\0\0\0\0\0\0\0\xff\xff", 12);
        r->kind = v4 ? QC_FLOW4 : QC_FLOW6;
        r->proto = f->proto;
        r->lport = f->lport;
        r->rport = f->rport;
        memcpy(r->laddr, f->laddr, 16);
        memcpy(r->raddr, f->raddr, 16);
        r->rx = f->rx;
        r->tx = f->tx;
        memset(f, 0, sizeof *f);
        if (nb == sizeof buf / sizeof buf[0]) {
            if (write_all(1, buf, nb * sizeof buf[0])) return -1;
            nb = 0;
        }
    }
    if (nb && write_all(1, buf, nb * sizeof buf[0])) return -1;
    n_used = 0;
    struct tpacket_stats_v3 st;
    socklen_t sl = sizeof st;
    memset(&st, 0, sizeof st);
    getsockopt(fd, SOL_PACKET, PACKET_STATISTICS, &st, &sl); /* reading resets the kernel's counters */
    if (send_rec(QC_STATS, st.tp_drops, seen_packets)) return -1;
    if (send_rec(QC_END, overflow_rx, overflow_tx)) return -1;
    overflow_rx = overflow_tx = seen_packets = 0;
    return 0;
}

static uint8_t *ring;
static unsigned cur_block;

/* Hand every block the kernel has filled back after counting its packets. Offsets in the block
 * come from the kernel, but are still checked so a bad one can't send a read outside the block. */
static void drain(void) {
    for (unsigned k = 0; k < BLOCK_NR; k++) {
        uint8_t *blk = ring + (size_t)cur_block * BLOCK_SIZE;
        struct tpacket_block_desc *bd = (struct tpacket_block_desc *)blk;
        if (!(__atomic_load_n(&bd->hdr.bh1.block_status, __ATOMIC_ACQUIRE) & TP_STATUS_USER)) return;
        uint32_t num = bd->hdr.bh1.num_pkts;
        size_t off = bd->hdr.bh1.offset_to_first_pkt;
        for (uint32_t i = 0; i < num; i++) {
            if (off < sizeof *bd || off + sizeof(struct tpacket3_hdr) > BLOCK_SIZE) break;
            const struct tpacket3_hdr *h = (const struct tpacket3_hdr *)(blk + off);
            size_t sll_off = off + TPACKET_ALIGN(sizeof(struct tpacket3_hdr));
            if (sll_off + sizeof(struct sockaddr_ll) <= BLOCK_SIZE) {
                const struct sockaddr_ll *sll = (const struct sockaddr_ll *)(blk + sll_off);
                size_t data = off + h->tp_mac, snap = h->tp_snaplen;
                if (h->tp_mac >= sizeof *h && data <= BLOCK_SIZE && snap <= BLOCK_SIZE - data) {
                    if (snap > SNAP) snap = SNAP;
                    int out = sll->sll_pkttype == PACKET_OUTGOING;
                    if (out || sll->sll_pkttype == PACKET_HOST) parse(blk + data, snap, h->tp_len, out);
                }
            }
            if (!h->tp_next_offset) break;
            off += h->tp_next_offset;
        }
        __atomic_store_n(&bd->hdr.bh1.block_status, TP_STATUS_KERNEL, __ATOMIC_RELEASE);
        cur_block = (cur_block + 1) % BLOCK_NR;
    }
}

/* Give up every capability for good: permitted, effective, inheritable, bounding and ambient. */
static void drop_caps(void) {
    for (int c = 0; c <= 63; c++) prctl(PR_CAPBSET_DROP, c, 0, 0, 0); /* fails harmlessly without CAP_SETPCAP */
    prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0);
    struct __user_cap_header_struct hdr = {_LINUX_CAPABILITY_VERSION_3, 0};
    struct __user_cap_data_struct data[2];
    memset(data, 0, sizeof data);
    syscall(SYS_capset, &hdr, data);
    prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
}

static int setup(void) {
    int fd = socket(AF_PACKET, SOCK_DGRAM | SOCK_CLOEXEC, 0); /* protocol 0: nothing arrives until bind */
    if (fd < 0) return -1;
    unsigned lo = if_nametoindex("lo");
    struct sock_filter code[] = {
        /* 0 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, (uint32_t)(SKF_AD_OFF + SKF_AD_IFINDEX)),
        /* 1 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, lo, 7, 0), /* loopback: drop */
        /* 2 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, (uint32_t)(SKF_AD_OFF + SKF_AD_PKTTYPE)),
        /* 3 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, PACKET_HOST, 1, 0),
        /* 4 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, PACKET_OUTGOING, 0, 4), /* broadcast etc: drop */
        /* 5 */ BPF_STMT(BPF_LD | BPF_W | BPF_ABS, (uint32_t)(SKF_AD_OFF + SKF_AD_PROTOCOL)),
        /* 6 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, ETH_P_IP, 1, 0),
        /* 7 */ BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, ETH_P_IPV6, 0, 1),
        /* 8 */ BPF_STMT(BPF_RET | BPF_K, SNAP),
        /* 9 */ BPF_STMT(BPF_RET | BPF_K, 0),
    };
    struct sock_fprog prog = {(unsigned short)(sizeof code / sizeof code[0]), code};
    int one = 1, v3 = TPACKET_V3;
    if (setsockopt(fd, SOL_SOCKET, SO_ATTACH_FILTER, &prog, sizeof prog) ||
        setsockopt(fd, SOL_SOCKET, SO_LOCK_FILTER, &one, sizeof one) ||
        setsockopt(fd, SOL_PACKET, PACKET_VERSION, &v3, sizeof v3))
        return -1;
    struct tpacket_req3 req;
    memset(&req, 0, sizeof req);
    req.tp_block_size = BLOCK_SIZE;
    req.tp_block_nr = BLOCK_NR;
    req.tp_frame_size = FRAME_SIZE;
    req.tp_frame_nr = (BLOCK_SIZE / FRAME_SIZE) * BLOCK_NR;
    req.tp_retire_blk_tov = BLOCK_TIMEOUT_MS;
    if (setsockopt(fd, SOL_PACKET, PACKET_RX_RING, &req, sizeof req)) return -1;
    void *m = mmap(NULL, (size_t)BLOCK_SIZE * BLOCK_NR, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (m == MAP_FAILED) return -1;
    ring = m;
    struct sockaddr_ll ll;
    memset(&ll, 0, sizeof ll);
    ll.sll_family = AF_PACKET;
    ll.sll_protocol = htons(ETH_P_ALL);
    ll.sll_ifindex = 0; /* all interfaces */
    if (bind(fd, (struct sockaddr *)&ll, sizeof ll)) return -1;
    return fd;
}

int main(int argc, char **argv) {
    (void)argv;
    if (argc > 1) {
        fputs("qnet-cap: the packet-counting helper of qnet, started by qnetd. Not meant to be run by hand.\n", stderr);
        return 2;
    }
    prctl(PR_SET_PDEATHSIG, SIGKILL, 0, 0, 0);
    signal(SIGPIPE, SIG_IGN);
    int fd = setup();
    int err = fd < 0 ? errno : 0;
    drop_caps(); /* before any packet is read, and also when setup failed */
    if (err) {
        send_rec(QC_HELLO, (uint64_t)(err ? err : EIO), 0);
        return 1;
    }
    if (send_rec(QC_HELLO, 0, 0)) return 1;

    for (;;) {
        struct pollfd p[2] = {{0, POLLIN, 0}, {fd, POLLIN, 0}};
        if (poll(p, 2, -1) < 0) {
            if (errno == EINTR) continue;
            return 1;
        }
        if (p[1].revents & POLLIN) drain();
        if (p[1].revents & (POLLERR | POLLNVAL)) return 1;
        if (p[0].revents & (POLLIN | POLLHUP | POLLERR)) {
            char cmd[64];
            ssize_t k = read(0, cmd, sizeof cmd);
            if (k <= 0) {
                if (k < 0 && errno == EINTR) continue;
                return 0; /* qnetd closed the pipe: the window was hidden */
            }
            drain();
            if (flush(fd)) return 1;
        }
    }
}
