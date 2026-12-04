#include "store.h"

#include <algorithm>
#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>
#include <unordered_map>

static std::string home() {
    const char *h = getenv("HOME");
    return h && *h ? h : "/tmp";
}

static std::string xdg(const char *var, const char *fallback) {
    const char *v = getenv(var);
    return (v && *v == '/') ? std::string(v) : home() + fallback;
}

static void mkdirs(const std::string &path) {
    for (size_t i = 1; i <= path.size(); i++)
        if (i == path.size() || path[i] == '/') mkdir(path.substr(0, i).c_str(), 0700);
}

std::string config_path() { return xdg("XDG_CONFIG_HOME", "/.config") + "/qnet/config"; }
static std::string state_dir() { return xdg("XDG_STATE_HOME", "/.local/state") + "/qnet"; }

bool read_file(const std::string &path, std::string &out, size_t limit) {
    int fd = open(path.c_str(), O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    out.clear();
    char buf[16384];
    while (out.size() < limit) {
        ssize_t n = read(fd, buf, std::min(sizeof buf, limit - out.size()));
        if (n < 0) {
            if (errno == EINTR) continue;
            close(fd);
            return false;
        }
        if (n == 0) break;
        out.append(buf, (size_t)n);
    }
    close(fd);
    return true;
}

static std::string trim_cfg(const std::string &s) {
    size_t a = s.find_first_not_of(" \t\r"), b = s.find_last_not_of(" \t\r");
    return a == std::string::npos ? "" : s.substr(a, b - a + 1);
}

static bool parse_bool(const std::string &v) { return v == "true" || v == "1" || v == "yes" || v == "on"; }

static void parse_color(const std::string &v, uint32_t &out) {
    std::string s = !v.empty() && v[0] == '#' ? v.substr(1) : v;
    if (s.size() != 6) return;
    char *end;
    unsigned long c = strtoul(s.c_str(), &end, 16);
    if (*end == 0) out = (uint32_t)c;
}

// Blend two colors: t = 0 gives a, t = 1 gives b.
static uint32_t mix(uint32_t a, uint32_t b, double t) {
    uint32_t out = 0;
    for (int sh = 0; sh <= 16; sh += 8) {
        double ca = (a >> sh) & 0xff, cb = (b >> sh) & 0xff;
        out |= (uint32_t)(ca + (cb - ca) * t + 0.5) << sh;
    }
    return out;
}

std::string omarchy_current_dir() {
    std::string state = xdg("XDG_STATE_HOME", "/.local/state") + "/omarchy/current";
    std::string old = home() + "/.config/omarchy/current";  // older Omarchy
    struct stat st;
    if (stat(state.c_str(), &st) != 0 && stat(old.c_str(), &st) == 0) return old;
    return state;
}

// The current Omarchy theme's colors.toml, lines like: accent = "#7aa2f7". Keys a theme leaves out
// are derived from the others; with no theme file the config colors stay.
static void apply_omarchy_theme(Config &c) {
    std::string text;
    if (!read_file(omarchy_current_dir() + "/theme/colors.toml", text, 1 << 20)) return;
    std::unordered_map<std::string, uint32_t> t;
    size_t pos = 0;
    while (pos < text.size()) {
        size_t nl = text.find('\n', pos);
        if (nl == std::string::npos) nl = text.size();
        std::string line = trim_cfg(text.substr(pos, nl - pos));
        pos = nl + 1;
        size_t eq = line.find('=');
        if (line.empty() || line[0] == '#' || eq == std::string::npos) continue;
        std::string k = trim_cfg(line.substr(0, eq)), v = trim_cfg(line.substr(eq + 1));
        if (v.size() >= 2 && (v.front() == '"' || v.front() == '\'') && v.back() == v.front())
            v = v.substr(1, v.size() - 2);
        uint32_t col = 0x1000000;  // sentinel: parse_color leaves it alone on bad input
        parse_color(v, col);
        if (col != 0x1000000) t[k] = col;
    }
    auto get = [&](const char *k, uint32_t fallback) {
        auto it = t.find(k);
        return it == t.end() ? fallback : it->second;
    };
    if (!t.count("background") || !t.count("foreground")) return;
    uint32_t bg = t["background"], fg = t["foreground"];
    c.bg = bg;
    c.fg = fg;
    c.field = get("lighter_background", mix(bg, fg, 0.06));
    c.border = get("muted", mix(bg, fg, 0.25));
    c.dim = mix(fg, bg, 0.4);  // themes' dark_foreground is sometimes too faint
    c.accent = get("accent", get("blue", c.accent));
    c.download = get("blue", c.accent);
    c.upload = get("magenta", get("color5", c.upload));
    c.sel = get("selection", mix(bg, c.accent, 0.3));
    c.border_focused = c.accent;
    c.good = get("green", get("color2", c.good));
    c.warn = get("yellow", get("color3", c.warn));
    c.error = get("red", get("color1", c.error));
}

Config load_config() {
    Config c;
    std::string text;
    if (!read_file(config_path(), text, 1 << 20)) return c;
    size_t pos = 0;
    while (pos < text.size()) {
        size_t nl = text.find('\n', pos);
        if (nl == std::string::npos) nl = text.size();
        std::string line = trim_cfg(text.substr(pos, nl - pos));
        pos = nl + 1;
        if (line.empty() || line[0] == '#') continue;
        size_t eq = line.find('=');
        if (eq == std::string::npos) continue;
        std::string k = trim_cfg(line.substr(0, eq)), v = trim_cfg(line.substr(eq + 1));
        // Trailing comment: "# " at the start, or whitespace before '#' (colors like #aabbcc stay intact).
        if (v.rfind("# ", 0) == 0 || v == "#") v.clear();
        size_t hash = v.find('#', 1);
        while (hash != std::string::npos && v[hash - 1] != ' ' && v[hash - 1] != '\t') hash = v.find('#', hash + 1);
        if (hash != std::string::npos) v = trim_cfg(v.substr(0, hash));
        if (v.size() >= 2 && v.front() == '"' && v.back() == '"') v = v.substr(1, v.size() - 2);
        if (k.rfind("key_", 0) == 0) {  // an empty value unbinds
            c.keys.emplace_back(k.substr(4), v.empty() ? "none" : v);
            continue;
        }
        if (v.empty()) continue;
        auto num = [&](double &out, double lo, double hi) {
            char *end;
            double d = strtod(v.c_str(), &end);
            if (end != v.c_str() && d == d) out = std::clamp(d, lo, hi);
        };
        auto inum = [&](int &out, long lo, long hi) {
            char *end;
            long d = strtol(v.c_str(), &end, 10);
            if (end != v.c_str()) out = (int)std::clamp(d, lo, hi);
        };
        if (k == "font") c.font = v;
        else if (k == "width") inum(c.width, 360, 4000);
        else if (k == "rows") inum(c.rows, 1, 40);
        else if (k == "interval") inum(c.interval, 250, 10000);
        else if (k == "history") inum(c.history, 10, 600);
        else if (k == "units") c.bits = v == "bits" || v == "bit";
        else if (k == "ping_host") c.ping_host = v.substr(0, 253);
        else if (k == "dns_name") c.dns_name = v.substr(0, 253);
        else if (k == "dns_server") c.dns_server = v == "auto" ? "" : v.substr(0, 64);
        else if (k == "radius") num(c.radius, 0, 200);
        else if (k == "window_radius") num(c.window_radius, 0, 200);
        else if (k == "window_padding") num(c.window_padding, 0, 200);
        else if (k == "row_gap") num(c.row_gap, 0, 200);
        else if (k == "box_padding_x") num(c.box_padding_x, 0, 200);
        else if (k == "box_padding_y") num(c.box_padding_y, 0, 200);
        else if (k == "border_width") num(c.border_width, 0, 20);
        else if (k == "window_border") num(c.window_border, 0, 20);
        else if (k == "pinned") c.pinned = parse_bool(v);
        else if (k == "close_button") c.close_button = parse_bool(v);
        else if (k == "pin_button") c.pin_button = parse_bool(v);
        else if (k == "context_menu") c.context_menu = parse_bool(v);
        else if (k == "confirm_kill") c.confirm_kill = parse_bool(v);
        else if (k == "speed_test") c.speed_test = parse_bool(v);
        else if (k == "speed_test_seconds") inum(c.speed_test_seconds, 3, 60);
        else if (k == "speed_test_streams") inum(c.speed_test_streams, 1, 16);
        else if (k == "speed_test_server") c.speed_test_server = v.substr(0, 200);
        else if (k == "speed_test_down_url" && v.rfind("http", 0) == 0) c.speed_test_down_url = v.substr(0, 2000);
        else if (k == "speed_test_up_url" && v.rfind("http", 0) == 0) c.speed_test_up_url = v.substr(0, 2000);
        else if (k == "speed_test_ping_url" && v.rfind("http", 0) == 0) c.speed_test_ping_url = v.substr(0, 2000);
        else if (k == "omarchy_theme") c.omarchy_theme = parse_bool(v);
        else if (k == "color_bg") parse_color(v, c.bg);
        else if (k == "color_field") parse_color(v, c.field);
        else if (k == "color_border") parse_color(v, c.border);
        else if (k == "color_border_focused") parse_color(v, c.border_focused);
        else if (k == "color_text") parse_color(v, c.fg);
        else if (k == "color_muted") parse_color(v, c.dim);
        else if (k == "color_accent") parse_color(v, c.accent);
        else if (k == "color_download") parse_color(v, c.download);
        else if (k == "color_upload") parse_color(v, c.upload);
        else if (k == "color_selection") parse_color(v, c.sel);
        else if (k == "color_good") parse_color(v, c.good);
        else if (k == "color_warn") parse_color(v, c.warn);
        else if (k == "color_error") parse_color(v, c.error);
    }
    if (c.omarchy_theme) apply_omarchy_theme(c);
    return c;
}

// "qnet 1", then "key value" lines. Unknown lines are ignored.
State load_state() {
    State st;
    std::string t;
    if (!read_file(state_dir() + "/state", t, 4096)) return st;
    size_t pos = 0;
    while (pos < t.size()) {
        size_t nl = t.find('\n', pos);
        if (nl == std::string::npos) nl = t.size();
        std::string line = t.substr(pos, nl - pos);
        pos = nl + 1;
        if (line.rfind("pinned ", 0) == 0 && line.size() > 7) st.pinned = line[7] == '1' ? 1 : 0;
        else if (line.rfind("speed_server ", 0) == 0) st.speed_server = line.substr(13, 200);
    }
    return st;
}

// Atomic: temp file + rename, so a crash leaves the old or the new file.
void save_state(const State &st) {
    std::string dir = state_dir();
    mkdirs(dir);
    std::string path = dir + "/state", tmp = path + ".tmp";
    int fd = open(tmp.c_str(), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
    if (fd < 0) return;
    std::string out = "qnet 1\npinned " + std::string(st.pinned == 1 ? "1" : "0") + "\n";
    std::string name;  // one line: no newlines in it
    for (char c : st.speed_server.substr(0, 200))
        if (c != '\n' && c != '\r') name += c;
    if (!name.empty()) out += "speed_server " + name + "\n";
    bool ok = write(fd, out.data(), out.size()) == (ssize_t)out.size();
    ok = close(fd) == 0 && ok;
    if (!ok || rename(tmp.c_str(), path.c_str()) != 0) unlink(tmp.c_str());
}
