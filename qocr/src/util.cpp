#include "util.h"

#include <cerrno>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <fcntl.h>
#include <poll.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

double now_ms() {
    timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1e3 + ts.tv_nsec / 1e6;
}

bool debug() {
    static int d = -1;
    if (d < 0) d = getenv("QOCR_DEBUG") && *getenv("QOCR_DEBUG") ? 1 : 0;
    return d;
}

std::string home() {
    const char *h = getenv("HOME");
    return h && *h ? h : "/tmp";
}

std::string xdg(const char *var, const char *fallback) {
    const char *v = getenv(var);
    return (v && *v == '/') ? std::string(v) : home() + fallback;
}

bool read_file(const std::string &path, std::string &out) {
    FILE *f = fopen(path.c_str(), "rb");
    if (!f) return false;
    char buf[65536];
    size_t n;
    out.clear();
    while ((n = fread(buf, 1, sizeof buf, f)) > 0) out.append(buf, n);
    fclose(f);
    return true;
}

bool have_cmd(const char *name) {
    if (strchr(name, '/')) return access(name, X_OK) == 0;
    const char *path = getenv("PATH");
    std::string p = path ? path : "/usr/local/bin:/usr/bin:/bin";
    size_t pos = 0;
    while (pos <= p.size()) {
        size_t c = p.find(':', pos);
        if (c == std::string::npos) c = p.size();
        std::string dir = p.substr(pos, c - pos);
        pos = c + 1;
        if (dir.empty()) dir = ".";
        std::string f = dir + "/" + name;
        struct stat st;
        if (stat(f.c_str(), &st) == 0 && S_ISREG(st.st_mode) && access(f.c_str(), X_OK) == 0) return true;
    }
    return false;
}

static void exec_child(const std::vector<std::string> &argv) {
    std::vector<char *> a;
    for (auto &s : argv) a.push_back((char *)s.c_str());
    a.push_back(nullptr);
    execvp(a[0], a.data());
    _exit(127);
}

int run(const std::vector<std::string> &argv, const std::string &in, std::string *out, int timeout_ms,
        std::string *err, int cancel_fd) {
    int pin[2], pout[2] = {-1, -1}, perr[2] = {-1, -1};
    if (pipe2(pin, O_CLOEXEC) < 0) return -1;
    if (out && pipe2(pout, O_CLOEXEC) < 0) return -1;
    if (err && pipe2(perr, O_CLOEXEC) < 0) return -1;
    pid_t pid = fork();
    if (pid < 0) return -1;
    if (pid == 0) {
        // Children that fork into the background (xclip, wl-copy) must not hold our pipes open,
        // so anything we don't read goes to /dev/null.
        int null = open("/dev/null", O_RDWR);
        dup2(pin[0], 0);
        dup2(out ? pout[1] : null, 1);
        dup2(err ? perr[1] : null, 2);
        signal(SIGPIPE, SIG_DFL);
        exec_child(argv);
    }
    close(pin[0]);
    if (out) close(pout[1]);
    if (err) close(perr[1]);
    int wfd = pin[1];
    fcntl(wfd, F_SETFL, O_NONBLOCK);
    if (out) out->clear();
    if (err) err->clear();
    size_t written = 0;
    if (in.empty()) close(wfd), wfd = -1;
    double deadline = now_ms() + timeout_ms;
    int rfd = out ? pout[0] : -1, efd = err ? perr[0] : -1;
    char buf[65536];
    bool cancelled = false;
    while (wfd >= 0 || rfd >= 0 || efd >= 0) {
        pollfd fds[4];
        int n = 0, iw = -1, ir = -1, ie = -1, ic = -1;
        if (cancel_fd >= 0) ic = n, fds[n++] = {cancel_fd, POLLIN, 0};
        if (wfd >= 0) iw = n, fds[n++] = {wfd, POLLOUT, 0};
        if (rfd >= 0) ir = n, fds[n++] = {rfd, POLLIN, 0};
        if (efd >= 0) ie = n, fds[n++] = {efd, POLLIN, 0};
        int left = (int)(deadline - now_ms());
        if (left <= 0) break;
        if (poll(fds, n, left) < 0) {
            if (errno == EINTR) continue;
            break;
        }
        if (ic >= 0 && fds[ic].revents) {
            cancelled = true;
            break;
        }
        if (iw >= 0 && fds[iw].revents) {
            ssize_t k = write(wfd, in.data() + written, in.size() - written);
            if (k > 0) written += (size_t)k;
            if (k < 0 && errno != EAGAIN && errno != EINTR) written = in.size();
            if (written >= in.size()) close(wfd), wfd = -1;
        }
        if (ir >= 0 && fds[ir].revents) {
            ssize_t k = read(rfd, buf, sizeof buf);
            if (k > 0) out->append(buf, (size_t)k);
            else if (k == 0 || (errno != EAGAIN && errno != EINTR)) close(rfd), rfd = -1;
        }
        if (ie >= 0 && fds[ie].revents) {
            ssize_t k = read(efd, buf, sizeof buf);
            if (k > 0) err->append(buf, (size_t)k);
            else if (k == 0 || (errno != EAGAIN && errno != EINTR)) close(efd), efd = -1;
        }
    }
    bool timed_out = wfd >= 0 || rfd >= 0 || efd >= 0;
    if (wfd >= 0) close(wfd);
    if (rfd >= 0) close(rfd);
    if (efd >= 0) close(efd);
    int status = 0;
    if (timed_out || cancelled) {
        kill(pid, cancelled ? SIGTERM : SIGKILL);
        waitpid(pid, &status, 0);
        if (!cancelled) DBG("%s timed out\n", argv[0].c_str());
        return cancelled ? -2 : -1;
    }
    // Output is closed; the process should be exiting. Still bound the wait.
    while (true) {
        pid_t r = waitpid(pid, &status, WNOHANG);
        if (r == pid) break;
        if (r < 0 && errno != EINTR) return -1;
        if (now_ms() > deadline) {
            kill(pid, SIGKILL);
            waitpid(pid, &status, 0);
            return -1;
        }
        usleep(2000);
    }
    if (WIFEXITED(status)) return WEXITSTATUS(status) == 127 ? -1 : WEXITSTATUS(status);
    return -1;
}

