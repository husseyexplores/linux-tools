#include "store.h"

#include "text.h"

#include <algorithm>
#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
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

std::string config_path() { return xdg("XDG_CONFIG_HOME", "/.config") + "/qnote/config"; }

static const std::string &data_dir() {
    static std::string d;
    if (d.empty()) {
        d = xdg("XDG_DATA_HOME", "/.local/share") + "/qnote";
        mkdirs(d);
    }
    return d;
}

const std::string &notes_path() {
    static const std::string p = data_dir() + "/notes";
    return p;
}
const std::string &deleted_path() {
    static const std::string p = data_dir() + "/deleted";
    return p;
}

static bool read_file(const std::string &path, std::string &out, size_t limit) {
    int fd = open(path.c_str(), O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    out.clear();
    char buf[65536];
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

// Use the colors of the current Omarchy theme (its colors.toml, lines like: accent = "#7aa2f7").
// Keys a theme leaves out are derived from the others; with no theme file the config colors stay.
std::string omarchy_current_dir() {
    std::string state = xdg("XDG_STATE_HOME", "/.local/state") + "/omarchy/current";
    std::string old = home() + "/.config/omarchy/current";  // older Omarchy
    struct stat st;
    if (stat(state.c_str(), &st) != 0 && stat(old.c_str(), &st) == 0) return old;
    return state;
}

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
    // Themes' dark_foreground is sometimes too faint, so blend text into the background.
    c.dim = mix(fg, bg, 0.4);
    c.accent = get("accent", get("blue", c.accent));
    c.sel = get("selection", mix(bg, c.accent, 0.3));
    c.border_focused = c.accent;
    c.error = get("red", c.error);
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
        if (k.rfind("key_", 0) == 0) c.keys.emplace_back(k.substr(4), v);
        else if (k == "font") c.font = v;
        else if (k == "width") inum(c.width, 200, 4000);
        else if (k == "min_lines") inum(c.min_lines, 1, 100);
        else if (k == "max_lines") inum(c.max_lines, 1, 200);
        else if (k == "tabs") c.tabs = parse_bool(v);
        else if (k == "tab_width") num(c.tab_width, 40, 1000);
        else if (k == "radius") num(c.radius, 0, 200);
        else if (k == "window_radius") num(c.window_radius, 0, 200);
        else if (k == "window_padding") num(c.window_padding, 0, 200);
        else if (k == "row_gap") num(c.row_gap, 0, 200);
        else if (k == "box_padding_x") num(c.box_padding_x, 0, 200);
        else if (k == "box_padding_y") num(c.box_padding_y, 0, 200);
        else if (k == "border_width") num(c.border_width, 0, 20);
        else if (k == "window_border") num(c.window_border, 0, 20);
        else if (k == "pinned") c.pinned = parse_bool(v);
        else if (k == "hide_on_focus_loss") c.pinned = !parse_bool(v);  // older name
        else if (k == "close_button") c.close_button = parse_bool(v);
        else if (k == "pin_button") c.pin_button = parse_bool(v);
        else if (k == "context_menu") c.context_menu = parse_bool(v);
        else if (k == "copy_line_hides") c.copy_line_hides = parse_bool(v);
        else if (k == "keep_deleted") c.keep_deleted = parse_bool(v);
        else if (k == "omarchy_theme") c.omarchy_theme = parse_bool(v);
        else if (k == "color_bg") parse_color(v, c.bg);
        else if (k == "color_field") parse_color(v, c.field);
        else if (k == "color_border") parse_color(v, c.border);
        else if (k == "color_border_focused") parse_color(v, c.border_focused);
        else if (k == "color_text") parse_color(v, c.fg);
        else if (k == "color_muted") parse_color(v, c.dim);
        else if (k == "color_accent") parse_color(v, c.accent);
        else if (k == "color_selection") parse_color(v, c.sel);
        else if (k == "color_error") parse_color(v, c.error);
    }
    c.max_lines = std::max(c.max_lines, c.min_lines);
    if (c.omarchy_theme) apply_omarchy_theme(c);
    return c;
}

