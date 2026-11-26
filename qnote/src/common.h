/* Shared between the qnote client and the qnoted daemon. */
#pragma once
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

/* Abstract unix socket (no file on disk, nothing stale after a crash), one per user. */
static inline socklen_t qn_sock_addr(struct sockaddr_un *a) {
    memset(a, 0, sizeof *a);
    a->sun_family = AF_UNIX;
    int n = snprintf(a->sun_path + 1, sizeof a->sun_path - 1, "qnote-%u", (unsigned)getuid());
    if (n < 0) n = 0;
    if ((size_t)n > sizeof a->sun_path - 2) n = (int)(sizeof a->sun_path - 2);
    return (socklen_t)(offsetof(struct sockaddr_un, sun_path) + 1 + (size_t)n);
}