void spawn(const std::vector<std::string> &argv, const std::string &in) {
    // Double fork so the child is reparented and never becomes a zombie of ours.
    int p[2];
    if (pipe2(p, O_CLOEXEC) < 0) return;
    pid_t pid = fork();
    if (pid == 0) {
        if (fork() == 0) {
            setsid();
            int null = open("/dev/null", O_RDWR);
            dup2(p[0], 0);
            dup2(null, 1);
            dup2(null, 2);
            signal(SIGPIPE, SIG_DFL);
            exec_child(argv);
        }
        _exit(0);
    }
    close(p[0]);
    if (pid > 0) waitpid(pid, nullptr, 0);
    if (!in.empty()) {
        signal(SIGPIPE, SIG_IGN);
        ssize_t k = write(p[1], in.data(), in.size());
        (void)k;
    }
    close(p[1]);
}

bool wayland() {
    const char *x = getenv("QOCR_X11");
    if (x && *x == '1') return false;
    const char *w = getenv("WAYLAND_DISPLAY");
    return w && *w;
}

bool clipboard_set(const std::string &text) {
    if (wayland() && have_cmd("wl-copy")) return run({"wl-copy", "--type", "text/plain;charset=utf-8"}, text, nullptr, 3000) == 0;
    if (have_cmd("xclip")) return run({"xclip", "-selection", "clipboard", "-in"}, text, nullptr, 3000) == 0;
    if (have_cmd("xsel")) return run({"xsel", "--clipboard", "--input"}, text, nullptr, 3000) == 0;
    if (have_cmd("wl-copy")) return run({"wl-copy"}, text, nullptr, 3000) == 0;
    DBG("no clipboard tool found (install xclip, xsel or wl-clipboard)\n");
    return false;
}

bool clipboard_get(std::string &text) {
    if (wayland() && have_cmd("wl-paste")) return run({"wl-paste", "--no-newline"}, "", &text, 2000) == 0;
    if (have_cmd("xclip")) return run({"xclip", "-selection", "clipboard", "-out"}, "", &text, 2000) == 0;
    if (have_cmd("xsel")) return run({"xsel", "--clipboard", "--output"}, "", &text, 2000) == 0;
    return false;
}

void notify(const std::string &title, const std::string &body) {
    if (!have_cmd("notify-send")) return;
    spawn({"notify-send", "--app-name=qocr", "--icon=edit-paste", "--expire-time=2500", title, body});
}

size_t u8_next(const std::string &s, size_t i) {
    if (i >= s.size()) return s.size();
    i++;
    while (i < s.size() && ((unsigned char)s[i] & 0xC0) == 0x80) i++;
    return i;
}

size_t u8_prev(const std::string &s, size_t i) {
    if (i == 0) return 0;
    i--;
    while (i > 0 && ((unsigned char)s[i] & 0xC0) == 0x80) i--;
    return i;
}

size_t u8_fix(const std::string &s, size_t i) {
    if (i >= s.size()) return s.size();
    while (i > 0 && ((unsigned char)s[i] & 0xC0) == 0x80) i--;
    return i;
}

size_t u8_len(const std::string &s) {
    size_t n = 0;
    for (unsigned char c : s) n += (c & 0xC0) != 0x80;
    return n;
}

std::string trim(const std::string &s) {
    size_t a = s.find_first_not_of(" \t\r\n"), b = s.find_last_not_of(" \t\r\n");
    return a == std::string::npos ? "" : s.substr(a, b - a + 1);
}
