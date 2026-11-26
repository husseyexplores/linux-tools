#include "config.h"

#include "util.h"

#include <algorithm>
#include <cstdlib>
#include <cstdio>
#include <sys/stat.h>
#include <unistd.h>
#include <unordered_map>

std::string config_path() { return xdg("XDG_CONFIG_HOME", "/.config") + "/qocr/config"; }

static bool parse_bool(const std::string &v) { return v == "true" || v == "1" || v == "yes" || v == "on"; }

static void parse_color(const std::string &v, uint32_t &out) {
    std::string s = v[0] == '#' ? v.substr(1) : v;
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

// Colors of the current Omarchy theme (its colors.toml, lines like: accent = "#7aa2f7").
// Keys a theme leaves out are derived from the others; with no theme file the config colors stay.
static void apply_omarchy_theme(Config &c) {
    std::string text;
    if (!read_file(omarchy_current_dir() + "/theme/colors.toml", text)) return;
    std::unordered_map<std::string, uint32_t> t;
    size_t pos = 0;
    while (pos < text.size()) {
        size_t nl = text.find('\n', pos);
        if (nl == std::string::npos) nl = text.size();
        std::string line = trim(text.substr(pos, nl - pos));
        pos = nl + 1;
        size_t eq = line.find('=');
        if (line.empty() || line[0] == '#' || eq == std::string::npos) continue;
        std::string k = trim(line.substr(0, eq)), v = trim(line.substr(eq + 1));
        if (v.size() >= 2 && (v.front() == '"' || v.front() == '\'') && v.back() == v.front())
            v = v.substr(1, v.size() - 2);
        if (v.empty()) continue;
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
    c.muted = mix(fg, bg, 0.4);  // some themes' dark_foreground is too faint for hints
    c.accent = get("accent", get("blue", c.accent));
    c.sel = get("selection", mix(bg, c.accent, 0.3));
    c.border_focused = c.accent;
    c.error = get("red", c.error);
}

Config load_config() {
    Config c;
    std::string text;
    if (!read_file(config_path(), text)) return c;
    size_t pos = 0;
    while (pos < text.size()) {
        size_t nl = text.find('\n', pos);
        if (nl == std::string::npos) nl = text.size();
        std::string line = trim(text.substr(pos, nl - pos));
        pos = nl + 1;
        if (line.empty() || line[0] == '#') continue;
        size_t eq = line.find('=');
        if (eq == std::string::npos) continue;
        std::string k = trim(line.substr(0, eq)), v = trim(line.substr(eq + 1));
        // Trailing comment: "# " at the start, or whitespace before '#' (colors like #aabbcc stay intact).
        if (v.rfind("# ", 0) == 0 || v == "#") v.clear();
        size_t hash = v.find_first_of("#", 1);
        while (hash != std::string::npos && v[hash - 1] != ' ' && v[hash - 1] != '\t') hash = v.find('#', hash + 1);
        if (hash != std::string::npos) v = trim(v.substr(0, hash));
        if (v.size() >= 2 && v.front() == '"' && v.back() == '"') v = v.substr(1, v.size() - 2);
        if (v.empty()) continue;
        auto num = [&](double &out, double lo, double hi) {
            char *end;
            double d = strtod(v.c_str(), &end);
            if (end != v.c_str()) out = std::clamp(d, lo, hi);
        };
        auto inum = [&](int &out, int lo, int hi) {
            char *end;
            long d = strtol(v.c_str(), &end, 10);
            if (end != v.c_str()) out = (int)std::clamp<long>(d, lo, hi);
        };
        if (k.rfind("key_", 0) == 0) c.keys.emplace_back(k.substr(4), v);
        else if (k == "lang" || k == "language") c.lang = v;
        else if (k == "mode") c.mode = v;
        else if (k == "psm") inum(c.psm, 0, 13);
        else if (k == "code_psm") inum(c.code_psm, 0, 13);
        else if (k == "qr") c.qr = parse_bool(v);
        else if (k == "upscale") num(c.upscale, 0, 4);
        else if (k == "timeout_ms") inum(c.timeout_ms, 500, 600000);
        else if (k == "preview") c.preview = parse_bool(v);
        else if (k == "copy_immediately") c.copy_immediately = parse_bool(v);
        else if (k == "notify") c.notify = parse_bool(v);
        else if (k == "font") c.font = v;
        else if (k == "code_font") c.code_font = v;
        else if (k == "width") inum(c.width, 200, 10000);
        else if (k == "max_width") inum(c.max_width, 200, 10000);
        else if (k == "max_lines") inum(c.max_lines, 1, 500);
        else if (k == "radius") num(c.radius, 0, 200);
        else if (k == "window_radius") num(c.window_radius, 0, 200);
        else if (k == "window_padding") num(c.window_padding, 0, 200);
        else if (k == "box_padding_x") num(c.box_padding_x, 0, 200);
        else if (k == "box_padding_y") num(c.box_padding_y, 0, 200);
        else if (k == "border_width") num(c.border_width, 0, 20);
        else if (k == "window_border") num(c.window_border, 0, 20);
        else if (k == "dim") num(c.dim, 0, 1);
        else if (k == "pinned") c.pinned = parse_bool(v);
        else if (k == "hide_on_focus_loss") c.pinned = !parse_bool(v);  // older name
        else if (k == "omarchy_theme") c.omarchy_theme = parse_bool(v);
        else if (k == "close_button") c.close_button = parse_bool(v);
        else if (k == "pin_button") c.pin_button = parse_bool(v);
        else if (k == "context_menu") c.context_menu = parse_bool(v);
        else if (k == "resize_grip") c.resize_grip = parse_bool(v);
        else if (k == "color_bg") parse_color(v, c.bg);
        else if (k == "color_field") parse_color(v, c.field);
        else if (k == "color_border") parse_color(v, c.border);
        else if (k == "color_border_focused") parse_color(v, c.border_focused);
        else if (k == "color_text") parse_color(v, c.fg);
        else if (k == "color_muted") parse_color(v, c.muted);
        else if (k == "color_accent") parse_color(v, c.accent);
        else if (k == "color_selection") parse_color(v, c.sel);
        else if (k == "color_error") parse_color(v, c.error);
        else DBG("unknown config key: %s\n", k.c_str());
    }
    c.max_width = std::max(c.max_width, c.width);
    if (c.omarchy_theme) apply_omarchy_theme(c);
    return c;
}

// ---------------------------------------------------------------- remembered preview size

static std::string size_path() { return xdg("XDG_STATE_HOME", "/.local/state") + "/qocr/size"; }
static std::string pinned_path() { return xdg("XDG_STATE_HOME", "/.local/state") + "/qocr/pinned"; }

// Small state file, written atomically (temp file + rename).
static void write_state(const std::string &p, const std::string &text) {
    for (size_t i = 1; i < p.size(); i++)
        if (p[i] == '/') mkdir(p.substr(0, i).c_str(), 0700);
    std::string tmp = p + ".tmp";
    FILE *f = fopen(tmp.c_str(), "w");
    if (!f) return;
    bool ok = fputs(text.c_str(), f) >= 0;
    if (fclose(f) != 0) ok = false;
    if (!ok || rename(tmp.c_str(), p.c_str()) != 0) unlink(tmp.c_str());
}

bool load_size(double &w, double &h) {
    std::string t;
    if (!read_file(size_path(), t)) return false;
    return sscanf(t.c_str(), "%lf %lf", &w, &h) == 2 && w >= 100 && h >= 50 && w < 20000 && h < 20000;
}

void save_size(double w, double h) {
    char buf[64];
    snprintf(buf, sizeof buf, "%.0f %.0f\n", w, h);
    write_state(size_path(), buf);
}

void clear_size() { unlink(size_path().c_str()); }

bool load_pinned(bool def) {
    std::string t;
    if (!read_file(pinned_path(), t) || t.empty()) return def;
    return t[0] == '1';
}

void save_pinned(bool pinned) { write_state(pinned_path(), pinned ? "1\n" : "0\n"); }