// Notes file, plain text so it can be read or grepped:
//   qnote 1
//   current <index>
//   pinned <0|1>
//   \f<cursor>          one header line per note: a form feed, then the cursor's byte offset
//   <note text>         any number of lines
//   (newline)
// Note text never contains a form feed (sanitize() drops control characters), so "\n\f" only ever
// starts the next note's header.
bool load_notes(SavedNotes &s) {
    std::string text;
    if (!read_file(notes_path(), text, MAX_NOTES * (MAX_NOTE_BYTES + 32) + 64)) return false;
    s = SavedNotes{};
    if (text.rfind("qnote ", 0) != 0) return false;
    size_t p = text.find('\f');
    {
        size_t cur = text.find("\ncurrent ");
        if (cur != std::string::npos && (p == std::string::npos || cur < p))
            s.current = strtoul(text.c_str() + cur + 9, nullptr, 10);
        size_t pin = text.find("\npinned ");
        if (pin != std::string::npos && (p == std::string::npos || pin < p))
            s.pinned = text[pin + 8] == '1' ? 1 : 0;
    }
    while (p != std::string::npos && p < text.size() && s.notes.size() < MAX_NOTES) {
        size_t hdr_end = text.find('\n', p);
        if (hdr_end == std::string::npos) break;
        SavedNote n;
        n.cursor = strtoul(text.c_str() + p + 1, nullptr, 10);
        size_t start = hdr_end + 1, end = text.find("\n\f", start), next;
        if (end == std::string::npos) {
            end = text.size();
            if (end > start && text[end - 1] == '\n') end--;
            next = std::string::npos;
        } else next = end + 1;
        if (end < start) end = start;
        n.text = sanitize(text.substr(start, end - start), MAX_NOTE_BYTES);
        n.cursor = u8_fix(n.text, std::min(n.cursor, n.text.size()));
        s.notes.push_back(std::move(n));
        p = next;
    }
    if (s.current >= s.notes.size()) s.current = s.notes.empty() ? 0 : s.notes.size() - 1;
    return true;
}

static bool write_all(int fd, const char *data, size_t len) {
    size_t off = 0;
    while (off < len) {
        ssize_t w = write(fd, data + off, len - off);
        if (w < 0) {
            if (errno == EINTR) continue;
            return false;
        }
        off += (size_t)w;
    }
    return true;
}

bool save_notes(const NoteRef *notes, size_t n, size_t current, bool pinned, std::string &buf, bool sync) {
    buf.clear();
    char num[64];
    snprintf(num, sizeof num, "qnote 1\ncurrent %zu\npinned %d\n", current, pinned ? 1 : 0);
    buf += num;
    for (size_t i = 0; i < n; i++) {
        snprintf(num, sizeof num, "\f%zu\n", notes[i].cursor);
        buf += num;
        buf += *notes[i].text;
        buf += '\n';
    }
    const std::string &path = notes_path();
    static const std::string tmp = path + ".tmp";
    int fd = open(tmp.c_str(), O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0600);
    if (fd < 0) return false;
    bool ok = write_all(fd, buf.data(), buf.size());
    if (ok && sync) ok = fdatasync(fd) == 0;
    if (close(fd) != 0) ok = false;
    if (!ok || rename(tmp.c_str(), path.c_str()) != 0) {
        unlink(tmp.c_str());
        return false;
    }
    if (sync) {  // make the rename itself durable
        int dfd = open(data_dir().c_str(), O_RDONLY | O_DIRECTORY | O_CLOEXEC);
        if (dfd >= 0) {
            fsync(dfd);
            close(dfd);
        }
    }
    return true;
}

bool have_deleted() {
    struct stat st;
    return stat(deleted_path().c_str(), &st) == 0 && st.st_size > 0;
}

void clear_deleted() { unlink(deleted_path().c_str()); }

void append_deleted(const std::string &text) {
    if (trim(text).empty()) return;
    int fd = open(deleted_path().c_str(), O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0600);
    if (fd < 0) return;
    char hdr[64];
    time_t now = time(nullptr);
    struct tm tmv;
    localtime_r(&now, &tmv);
    size_t k = strftime(hdr, sizeof hdr, "\fdeleted %Y-%m-%d %H:%M:%S\n", &tmv);
    std::string out(hdr, k);
    out += text;
    out += '\n';
    write_all(fd, out.data(), out.size());
    fdatasync(fd);
    close(fd);
}
