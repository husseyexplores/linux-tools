/* Shared between the qnet client, the qnetd daemon and the qnet-cap helper. */
#pragma once
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

/* Abstract unix socket (no file on disk, nothing stale after a crash), one per user. */
static inline socklen_t qn_sock_addr(struct sockaddr_un *a) {
    memset(a, 0, sizeof *a);
    a->sun_family = AF_UNIX;
    int n = snprintf(a->sun_path + 1, sizeof a->sun_path - 1, "qnet-%u", (unsigned)getuid());
    if (n < 0) n = 0;
    if ((size_t)n > sizeof a->sun_path - 2) n = (int)(sizeof a->sun_path - 2);
    return (socklen_t)(offsetof(struct sockaddr_un, sun_path) + 1 + (size_t)n);
}

/* qnet-cap -> qnetd, over a pipe: a stream of fixed-size records.
 * Each byte qnetd writes to the helper's stdin asks for one batch: the flows seen since the last
 * batch, then a QC_STATS record, then QC_END. Closing stdin stops the helper. */
enum {
    QC_END = 0,   /* end of a batch. rx/tx: bytes of flows that did not fit in the flow table */
    QC_STATS = 1, /* rx: packets the kernel dropped (ring full), tx: packets seen */
    QC_HELLO = 2, /* first record. rx: 0 = capturing, else the errno of the failed setup */
    QC_FLOW4 = 4, /* a flow; addresses are IPv4-mapped IPv6 (::ffff:a.b.c.d) */
    QC_FLOW6 = 6,
};

struct qc_rec {
    uint8_t kind;   /* QC_* */
    uint8_t proto;  /* IPPROTO_TCP, IPPROTO_UDP, other: ports are 0 */
    uint16_t lport; /* host byte order */
    uint16_t rport;
    uint16_t pad;
    uint8_t laddr[16]; /* local and remote address, network byte order */
    uint8_t raddr[16];
    uint64_t rx; /* bytes received (IP length, headers included) */
    uint64_t tx; /* bytes sent */
};

#define QC_REC_SIZE 56
typedef char qc_rec_size_check[sizeof(struct qc_rec) == QC_REC_SIZE ? 1 : -1];
