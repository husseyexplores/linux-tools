// Small helpers shared by all parts of qocr: time, UTF-8, paths, child processes, clipboard.
#pragma once
#include <cstdio>
#include <string>
#include <vector>

double now_ms();
bool debug();  // QOCR_DEBUG is set
#define DBG(...) \
    do { \
        if (debug()) fprintf(stderr, "qocr: " __VA_ARGS__); \
    } while (0)

std::string home();
std::string xdg(const char *var, const char *fallback);  // $var if absolute, else $HOME + fallback
bool read_file(const std::string &path, std::string &out);
bool have_cmd(const char *name);  // found in PATH (and executable)

// Run argv[0] (looked up in PATH), feed it `in` on stdin, collect stdout. Kills it after timeout_ms.
// Returns the exit status, -1 if it could not start / timed out, -2 if cancel_fd became readable.
int run(const std::vector<std::string> &argv, const std::string &in, std::string *out, int timeout_ms = 15000,
        std::string *err = nullptr, int cancel_fd = -1);
// Start a process and don't wait for it (stdin gets `in`, stdout/stderr go to /dev/null).
void spawn(const std::vector<std::string> &argv, const std::string &in = "");

bool wayland();  // a Wayland session (WAYLAND_DISPLAY set), unless QOCR_X11=1

// System clipboard (survives qocr exiting): wl-copy on Wayland, xclip or xsel on X11.
bool clipboard_set(const std::string &text);
bool clipboard_get(std::string &text);
void notify(const std::string &title, const std::string &body);

// UTF-8 cursor helpers (byte offsets that always land on character boundaries)
size_t u8_next(const std::string &s, size_t i);
size_t u8_prev(const std::string &s, size_t i);
size_t u8_fix(const std::string &s, size_t i);
size_t u8_len(const std::string &s);
std::string trim(const std::string &s);
