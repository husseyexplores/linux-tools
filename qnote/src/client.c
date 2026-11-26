/* qnote: the command you bind to a hotkey.
 * Sends a command to the running qnoted, or starts it if it is not running.
 * Depends on libc only, so it starts in well under a millisecond. */
#include "common.h"

#include <fcntl.h>
#include <stdlib.h>

static void usage(void) {
    puts("usage: qnote [toggle|show|hide|new|quit|reload]\n"
         "  toggle  show the notes, or hide them if they are focused (default)\n"
         "  show    show and focus the notes\n"
         "  hide    hide them\n"
         "  new     show with a new empty note\n"
         "  quit    stop the background process (notes are saved)\n"
         "  reload  re-read ~/.config/qnote/config\n"
         "Notes are kept in ~/.local/share/qnote/notes");
}

static void spawn_daemon(const char *self, const char *cmd) {
    char dir[4096];
    ssize_t n = readlink("/proc/self/exe", dir, sizeof dir - 16);
    if (n <= 0) {
        n = (ssize_t)strlen(self);
        if ((size_t)n >= sizeof dir - 16) n = 0;
        memcpy(dir, self, (size_t)n);
    }
    dir[n] = 0;
    char *slash = strrchr(dir, '/');

    pid_t pid = fork();
    if (pid != 0) return; /* parent (or fork failure): done */
    setsid();
    int fd = open("/dev/null", O_RDWR);
    if (fd >= 0) {
        dup2(fd, 0);
        dup2(fd, 1);
        dup2(fd, 2);
        if (fd > 2) close(fd);
    }
    char *argv[] = {(char *)"qnoted", (char *)(strcmp(cmd, "new") ? "--show" : "--new"), NULL};
    if (slash) {
        strcpy(slash + 1, "qnoted"); /* fits: at most 16 bytes were reserved above */
        execv(dir, argv);
    }
    execvp("qnoted", argv);
    _exit(127);
}

int main(int argc, char **argv) {
    const char *cmd = argc > 1 ? argv[1] : "toggle";
    if (!strcmp(cmd, "-h") || !strcmp(cmd, "--help")) {
        usage();
        return 0;
    }
    if (strcmp(cmd, "toggle") && strcmp(cmd, "show") && strcmp(cmd, "hide") && strcmp(cmd, "new") &&
        strcmp(cmd, "quit") && strcmp(cmd, "reload")) {
        usage();
        return 2;
    }

    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
    struct sockaddr_un a;
    socklen_t len = qn_sock_addr(&a);
    if (fd >= 0 && sendto(fd, cmd, strlen(cmd), 0, (struct sockaddr *)&a, len) >= 0) return 0;

    /* Not running. Only commands that should show the window start it. */
    if (!strcmp(cmd, "toggle") || !strcmp(cmd, "show") || !strcmp(cmd, "new")) spawn_daemon(argv[0], cmd);
    return 0;
}
