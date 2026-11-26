#include "popup.h"

#include "util.h"

#include <X11/Xatom.h>
#include <X11/Xutil.h>
#include <X11/cursorfont.h>
#include <X11/extensions/shape.h>
#include <X11/keysym.h>
#include <cairo-xlib.h>
#include <pango/pangocairo.h>

#include <algorithm>
#include <climits>
#include <clocale>
#include <cmath>
#include <cstring>
#include <poll.h>
#include <unistd.h>

// ---------------------------------------------------------------- shortcuts

namespace {

enum Action {
    ACT_CLOSE, ACT_COPY_CLOSE, ACT_NEWLINE, ACT_COPY, ACT_CUT, ACT_PASTE, ACT_UNDO, ACT_REDO, ACT_SELECT_ALL,
    ACT_NEXT_MODE, ACT_PREV_MODE, ACT_RETAKE, ACT_CENTER, ACT_RESET_SIZE, ACT_PIN, ACT_COUNT
};

const struct {
    const char *name, *defaults;
} ACTIONS[ACT_COUNT] = {
    {"close", "Escape"},
    {"copy_close", "Return, KP_Enter"},
    {"newline", "shift+Return, shift+KP_Enter"},
    {"copy", "ctrl+c, ctrl+Insert"},
    {"cut", "ctrl+x, shift+Delete"},
    {"paste", "ctrl+v, shift+Insert"},
    {"undo", "ctrl+z"},
    {"redo", "ctrl+shift+z, ctrl+y"},
    {"select_all", "ctrl+a"},
    {"next_mode", "ctrl+t, alt+Right"},
    {"prev_mode", "ctrl+shift+t, alt+Left"},
    {"retake", "ctrl+r"},
    {"center", "ctrl+shift+0"},
    {"reset_size", ""},
    {"pin", "ctrl+p"},
};

// Context menu entries; mode >= 0 switches to that mode (action unused).
struct MenuItem {
    std::string label;
    int action;
    int mode;
    bool sep_after, disabled, checked;
};

struct Binding {
    unsigned mods;
    KeySym ks;
    int action;
};
const unsigned MOD_MASK = ControlMask | ShiftMask | Mod1Mask | Mod4Mask;

// Same key regardless of case, keypad vs. main block, or Shift+Tab's special keysym.
KeySym norm_keysym(KeySym k) {
    switch (k) {
    case XK_ISO_Left_Tab: return XK_Tab;
    case XK_KP_Up: return XK_Up;
    case XK_KP_Down: return XK_Down;
    case XK_KP_Left: return XK_Left;
    case XK_KP_Right: return XK_Right;
    case XK_KP_Home: return XK_Home;
    case XK_KP_End: return XK_End;
    case XK_KP_Delete: return XK_Delete;
    case XK_KP_Insert: return XK_Insert;
    case XK_KP_Page_Up: return XK_Page_Up;
    case XK_KP_Page_Down: return XK_Page_Down;
    }
    KeySym lo, up;
    XConvertCase(k, &lo, &up);
    return lo;
}

KeySym parse_keysym(std::string name) {
    KeySym k = XStringToKeysym(name.c_str());
    if (k == NoSymbol && !name.empty()) {  // accept "escape", "return", "f5", ...
        std::string c = name;
        for (auto &ch : c) ch = (char)tolower((unsigned char)ch);
        c[0] = (char)toupper((unsigned char)c[0]);
        k = XStringToKeysym(c.c_str());
        if (k == NoSymbol) {
            for (auto &ch : c) ch = (char)toupper((unsigned char)ch);
            k = XStringToKeysym(c.c_str());
        }
    }
    return k;
}

bool parse_shortcuts(const std::string &spec, int action, std::vector<Binding> &out) {
    bool ok = true;
    size_t pos = 0;
    while (pos <= spec.size()) {
        size_t comma = spec.find(',', pos);
        if (comma == std::string::npos) comma = spec.size();
        std::string combo = trim(spec.substr(pos, comma - pos));
        pos = comma + 1;
        if (combo.empty()) continue;
        unsigned mods = 0;
        KeySym ks = NoSymbol;
        size_t p = 0;
        while (p <= combo.size()) {
            size_t plus = combo.find('+', p);
            if (plus == p && plus + 1 == combo.size()) plus = std::string::npos;  // "ctrl++" -> key '+'
            if (plus == std::string::npos) plus = combo.size();
            std::string tok = trim(combo.substr(p, plus - p));
            p = plus + 1;
            std::string low = tok;
            for (auto &ch : low) ch = (char)tolower((unsigned char)ch);
            if (low == "ctrl" || low == "control") mods |= ControlMask;
            else if (low == "shift") mods |= ShiftMask;
            else if (low == "alt" || low == "mod1") mods |= Mod1Mask;
            else if (low == "super" || low == "mod4" || low == "win" || low == "meta") mods |= Mod4Mask;
            else ks = parse_keysym(tok);
        }
        if (ks == NoSymbol) ok = false;
        else out.push_back({mods, norm_keysym(ks), action});
    }
    return ok;
}

std::vector<Binding> build_bindings(const Config &cfg) {
    std::vector<Binding> b;
    for (int a = 0; a < ACT_COUNT; a++) {
        std::string spec = ACTIONS[a].defaults;
        for (auto &kv : cfg.keys)  // last setting for this action wins
            if (kv.first == ACTIONS[a].name) spec = kv.second;
        if (spec == "none") continue;
        if (!parse_shortcuts(spec, a, b)) DBG("bad shortcut in key_%s = %s\n", ACTIONS[a].name, spec.c_str());
    }
    for (auto &kv : cfg.keys) {
        bool known = false;
        for (auto &d : ACTIONS) known |= kv.first == d.name;
        if (!known) DBG("unknown action key_%s\n", kv.first.c_str());
    }
    return b;
}

// 0 = space, 1 = word, 2 = punctuation
int char_class(const std::string &s, size_t i) {
    unsigned char c = (unsigned char)s[i];
    if (c == ' ' || c == '\n' || c == '\t') return 0;
    if (c >= 0x80 || isalnum(c) || c == '_') return 1;
    return 2;
}

size_t word_left(const std::string &s, size_t i) {
    while (i > 0 && char_class(s, u8_prev(s, i)) == 0) i = u8_prev(s, i);
    if (i == 0) return 0;
    int c = char_class(s, u8_prev(s, i));
    while (i > 0 && char_class(s, u8_prev(s, i)) == c) i = u8_prev(s, i);
    return i;
}

size_t word_right(const std::string &s, size_t i) {
    while (i < s.size() && char_class(s, i) == 0) i = u8_next(s, i);
    if (i >= s.size()) return s.size();
    int c = char_class(s, i);
    while (i < s.size() && char_class(s, i) == c) i = u8_next(s, i);
    return i;
}

// Typed or pasted text: tabs become spaces, other control characters (except newline) go.
std::string sanitize(const std::string &in) {
    std::string out;
    out.reserve(in.size());
    for (size_t i = 0; i < in.size(); i++) {
        unsigned char c = (unsigned char)in[i];
        if (c == '\r') {
            if (i + 1 < in.size() && in[i + 1] == '\n') continue;
            out += '\n';
        } else if (c == '\t') out += "    ";
        else if ((c < 0x20 && c != '\n') || c == 0x7f) continue;
        else out += (char)c;
    }
    return out;
}

struct Snap {
    std::string text;
    size_t cur, anchor;
};

// ---------------------------------------------------------------- the window

struct Popup {
    const Config &cfg;
    Session &s;
    int cancel_fd;
    std::vector<Binding> bindings;

    Display *dpy = nullptr;
    int scr = 0;
    Window root = 0, win = 0;
    Visual *visual = nullptr;
    int depth = CopyFromParent;
    Colormap cmap = None;
    bool argb = false, have_shape = false;
    XIM xim = nullptr;
    XIC xic = nullptr;
    cairo_surface_t *surf = nullptr;
    PangoContext *pctx = nullptr;
    PangoFontDescription *font_text = nullptr, *font_code = nullptr, *font_small = nullptr;
    PangoLayout *lay = nullptr;
    Cursor cur_text = 0, cur_arrow = 0, cur_hand = 0, cur_move = 0, cur_resize = 0;
    Atom A_WM_PROTOCOLS, A_WM_DELETE, A_NET_STATE, A_NET_ABOVE, A_NET_SKIP_TASKBAR, A_NET_SKIP_PAGER, A_NET_TYPE,
        A_NET_TYPE_DIALOG, A_NET_ACTIVE, A_NET_NAME, A_UTF8, A_MOTIF, A_NET_PID;

    double scale = 1, pad = 6, hpad = 12, vpad = 9, line_h = 20, small_h = 14, footer_h = 20;
    int W = 560, H = 100, win_x = 0, win_y = 0;
    Rect mon;

    std::vector<Mode> modes;
    size_t mode_i = 0;
    std::string text;
    size_t cur = 0, anchor = 0;
    std::vector<Snap> undo_stack, redo_stack;
    int last_kind = 0;
    double last_edit = 0;
    double goal_x = -1;  // remembered column for Up/Down
    double scroll = 0;
    bool focused = false, blink_on = true, need_redraw = true, selecting = false, moving = false;
    double next_blink = 0, flash_until = 0;
    std::string status;  // transient message in the footer (e.g. "Reading…")
    int click_count = 0;
    double last_click_t = 0;
    int last_click_x = 0, last_click_y = 0;
    int move_rx = 0, move_ry = 0, move_wx = 0, move_wy = 0;
    std::vector<Rect> chip_rects;
    PopupResult result = POP_CLOSED;
    Time last_time = CurrentTime;

    // Tab above the top-right edge with the close and pin buttons (0 = none).
    double notch_h = 0, notch_w = 0, ob_d = 14;
    enum { HIT_NONE, HIT_CLOSE, HIT_PIN, HIT_GRIP };
    // Pinned: stays open when another window gets focus. Unpinned: closes then.
    bool pinned = true;
    int hover_btn = HIT_NONE, press_btn = HIT_NONE;
    bool resizing = false, user_size = false;
    int rs_rx = 0, rs_ry = 0, rs_w = 0, rs_h = 0;

    // Context menu (an override-redirect window holding a pointer grab while open).
    Window menu_win = 0;
    cairo_surface_t *menu_surf = nullptr;
    std::vector<MenuItem> items;
    bool menu_open = false, menu_moved = false;
    int menu_x = 0, menu_y = 0, menu_w = 0, menu_h = 0, menu_hover = -1, menu_press = -1, menu_ox = 0, menu_oy = 0;
    double m_item_h = 0, m_sep_h = 0, m_padx = 0, m_pady = 0, m_text_h = 0;
    // While the menu is open the window grows (transparently) to cover it: focus-follows-mouse
    // compositors (Hyprland) skip popup menus, so leaving the body would focus the window behind.
    bool expanded = false;
    int ex_l = 0, ex_t = 0, ex_body_x = 0, ex_body_y = 0;
    bool done = false;

    Popup(const Config &c, Session &ss, int fd) : cfg(c), s(ss), cancel_fd(fd) {}

    Mode mode() const { return modes[mode_i]; }

    // ---------------------------------------------------------------- geometry

    Rect box() const {
        return {(int)pad, (int)(notch_h + pad), W - 2 * (int)pad, H - (int)notch_h - 3 * (int)pad - (int)footer_h};
    }
    int min_w() const { return (int)std::round(280 * scale); }
    int min_h() const { return (int)std::ceil(notch_h + 3 * pad + footer_h + 2 * vpad + line_h); }

    Rect button_rect(int which) const {  // HIT_CLOSE sits rightmost, HIT_PIN left of it
        int slot = which == HIT_CLOSE ? 0 : (cfg.close_button ? 1 : 0);
        double x = W - ob_d - slot * ob_d;
        return {(int)x, (int)std::round((notch_h - ob_d) / 2), (int)ob_d, (int)ob_d};
    }
    Rect grip_rect() const {
        int g = (int)std::round(14 * scale);
        return {W - g, H - g, g, g};
    }
    int hit_button(int x, int y) const {
        auto near = [&](Rect r) { return x >= r.x - 3 && x < r.x + r.w + 3 && y >= r.y - 3 && y < r.y + r.h + 3; };
        if (cfg.close_button && near(button_rect(HIT_CLOSE))) return HIT_CLOSE;
        if (cfg.pin_button && near(button_rect(HIT_PIN))) return HIT_PIN;
        if (cfg.resize_grip && grip_rect().contains(x, y)) return HIT_GRIP;
        return HIT_NONE;
    }
    double view_h() const { return box().h - 2 * vpad; }
    double text_w() const { return box().w - 2 * hpad; }

    double layout_h() {
        int w, h;
        pango_layout_get_pixel_size(lay, &w, &h);
        return std::max((double)h, line_h);
    }

    void apply_font() {
        pango_layout_set_font_description(lay, mode() == MODE_CODE ? font_code : font_text);
        PangoLayout *m = pango_layout_new(pctx);
        pango_layout_set_font_description(m, mode() == MODE_CODE ? font_code : font_text);
        pango_layout_set_text(m, "Ag", -1);
        int w, h;
        pango_layout_get_pixel_size(m, &w, &h);
        line_h = h;
        g_object_unref(m);
    }

    // Fit the window to the text: as wide as the longest line (within width..max_width), as tall as
    // the text up to max_lines. keep_width: only the height follows (while editing).
    void fit(bool keep_width) {
        pango_layout_set_text(lay, text.c_str(), (int)text.size());
        if (user_size) {  // a size the user dragged: keep it, only re-wrap the text
            if (!keep_width) {
                double sw, sh;
                if (load_size(sw, sh)) {
                    W = std::clamp((int)std::round(sw * scale), min_w(), std::max(min_w(), mon.w));
                    H = std::clamp((int)std::round(sh * scale), min_h(), std::max(min_h(), mon.h));
                }
                if (win) apply_geometry(true);
            }
            pango_layout_set_width(lay, (int)(text_w() * PANGO_SCALE));
            clamp_scroll();
            need_redraw = true;
            return;
        }
        if (!keep_width) {
            pango_layout_set_width(lay, -1);
            int nw, nh;
            pango_layout_get_pixel_size(lay, &nw, &nh);
            double minw = cfg.width * scale, maxw = std::min(cfg.max_width * scale, mon.w * 0.9);
            W = (int)std::clamp(nw + 2 * pad + 2 * hpad + 4 * scale, std::min(minw, maxw), maxw);
        }
        pango_layout_set_width(lay, (int)(text_w() * PANGO_SCALE));
        double content = std::min(layout_h(), cfg.max_lines * line_h);
        content = std::max(content, line_h);
        int nh = (int)std::ceil(notch_h + content + 2 * vpad + 3 * pad + footer_h);
        nh = std::min(nh, (int)(mon.h * 0.9));
        bool resized = nh != H || !keep_width;
        H = nh;
        if (resized && win) apply_geometry(true);
        clamp_scroll();
        need_redraw = true;
    }
    int cur_w = 0, cur_h = 0;

    // Push W/H (and win_x/win_y) to the window. keep_center: grow/shrink around its current center.
    void apply_geometry(bool keep_center) {
        if (keep_center) {
            int cx = win_x + cur_w / 2, cy = win_y + cur_h / 2;
            win_x = cx - W / 2, win_y = cy - H / 2;
            win_x = std::clamp(win_x, mon.x, std::max(mon.x, mon.x + mon.w - W));
            win_y = std::clamp(win_y, mon.y, std::max(mon.y, mon.y + mon.h - H));
        }
        set_size_hints();
        XMoveResizeWindow(dpy, win, win_x, win_y, W, H);
        cairo_xlib_surface_set_size(surf, W, H);
        apply_shape();
        cur_w = W, cur_h = H;
        pango_layout_set_width(lay, (int)(text_w() * PANGO_SCALE));
        clamp_scroll();
        need_redraw = true;
    }

    void center() {
        int px, py;
        pointer_pos(dpy, px, py);
        mon = monitor_at(dpy, px, py);
        win_x = mon.x + (mon.w - W) / 2;
        win_y = mon.y + (mon.h - H) / 2;
        set_size_hints();
        XMoveWindow(dpy, win, win_x, win_y);
    }

    void reset_size() {
        clear_size();
        user_size = false;
        fit(false);
    }

    void clamp_scroll() { scroll = std::clamp(scroll, 0.0, std::max(0.0, layout_h() - view_h())); }

    void scroll_to_cursor() {
        PangoRectangle r;
        pango_layout_get_cursor_pos(lay, (int)cur, &r, nullptr);
        double y = r.y / (double)PANGO_SCALE, h = std::max(r.height / (double)PANGO_SCALE, line_h);
        if (y < scroll) scroll = y;
        if (y + h > scroll + view_h()) scroll = y + h - view_h();
        clamp_scroll();
    }

    // ---------------------------------------------------------------- editing

    bool has_sel() const { return cur != anchor; }
    std::string sel_text() const {
        size_t a = std::min(cur, anchor), b = std::max(cur, anchor);
        return text.substr(a, b - a);
    }

    void push_undo(int kind) {
        double t = now_ms();
        if (kind && kind == last_kind && t - last_edit < 1000) {
            last_edit = t;
            return;  // typing a word is one undo step
        }
        undo_stack.push_back({text, cur, anchor});
        if (undo_stack.size() > 200) undo_stack.erase(undo_stack.begin());
        redo_stack.clear();
        last_kind = kind, last_edit = t;
    }

    void changed() {
        goal_x = -1;
        fit(true);
        scroll_to_cursor();
        blink_on = true, next_blink = now_ms() + 530;
    }

    void delete_sel() {
        size_t a = std::min(cur, anchor), b = std::max(cur, anchor);
        text.erase(a, b - a);
        cur = anchor = a;
    }

    void insert(const std::string &raw, int kind) {
        std::string t = sanitize(raw);
        if (t.empty() && !has_sel()) return;
        push_undo(has_sel() ? 0 : kind);
        if (has_sel()) delete_sel();
        text.insert(cur, t);
        cur = anchor = cur + t.size();
        changed();
    }

    void delete_range(size_t a, size_t b) {
        if (a == b) return;
        push_undo(2);
        text.erase(a, b - a);
        cur = anchor = a;
        changed();
    }

    void move_to(size_t to, bool extend) {
        cur = u8_fix(text, to);
        if (!extend) anchor = cur;
        last_kind = 0;
        scroll_to_cursor();
        blink_on = true, next_blink = now_ms() + 530;
        need_redraw = true;
    }

    void undo(bool redo) {
        auto &from = redo ? redo_stack : undo_stack;
        auto &to = redo ? undo_stack : redo_stack;
        if (from.empty()) return;
        to.push_back({text, cur, anchor});
        Snap sn = from.back();
        from.pop_back();
        text = sn.text, cur = std::min(sn.cur, text.size()), anchor = std::min(sn.anchor, text.size());
        last_kind = 0;
        changed();
    }

    // Visual line moves (wrapped lines count as lines).
    size_t line_move(int dir) {
        int line, x;
        pango_layout_index_to_line_x(lay, (int)cur, FALSE, &line, &x);
        if (goal_x < 0) goal_x = x;
        int target = line + dir, n = pango_layout_get_line_count(lay);
        if (target < 0) return 0;
        if (target >= n) return text.size();
        PangoLayoutLine *l = pango_layout_get_line_readonly(lay, target);
        int idx, trailing;
        pango_layout_line_x_to_index(l, (int)goal_x, &idx, &trailing);
        size_t i = (size_t)idx;
        for (int t = 0; t < trailing; t++) i = u8_next(text, i);
        return i;
    }

    void line_bounds(size_t at, size_t &a, size_t &b) {
        int line, x;
        pango_layout_index_to_line_x(lay, (int)at, FALSE, &line, &x);
        PangoLayoutLine *l = pango_layout_get_line_readonly(lay, line);
        a = (size_t)l->start_index, b = (size_t)(l->start_index + l->length);
        // A wrapped line ends where the next starts: stay before its trailing space.
        if (b > a && b < text.size() && text[b - 1] == ' ') b--;
    }

    void copy(const std::string &t, bool flash) {
        if (clipboard_set(t) && flash) flash_until = now_ms() + 1300;
        need_redraw = true;
    }

    void set_mode(size_t i) {
        if (i == mode_i && !text.empty()) return;
        Mode m = modes[i];
        status = "Reading…";
        need_redraw = true;
        redraw();
        XFlush(dpy);
        std::string t;
        if (!s.text_for(m, t, cancel_fd)) {
            status = s.error.empty() ? "No text found" : s.error;
            need_redraw = true;
            return;
        }
        status.clear();
        if (!text.empty()) push_undo(0);  // Ctrl+Z brings back the previous mode's (edited) text
        mode_i = i;
        s.mode = m;
        text = t;
        cur = anchor = 0;
        scroll = 0;
        apply_font();
        // The window keeps its size: it was fitted to the text once, when it opened.
        pango_layout_set_text(lay, text.c_str(), (int)text.size());
        pango_layout_set_width(lay, (int)(text_w() * PANGO_SCALE));
        clamp_scroll();
        need_redraw = true;
        if (cfg.copy_immediately) copy(text, false);
    }

    void run_action(int a) {
        switch (a) {
        case ACT_CLOSE: done = true; break;
        case ACT_COPY_CLOSE:
            clipboard_set(text);
            done = true;
            break;
        case ACT_NEWLINE: insert("\n", 1); break;
        case ACT_COPY: copy(has_sel() ? sel_text() : text, true); break;
        case ACT_CUT:
            if (has_sel()) {
                copy(sel_text(), false);
                delete_range(std::min(cur, anchor), std::max(cur, anchor));
            }
            break;
        case ACT_PASTE: {
            std::string t;
            if (clipboard_get(t)) insert(t, 0);
            break;
        }
        case ACT_UNDO: undo(false); break;
        case ACT_REDO: undo(true); break;
        case ACT_SELECT_ALL:
            anchor = 0, cur = text.size();
            need_redraw = true;
            break;
        case ACT_NEXT_MODE: set_mode((mode_i + 1) % modes.size()); break;
        case ACT_PREV_MODE: set_mode((mode_i + modes.size() - 1) % modes.size()); break;
        case ACT_RETAKE:
            result = POP_RETAKE;
            done = true;
            break;
        case ACT_CENTER: center(); break;
        case ACT_RESET_SIZE: reset_size(); break;
        case ACT_PIN:
            pinned = !pinned;
            save_pinned(pinned);
            need_redraw = true;
            break;
        }
    }

    // ---------------------------------------------------------------- drawing

    // Window outline: the body (rounded by window_radius) plus the notch tab at the top right.
    void outline(cairo_t *cr, double inset) {
        double r = std::max(0.0, std::min(cfg.window_radius * scale, std::min((double)W, H - notch_h) / 2) - inset);
        double x0 = inset, x1 = W - inset, y0 = notch_h + inset, yb = H - inset;
        if (notch_h <= 0) {
            rounded(cr, x0, y0, x1 - x0, yb - y0, r);
            return;
        }
        double nr = std::max(0.0, std::min(cfg.window_radius * scale * 0.75, notch_h / 2) - inset);
        double nx = W - notch_w + inset, ny = inset;
        cairo_new_sub_path(cr);
        cairo_arc(cr, x0 + r, y0 + r, r, M_PI, 1.5 * M_PI);
        cairo_line_to(cr, nx, y0);
        cairo_arc(cr, nx + nr, ny + nr, nr, M_PI, 1.5 * M_PI);
        cairo_arc(cr, x1 - nr, ny + nr, nr, 1.5 * M_PI, 2 * M_PI);
        cairo_arc(cr, x1 - r, yb - r, r, 0, 0.5 * M_PI);
        cairo_arc(cr, x0 + r, yb - r, r, 0.5 * M_PI, M_PI);
        cairo_close_path(cr);
    }

    void apply_shape() {
        if (!have_shape) return;
        int kind = argb ? ShapeInput : ShapeBounding;
        if (cfg.window_radius <= 0 && notch_h <= 0) {
            XShapeCombineMask(dpy, win, kind, 0, 0, None, ShapeSet);
            return;
        }
        Pixmap pm = XCreatePixmap(dpy, win, W, H, 1);
        cairo_surface_t *ms = cairo_xlib_surface_create_for_bitmap(dpy, pm, ScreenOfDisplay(dpy, scr), W, H);
        cairo_t *cr = cairo_create(ms);
        cairo_set_operator(cr, CAIRO_OPERATOR_CLEAR);
        cairo_paint(cr);
        cairo_set_operator(cr, CAIRO_OPERATOR_OVER);
        cairo_set_antialias(cr, CAIRO_ANTIALIAS_NONE);
        cairo_set_source_rgba(cr, 1, 1, 1, 1);
        outline(cr, 0);
        cairo_fill(cr);
        cairo_destroy(cr);
        cairo_surface_destroy(ms);
        XShapeCombineMask(dpy, win, kind, 0, 0, pm, ShapeSet);
        XFreePixmap(dpy, pm);
    }

    PangoLayout *small(const std::string &t) {
        PangoLayout *l = pango_layout_new(pctx);
        pango_layout_set_font_description(l, font_small);
        pango_layout_set_text(l, t.c_str(), -1);
        return l;
    }

    void redraw() {
        if (!need_redraw || !surf) return;
        need_redraw = false;
        cairo_t *cr = cairo_create(surf);
        cairo_push_group(cr);
        if (argb) {
            cairo_set_operator(cr, CAIRO_OPERATOR_SOURCE);
            cairo_set_source_rgba(cr, 0, 0, 0, 0);
            cairo_paint(cr);
            cairo_set_operator(cr, CAIRO_OPERATOR_OVER);
            if (expanded) cairo_translate(cr, ex_l, ex_t);
            outline(cr, 0);
            set_color(cr, cfg.bg);
            cairo_fill(cr);
        } else {
            set_color(cr, cfg.bg);
            cairo_paint(cr);
        }
        double wb = cfg.window_border > 0 ? std::max(1.0, std::round(cfg.window_border * scale)) : 0;
        if (wb > 0) {
            outline(cr, wb / 2);
            set_color(cr, focused ? cfg.border_focused : cfg.border);
            cairo_set_line_width(cr, wb);
            cairo_stroke(cr);
        }

        // Text box
        Rect b = box();
        double bw = cfg.border_width > 0 ? std::max(1.0, std::round(cfg.border_width * scale)) : 0;
        rounded(cr, b.x + bw / 2, b.y + bw / 2, b.w - bw, b.h - bw, cfg.radius * scale);
        set_color(cr, cfg.field);
        cairo_fill_preserve(cr);
        if (bw > 0) {
            set_color(cr, focused ? cfg.accent : cfg.border);
            cairo_set_line_width(cr, bw);
            cairo_stroke(cr);
        } else cairo_new_path(cr);

        cairo_save(cr);
        cairo_rectangle(cr, b.x + bw, b.y + bw, b.w - 2 * bw, b.h - 2 * bw);
        cairo_clip(cr);
        double tx = b.x + hpad, ty = b.y + vpad - scroll;
        PangoAttrList *attrs = pango_attr_list_new();
        if (has_sel()) {
            uint32_t c = cfg.sel;
            PangoAttribute *bg = pango_attr_background_new((guint16)(((c >> 16) & 0xff) * 257),
                                                           (guint16)(((c >> 8) & 0xff) * 257), (guint16)((c & 0xff) * 257));
            bg->start_index = (guint)std::min(cur, anchor);
            bg->end_index = (guint)std::max(cur, anchor);
            pango_attr_list_insert(attrs, bg);
        }
        pango_layout_set_attributes(lay, attrs);
        pango_attr_list_unref(attrs);
        if (text.empty()) {
            PangoLayout *ph = pango_layout_new(pctx);
            pango_layout_set_font_description(ph, font_text);
            pango_layout_set_text(ph, "No text", -1);
            set_color(cr, cfg.muted);
            cairo_move_to(cr, tx, ty);
            pango_cairo_show_layout(cr, ph);
            g_object_unref(ph);
        } else {
            set_color(cr, cfg.fg);
            cairo_move_to(cr, tx, ty);
            pango_cairo_show_layout(cr, lay);
        }
        if (focused && blink_on) {
            PangoRectangle r;
            pango_layout_get_cursor_pos(lay, (int)cur, &r, nullptr);
            double cw = std::max(1.0, std::round(1.5 * scale));
            set_color(cr, cfg.accent);
            cairo_rectangle(cr, std::round(tx + r.x / (double)PANGO_SCALE), ty + r.y / (double)PANGO_SCALE, cw,
                            std::max(r.height / (double)PANGO_SCALE, line_h));
            cairo_fill(cr);
        }
        double lh = layout_h();
        if (lh > view_h() + 1) {  // scroll position indicator
            double track = b.h - 2 * vpad, th = std::max(16 * scale, track * view_h() / lh);
            double y = b.y + vpad + (track - th) * scroll / (lh - view_h());
            rounded(cr, b.x + b.w - 5 * scale, y, 3 * scale, th, 1.5 * scale);
            set_color(cr, cfg.muted, 0.6);
            cairo_fill(cr);
        }
        cairo_restore(cr);

        // Footer: mode chips on the left, status/hint on the right.
        double fy = b.y + b.h + pad, x = b.x;
        chip_rects.clear();
        double cpx = std::round(7 * scale);
        for (size_t i = 0; i < modes.size(); i++) {
            PangoLayout *l = small(mode_name(modes[i]));
            int w, h;
            pango_layout_get_pixel_size(l, &w, &h);
            Rect r{(int)x, (int)fy, (int)(w + 2 * cpx), (int)footer_h};
            chip_rects.push_back(r);
            if (i == mode_i) {
                rounded(cr, r.x + 0.5, r.y + 0.5, r.w - 1, r.h - 1, std::min(cfg.radius * scale, r.h / 2.0));
                set_color(cr, cfg.field);
                cairo_fill_preserve(cr);
                set_color(cr, cfg.border);
                cairo_set_line_width(cr, 1);
                cairo_stroke(cr);
            }
            set_color(cr, i == mode_i ? cfg.fg : cfg.muted);
            cairo_move_to(cr, r.x + cpx, r.y + (footer_h - h) / 2);
            pango_cairo_show_layout(cr, l);
            g_object_unref(l);
            x += r.w + std::round(2 * scale);
        }
        bool flashing = now_ms() < flash_until;
        std::string right = !status.empty() ? status
                            : flashing      ? "Copied ✓"
                                            : cfg.lang + "  ·  Enter copies  ·  Esc closes";
        PangoLayout *l = small(right);
        int w, h;
        pango_layout_get_pixel_size(l, &w, &h);
        double right_edge = cfg.resize_grip ? grip_rect().x - std::round(2 * scale) : b.x + b.w - std::round(2 * scale);
        double rx = right_edge - w;
        if (rx > x + 8 * scale || !status.empty() || flashing) {
            set_color(cr, flashing ? cfg.accent : !status.empty() && status != "Reading…" ? cfg.error : cfg.muted);
            cairo_move_to(cr, std::max(rx, x + 8 * scale), fy + (footer_h - h) / 2);
            pango_cairo_show_layout(cr, l);
        }
        g_object_unref(l);

        // Notch buttons: just the icon on the window background; hover changes its color.
        if (cfg.close_button) {
            Rect c = button_rect(HIT_CLOSE);
            bool hov = hover_btn == HIT_CLOSE || press_btn == HIT_CLOSE;
            double ccx = c.x + c.w / 2.0, ccy = c.y + c.h / 2.0, ck = c.w * 0.17;
            set_color(cr, hov ? cfg.error : cfg.muted, press_btn == HIT_CLOSE ? 0.7 : 1);
            cairo_set_line_width(cr, std::max(1.0, 1.2 * scale));
            cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND);
            cairo_move_to(cr, ccx - ck, ccy - ck);
            cairo_line_to(cr, ccx + ck, ccy + ck);
            cairo_move_to(cr, ccx + ck, ccy - ck);
            cairo_line_to(cr, ccx - ck, ccy + ck);
            cairo_stroke(cr);
        }
        if (cfg.pin_button) {  // a push pin: upright and filled when pinned, tilted outline when not
            Rect c = button_rect(HIT_PIN);
            bool hov = hover_btn == HIT_PIN || press_btn == HIT_PIN;
            double ccx = c.x + c.w / 2.0, ccy = c.y + c.h / 2.0, u = c.w * 0.085;
            if (pinned) {  // pressed look: a small rounded square behind it
                double sq = std::round(c.w * 0.72);
                rounded(cr, std::round(ccx - sq / 2), std::round(ccy - sq / 2), sq, sq, std::round(3 * scale));
                set_color(cr, cfg.field);
                cairo_fill(cr);
            }
            cairo_save(cr);
            cairo_translate(cr, ccx, ccy + 0.1 * u);
            if (!pinned) cairo_rotate(cr, M_PI / 4);
            static const double P[][2] = {{-1.2, -2.6}, {1.2, -2.6}, {1.2, -2.0},   {0.75, -2.0},  {0.75, -0.7},
                                          {1.7, 0.3},   {-1.7, 0.3}, {-0.75, -0.7}, {-0.75, -2.0}, {-1.2, -2.0}};
            for (size_t i = 0; i < sizeof P / sizeof P[0]; i++) cairo_line_to(cr, P[i][0] * u, P[i][1] * u);
            cairo_close_path(cr);
            cairo_move_to(cr, 0, 0.3 * u);
            cairo_line_to(cr, 0, 2.7 * u);
            cairo_restore(cr);
            set_color(cr, pinned ? cfg.accent : hov ? cfg.fg : cfg.muted, press_btn == HIT_PIN ? 0.7 : 1);
            cairo_set_line_width(cr, std::max(1.0, 1.1 * scale));
            cairo_set_line_join(cr, CAIRO_LINE_JOIN_ROUND);
            cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND);
            if (pinned) cairo_fill_preserve(cr);  // fills the head; the needle is an open line
            cairo_stroke(cr);
        }
        if (cfg.resize_grip) {  // three short diagonals in the bottom-right corner
            Rect g = grip_rect();
            bool hov = hover_btn == HIT_GRIP || resizing;
            set_color(cr, hov ? cfg.fg : cfg.muted, hov ? 1 : 0.7);
            cairo_set_line_width(cr, std::max(1.0, 1.0 * scale));
            cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND);
            double inset = std::round(3 * scale) + (cfg.window_radius > 0 ? cfg.window_radius * scale * 0.3 : 0);
            double ex = g.x + g.w - inset, ey = g.y + g.h - inset, step = std::round(3.5 * scale);
            for (int k = 1; k <= 3; k++) {
                cairo_move_to(cr, ex - k * step, ey);
                cairo_line_to(cr, ex, ey - k * step);
            }
            cairo_stroke(cr);
        }

        cairo_pop_group_to_source(cr);
        cairo_set_operator(cr, CAIRO_OPERATOR_SOURCE);
        cairo_paint(cr);
        cairo_destroy(cr);
        cairo_surface_flush(surf);
    }

    // ---------------------------------------------------------------- input

    size_t index_at(int x, int y) {
        Rect b = box();
        double lx = x - b.x - hpad, ly = y - b.y - vpad + scroll;
        int idx, trailing;
        pango_layout_xy_to_index(lay, (int)(lx * PANGO_SCALE), (int)(ly * PANGO_SCALE), &idx, &trailing);
        size_t i = (size_t)idx;
        for (int t = 0; t < trailing; t++) i = u8_next(text, i);
        return std::min(i, text.size());
    }

    void on_key(XKeyEvent &ev) {
        if (menu_open) {
            menu_key(XLookupKeysym(&ev, 0));
            return;
        }
        char buf[256];
        KeySym ks = NoSymbol;
        Status st = 0;
        int n = xic ? Xutf8LookupString(xic, &ev, buf, sizeof buf - 1, &ks, &st)
                    : XLookupString(&ev, buf, sizeof buf - 1, &ks, nullptr);
        if (n < 0) n = 0;
        buf[n] = 0;
        unsigned mods = ev.state & MOD_MASK;
        KeySym base = norm_keysym(XLookupKeysym(&ev, 0));
        KeySym nk = norm_keysym(ks);
        for (auto &bnd : bindings)
            if (bnd.mods == mods && (bnd.ks == base || bnd.ks == nk)) {
                run_action(bnd.action);
                return;
            }
        bool shift = mods & ShiftMask, ctrl = mods & ControlMask;
        switch (base) {
        case XK_Left:
            if (has_sel() && !shift) move_to(std::min(cur, anchor), false);
            else move_to(ctrl ? word_left(text, cur) : u8_prev(text, cur), shift);
            goal_x = -1;
            return;
        case XK_Right:
            if (has_sel() && !shift) move_to(std::max(cur, anchor), false);
            else move_to(ctrl ? word_right(text, cur) : u8_next(text, cur), shift);
            goal_x = -1;
            return;
        case XK_Up:
        case XK_Down: {
            double g = goal_x;
            size_t to = line_move(base == XK_Up ? -1 : 1);
            g = goal_x;
            move_to(to, shift);
            goal_x = g;
            return;
        }
        case XK_Page_Up:
        case XK_Page_Down: {
            int lines = std::max(1, (int)(view_h() / line_h) - 1);
            size_t to = cur;
            double g = goal_x;
            for (int i = 0; i < lines; i++) {
                size_t save = cur;
                cur = line_move(base == XK_Page_Up ? -1 : 1);
                to = cur;
                if (cur == save) break;
            }
            g = goal_x;
            cur = to;
            move_to(to, shift);
            goal_x = g;
            return;
        }
        case XK_Home: {
            size_t a, b;
            line_bounds(cur, a, b);
            move_to(ctrl ? 0 : a, shift);
            goal_x = -1;
            return;
        }
        case XK_End: {
            size_t a, b;
            line_bounds(cur, a, b);
            move_to(ctrl ? text.size() : b, shift);
            goal_x = -1;
            return;
        }
        case XK_BackSpace:
            if (has_sel()) delete_range(std::min(cur, anchor), std::max(cur, anchor));
            else delete_range(ctrl ? word_left(text, cur) : u8_prev(text, cur), cur);
            return;
        case XK_Delete:
            if (has_sel()) delete_range(std::min(cur, anchor), std::max(cur, anchor));
            else delete_range(cur, ctrl ? word_right(text, cur) : u8_next(text, cur));
            return;
        case XK_Tab: return;
        }
        if (ctrl || (mods & Mod4Mask)) return;  // unbound shortcut: don't type it
        if (n > 0 && (unsigned char)buf[0] >= 0x20 && buf[0] != 0x7f) insert(buf, 1);
    }

    void on_press(XButtonEvent &e) {
        if (e.button == Button4 || e.button == Button5) {
            scroll += (e.button == Button4 ? -3 : 3) * line_h;
            clamp_scroll();
            need_redraw = true;
            return;
        }
        if (e.button == Button3) {
            if (cfg.context_menu) menu_open_at(e.x_root, e.y_root);
            return;
        }
        if (e.button != Button1) return;
        int hb = hit_button(e.x, e.y);
        if (hb == HIT_GRIP) {
            resizing = true;
            rs_rx = e.x_root, rs_ry = e.y_root, rs_w = W, rs_h = H;
            need_redraw = true;
            return;
        }
        if (hb != HIT_NONE) {
            press_btn = hb;
            need_redraw = true;
            return;
        }
        for (size_t i = 0; i < chip_rects.size(); i++)
            if (chip_rects[i].contains(e.x, e.y)) {
                set_mode(i);
                return;
            }
        Rect b = box();
        if (!b.contains(e.x, e.y)) {  // background: drag the window
            moving = true;
            Window child;
            XTranslateCoordinates(dpy, win, root, 0, 0, &move_wx, &move_wy, &child);
            move_rx = e.x_root, move_ry = e.y_root;
            XDefineCursor(dpy, win, cur_move);
            return;
        }
        double t = now_ms();
        if (t - last_click_t < 400 && std::abs(e.x - last_click_x) < 5 && std::abs(e.y - last_click_y) < 5) click_count++;
        else click_count = 1;
        last_click_t = t, last_click_x = e.x, last_click_y = e.y;
        size_t i = index_at(e.x, e.y);
        goal_x = -1;
        if (click_count == 2) {  // word
            size_t a = i, z = i;
            if (i < text.size() && char_class(text, i) != 0) {
                int c = char_class(text, i);
                while (a > 0 && char_class(text, u8_prev(text, a)) == c) a = u8_prev(text, a);
                while (z < text.size() && char_class(text, z) == c) z = u8_next(text, z);
            }
            anchor = a, cur = z;
        } else if (click_count >= 3) {  // the whole line (up to newlines)
            size_t a = text.rfind('\n', i ? i - 1 : 0);
            a = (a == std::string::npos || i == 0) ? 0 : a + 1;
            size_t z = text.find('\n', i);
            anchor = a, cur = z == std::string::npos ? text.size() : z;
        } else {
            cur = i;
            if (!(e.state & ShiftMask)) anchor = i;
            selecting = true;
        }
        last_kind = 0;
        blink_on = true, next_blink = t + 530;
        need_redraw = true;
    }

    void on_motion(XMotionEvent &e) {
        if (resizing) {
            int nw = std::max(min_w(), rs_w + e.x_root - rs_rx), nh = std::max(min_h(), rs_h + e.y_root - rs_ry);
            if (nw != W || nh != H) {
                W = nw, H = nh;
                apply_geometry(false);
            }
            return;
        }
        if (moving) {
            win_x = move_wx + e.x_root - move_rx;
            win_y = move_wy + e.y_root - move_ry;
            set_size_hints();
            XMoveWindow(dpy, win, win_x, win_y);
            return;
        }
        if (selecting) {
            Rect b = box();
            if (e.y < b.y) scroll -= line_h / 2;
            if (e.y > b.y + b.h) scroll += line_h / 2;
            clamp_scroll();
            cur = index_at(e.x, e.y);
            need_redraw = true;
            return;
        }
        int hb = hit_button(e.x, e.y);
        if (hb != hover_btn) hover_btn = hb, need_redraw = true;
        bool on_chip = false;
        for (auto &r : chip_rects) on_chip |= r.contains(e.x, e.y);
        XDefineCursor(dpy, win, hb == HIT_GRIP                     ? cur_resize
                                : hb != HIT_NONE || on_chip        ? cur_hand
                                : box().contains(e.x, e.y)         ? cur_text
                                                                   : cur_move);
    }

    void on_release(XButtonEvent &e) {
        if (e.button != Button1) return;
        selecting = false;
        if (moving) {
            moving = false;
            XDefineCursor(dpy, win, cur_move);
            return;
        }
        if (resizing) {
            resizing = false;
            user_size = true;
            save_size(W / scale, H / scale);
            need_redraw = true;
            return;
        }
        if (press_btn != HIT_NONE) {
            int b = press_btn;
            press_btn = HIT_NONE;
            need_redraw = true;
            if (hit_button(e.x, e.y) != b) return;
            if (b == HIT_CLOSE) done = true;
            else if (b == HIT_PIN) run_action(ACT_PIN);
        }
    }

    // ---------------------------------------------------------------- context menu

    std::string shortcut_hint(int action) {
        for (auto &b : bindings) {
            if (b.action != action) continue;
            std::string s;
            if (b.mods & ControlMask) s += "Ctrl+";
            if (b.mods & ShiftMask) s += "Shift+";
            if (b.mods & Mod1Mask) s += "Alt+";
            if (b.mods & Mod4Mask) s += "Super+";
            const char *k = XKeysymToString(b.ks);
            std::string key = k ? k : "?";
            if (key.size() == 1) key[0] = (char)toupper((unsigned char)key[0]);
            else if (key == "Escape") key = "Esc";
            else if (key == "Return") key = "Enter";
            return s + key;
        }
        return "";
    }

    void build_menu() {
        items.clear();
        items.push_back({"Copy", ACT_COPY, -1, false, false, false});
        items.push_back({"Copy and close", ACT_COPY_CLOSE, -1, true, false, false});
        for (size_t i = 0; i < modes.size(); i++)
            items.push_back({modes[i] == MODE_QR ? "QR code" : mode_name(modes[i]), -1, (int)i, i + 1 == modes.size(),
                             false, i == mode_i});
        items.push_back({"Select another area", ACT_RETAKE, -1, false, false, false});
        items.push_back({"Pinned", ACT_PIN, -1, false, false, pinned});
        items.push_back({"Center", ACT_CENTER, -1, false, false, false});
        items.push_back({"Reset size", ACT_RESET_SIZE, -1, true, false, false});
        items.push_back({"Close", ACT_CLOSE, -1, false, false, false});
    }

    double menu_item_y(int i) {
        double y = m_pady;
        for (int k = 0; k < i; k++) y += m_item_h + (items[k].sep_after ? m_sep_h : 0);
        return y;
    }

    int menu_item_at(int x, int y) {
        if (x < 0 || x >= menu_w) return -1;
        for (int i = 0; i < (int)items.size(); i++) {
            double iy = menu_item_y(i);
            if (y >= iy && y < iy + m_item_h) return i;
        }
        return -1;
    }

    PangoLayout *menu_layout(const std::string &t) {
        PangoLayout *l = pango_layout_new(pctx);
        PangoFontDescription *f = pango_font_description_copy(font_text);
        pango_font_description_set_size(f, (int)(pango_font_description_get_size(font_text) * 0.92));
        pango_layout_set_font_description(l, f);
        pango_font_description_free(f);
        pango_layout_set_text(l, t.data(), (int)t.size());
        return l;
    }

    void shape_rounded(Window w, int ww, int hh, double r) {
        if (!have_shape) return;
        int kind = argb ? ShapeInput : ShapeBounding;
        if (r <= 0.5) {
            XShapeCombineMask(dpy, w, kind, 0, 0, None, ShapeSet);
            return;
        }
        Pixmap pm = XCreatePixmap(dpy, w, ww, hh, 1);
        cairo_surface_t *ms = cairo_xlib_surface_create_for_bitmap(dpy, pm, ScreenOfDisplay(dpy, scr), ww, hh);
        cairo_t *cr = cairo_create(ms);
        cairo_set_operator(cr, CAIRO_OPERATOR_CLEAR);
        cairo_paint(cr);
        cairo_set_operator(cr, CAIRO_OPERATOR_OVER);
        cairo_set_antialias(cr, CAIRO_ANTIALIAS_NONE);
        cairo_set_source_rgba(cr, 1, 1, 1, 1);
        rounded(cr, 0, 0, ww, hh, r);
        cairo_fill(cr);
        cairo_destroy(cr);
        cairo_surface_destroy(ms);
        XShapeCombineMask(dpy, w, kind, 0, 0, pm, ShapeSet);
        XFreePixmap(dpy, pm);
    }

    void menu_redraw() {
        if (!menu_open || !menu_surf) return;
        cairo_t *cr = cairo_create(menu_surf);
        cairo_push_group(cr);
        double r = std::min(cfg.radius * scale, 8 * scale);
        if (!argb) {
            set_color(cr, cfg.bg);
            cairo_paint(cr);
        }
        rounded(cr, 0.5, 0.5, menu_w - 1, menu_h - 1, std::max(0.0, r - 0.5));
        set_color(cr, cfg.field);
        cairo_fill_preserve(cr);
        set_color(cr, cfg.border);
        cairo_set_line_width(cr, 1);
        cairo_stroke(cr);
        double inset = std::round(4 * scale), check_w = std::round(16 * scale);
        for (int i = 0; i < (int)items.size(); i++) {
            const MenuItem &it = items[i];
            double y = menu_item_y(i);
            bool hov = i == menu_hover && !it.disabled;
            if (hov) {
                rounded(cr, inset, y, menu_w - 2 * inset, m_item_h, std::min(r, m_item_h / 2) * 0.7);
                set_color(cr, cfg.sel);
                cairo_fill(cr);
            }
            double ty = y + std::round((m_item_h - m_text_h) / 2);
            if (it.checked) {
                PangoLayout *c = menu_layout("\u2713");
                set_color(cr, cfg.accent);
                cairo_move_to(cr, m_padx, ty);
                pango_cairo_show_layout(cr, c);
                g_object_unref(c);
            }
            PangoLayout *l = menu_layout(it.label);
            set_color(cr, it.disabled ? cfg.muted : cfg.fg);
            cairo_move_to(cr, m_padx + check_w, ty);
            pango_cairo_show_layout(cr, l);
            g_object_unref(l);
            std::string hint = it.mode >= 0 ? "" : shortcut_hint(it.action);
            if (!hint.empty()) {
                PangoLayout *hl = menu_layout(hint);
                int hw, hh;
                pango_layout_get_pixel_size(hl, &hw, &hh);
                set_color(cr, cfg.muted);
                cairo_move_to(cr, menu_w - m_padx - hw, ty);
                pango_cairo_show_layout(cr, hl);
                g_object_unref(hl);
            }
            if (it.sep_after && i + 1 < (int)items.size()) {
                double sy = std::round(y + m_item_h + m_sep_h / 2) + 0.5;
                set_color(cr, cfg.border);
                cairo_move_to(cr, inset * 2, sy);
                cairo_line_to(cr, menu_w - inset * 2, sy);
                cairo_stroke(cr);
            }
        }
        cairo_pop_group_to_source(cr);
        cairo_set_operator(cr, CAIRO_OPERATOR_SOURCE);
        cairo_paint(cr);
        cairo_destroy(cr);
        cairo_surface_flush(menu_surf);
    }

    void grow_for_menu() {
        if (!argb) return;  // without a compositor the cut-out can't be transparent
        Window child;
        int bx, by;
        XTranslateCoordinates(dpy, win, root, 0, 0, &bx, &by, &child);
        int x0 = std::min(bx, menu_x), y0 = std::min(by, menu_y);
        int x1 = std::max(bx + W, menu_x + menu_w), y1 = std::max(by + H, menu_y + menu_h);
        if (x0 == bx && y0 == by && x1 == bx + W && y1 == by + H) return;  // the menu fits over the body
        expanded = true;
        ex_body_x = bx, ex_body_y = by;
        ex_l = bx - x0, ex_t = by - y0;
        XSizeHints *h = XAllocSizeHints();
        h->flags = PPosition | USPosition | PMinSize | PMaxSize;
        h->x = x0, h->y = y0;
        h->min_width = h->max_width = x1 - x0;
        h->min_height = h->max_height = y1 - y0;
        XSetWMNormalHints(dpy, win, h);
        XFree(h);
        XMoveResizeWindow(dpy, win, x0, y0, x1 - x0, y1 - y0);
        cairo_xlib_surface_set_size(surf, x1 - x0, y1 - y0);
        if (have_shape) XShapeCombineMask(dpy, win, ShapeInput, 0, 0, None, ShapeSet);
        need_redraw = true;
    }

    void shrink_after_menu() {
        if (!expanded) return;
        expanded = false;
        ex_l = ex_t = 0;
        win_x = ex_body_x, win_y = ex_body_y;
        set_size_hints();
        XMoveResizeWindow(dpy, win, win_x, win_y, W, H);
        cairo_xlib_surface_set_size(surf, W, H);
        apply_shape();
        need_redraw = true;
    }

    void menu_close() {
        if (!menu_open) return;
        menu_open = false;
        XUngrabPointer(dpy, CurrentTime);
        XUnmapWindow(dpy, menu_win);
        menu_hover = menu_press = -1;
        shrink_after_menu();
    }

    void menu_open_at(int rx, int ry) {
        build_menu();
        if (!menu_win) {
            XSetWindowAttributes wa{};
            wa.override_redirect = True;
            wa.save_under = True;
            wa.background_pixel = argb ? 0 : cfg.field;
            wa.border_pixel = 0;
            wa.colormap = cmap;
            wa.event_mask = ExposureMask | ButtonPressMask | ButtonReleaseMask | PointerMotionMask;
            menu_win = XCreateWindow(dpy, root, 0, 0, 10, 10, 0, depth, InputOutput, visual,
                                     CWOverrideRedirect | CWSaveUnder | CWBackPixel | CWBorderPixel | CWColormap |
                                         CWEventMask,
                                     &wa);
            Atom popup = XInternAtom(dpy, "_NET_WM_WINDOW_TYPE_POPUP_MENU", False);
            XChangeProperty(dpy, menu_win, A_NET_TYPE, XA_ATOM, 32, PropModeReplace, (unsigned char *)&popup, 1);
            menu_surf = cairo_xlib_surface_create(dpy, menu_win, visual, 10, 10);
        }
        PangoLayout *l = menu_layout("Ag");
        int tw, th;
        pango_layout_get_pixel_size(l, &tw, &th);
        g_object_unref(l);
        m_text_h = th;
        m_padx = std::round(10 * scale);
        m_pady = std::round(4 * scale);
        m_item_h = std::round(th + 2 * 5 * scale);
        m_sep_h = std::round(7 * scale);
        double maxw = 0;
        for (auto &it : items) {
            PangoLayout *a = menu_layout(it.label);
            int aw, ah;
            pango_layout_get_pixel_size(a, &aw, &ah);
            g_object_unref(a);
            double w = aw + std::round(16 * scale);
            std::string hint = it.mode >= 0 ? "" : shortcut_hint(it.action);
            if (!hint.empty()) {
                PangoLayout *b = menu_layout(hint);
                int bw, bh;
                pango_layout_get_pixel_size(b, &bw, &bh);
                g_object_unref(b);
                w += std::round(28 * scale) + bw;
            }
            maxw = std::max(maxw, w);
        }
        menu_w = (int)std::max(std::round(170 * scale), maxw + 2 * m_padx);
        menu_h = (int)std::round(menu_item_y((int)items.size()) + m_pady);

        Rect m = monitor_at(dpy, rx, ry);  // at the pointer, flipped to stay on the monitor
        menu_x = rx + 1, menu_y = ry + 1;
        if (menu_x + menu_w > m.x + m.w) menu_x = rx - menu_w;
        if (menu_y + menu_h > m.y + m.h) menu_y = ry - menu_h;
        menu_x = std::max(m.x, menu_x), menu_y = std::max(m.y, menu_y);
        menu_ox = rx, menu_oy = ry;

        XMoveResizeWindow(dpy, menu_win, menu_x, menu_y, menu_w, menu_h);
        cairo_xlib_surface_set_size(menu_surf, menu_w, menu_h);
        shape_rounded(menu_win, menu_w, menu_h, std::min(cfg.radius * scale, 8 * scale));
        grow_for_menu();
        XMapRaised(dpy, menu_win);
        menu_open = true;
        menu_moved = false;
        menu_hover = menu_press = -1;
        XGrabPointer(dpy, menu_win, False, ButtonPressMask | ButtonReleaseMask | PointerMotionMask, GrabModeAsync,
                     GrabModeAsync, None, cur_arrow, last_time);
    }

    void menu_activate(int i) {
        menu_close();
        if (i < 0 || i >= (int)items.size() || items[i].disabled) return;
        if (items[i].mode >= 0) set_mode((size_t)items[i].mode);
        else run_action(items[i].action);
        need_redraw = true;
    }

    // Pointer events while the menu is open (it holds a pointer grab, so they all come here).
    void menu_pointer(XEvent &ev) {
        int rx = ev.type == MotionNotify ? ev.xmotion.x_root : ev.xbutton.x_root;
        int ry = ev.type == MotionNotify ? ev.xmotion.y_root : ev.xbutton.y_root;
        int idx = menu_item_at(rx - menu_x, ry - menu_y);
        if (ev.type == MotionNotify) {
            if (std::abs(rx - menu_ox) > 3 || std::abs(ry - menu_oy) > 3) menu_moved = true;
            if (idx != menu_hover) {
                menu_hover = idx;
                menu_redraw();
            }
        } else if (ev.type == ButtonPress) {
            bool inside = rx >= menu_x && rx < menu_x + menu_w && ry >= menu_y && ry < menu_y + menu_h;
            if (!inside) menu_close();
            else menu_press = idx;
        } else if (ev.type == ButtonRelease) {
            // A click on an item, or press-drag-release from the right-click that opened the menu.
            if (idx >= 0 && (idx == menu_press || (menu_press == -1 && menu_moved))) menu_activate(idx);
            menu_press = -1;
        }
    }

    void menu_key(KeySym ks) {
        int n = (int)items.size();
        auto step = [&](int d) {
            for (int k = 0; k < n; k++) {
                menu_hover = ((menu_hover < 0 ? (d > 0 ? -1 : 0) : menu_hover) + d + n) % n;
                if (!items[menu_hover].disabled) break;
            }
            menu_redraw();
        };
        switch (norm_keysym(ks)) {
        case XK_Escape: menu_close(); break;
        case XK_Up: step(-1); break;
        case XK_Down: step(1); break;
        case XK_Return:
        case XK_KP_Enter:
        case XK_space:
            if (menu_hover >= 0) menu_activate(menu_hover);
            break;
        }
    }

    // ---------------------------------------------------------------- setup

    void set_size_hints() {
        XSizeHints *h = XAllocSizeHints();
        h->flags = PPosition | USPosition | PMinSize | PMaxSize;
        h->x = win_x, h->y = win_y;
        h->min_width = h->max_width = W;
        h->min_height = h->max_height = H;
        XSetWMNormalHints(dpy, win, h);
        XFree(h);
    }

    void activate() {
        XEvent e{};
        e.xclient.type = ClientMessage;
        e.xclient.window = win;
        e.xclient.message_type = A_NET_ACTIVE;
        e.xclient.format = 32;
        e.xclient.data.l[0] = 2;  // source: pager, so focus-stealing prevention lets it through
        e.xclient.data.l[1] = CurrentTime;
        XSendEvent(dpy, root, False, SubstructureRedirectMask | SubstructureNotifyMask, &e);
        XRaiseWindow(dpy, win);
        XSetInputFocus(dpy, win, RevertToParent, CurrentTime);
    }

    bool setup(const std::string &initial, const Rect &near) {
        setlocale(LC_ALL, "");
        dpy = XOpenDisplay(nullptr);
        if (!dpy) return false;
        scr = DefaultScreen(dpy);
        root = RootWindow(dpy, scr);
        visual = DefaultVisual(dpy, scr);
        cmap = DefaultColormap(dpy, scr);
        char cm_name[32];
        snprintf(cm_name, sizeof cm_name, "_NET_WM_CM_S%d", scr);
        XVisualInfo vi;
        if (XGetSelectionOwner(dpy, XInternAtom(dpy, cm_name, False)) != None &&
            XMatchVisualInfo(dpy, scr, 32, TrueColor, &vi)) {
            argb = true;
            visual = vi.visual;
            depth = 32;
            cmap = XCreateColormap(dpy, root, visual, AllocNone);
        }
#define ATOM(v, n) v = XInternAtom(dpy, n, False)
        ATOM(A_WM_PROTOCOLS, "WM_PROTOCOLS");
        ATOM(A_WM_DELETE, "WM_DELETE_WINDOW");
        ATOM(A_NET_STATE, "_NET_WM_STATE");
        ATOM(A_NET_ABOVE, "_NET_WM_STATE_ABOVE");
        ATOM(A_NET_SKIP_TASKBAR, "_NET_WM_STATE_SKIP_TASKBAR");
        ATOM(A_NET_SKIP_PAGER, "_NET_WM_STATE_SKIP_PAGER");
        ATOM(A_NET_TYPE, "_NET_WM_WINDOW_TYPE");
        ATOM(A_NET_TYPE_DIALOG, "_NET_WM_WINDOW_TYPE_DIALOG");
        ATOM(A_NET_ACTIVE, "_NET_ACTIVE_WINDOW");
        ATOM(A_NET_NAME, "_NET_WM_NAME");
        ATOM(A_UTF8, "UTF8_STRING");
        ATOM(A_MOTIF, "_MOTIF_WM_HINTS");
        ATOM(A_NET_PID, "_NET_WM_PID");
#undef ATOM

        cairo_font_options_t *fo = cairo_font_options_create();
        double dpi = read_xresources(dpy, fo);
        scale = dpi / 96.0;
        pctx = pango_font_map_create_context(pango_cairo_font_map_get_default());
        pango_cairo_context_set_resolution(pctx, dpi);
        pango_cairo_context_set_font_options(pctx, fo);
        cairo_font_options_destroy(fo);
        auto mkfont = [](const std::string &spec, double fallback) {
            PangoFontDescription *f = pango_font_description_from_string(spec.c_str());
            if (pango_font_description_get_size(f) <= 0) pango_font_description_set_size(f, (int)(fallback * PANGO_SCALE));
            return f;
        };
        font_text = mkfont(cfg.font, 11);
        font_code = mkfont(cfg.code_font, 10);
        font_small = pango_font_description_copy(font_text);
        pango_font_description_set_size(font_small, (int)(pango_font_description_get_size(font_text) * 0.8));
        PangoLayout *m = pango_layout_new(pctx);
        pango_layout_set_font_description(m, font_small);
        pango_layout_set_text(m, "Ag", -1);
        int mw, mh;
        pango_layout_get_pixel_size(m, &mw, &mh);
        g_object_unref(m);
        small_h = mh;
        footer_h = std::round(mh + 6 * scale);
        int nb = (int)cfg.close_button + (int)cfg.pin_button;
        pinned = load_pinned(cfg.pinned);
        ob_d = std::round(14 * scale);
        notch_h = nb ? ob_d : 0;
        notch_w = nb * ob_d;
        double sw, sh;
        user_size = cfg.resize_grip && load_size(sw, sh);
        pad = std::round(cfg.window_padding * scale);
        hpad = std::round(cfg.box_padding_x * scale);
        vpad = std::round(cfg.box_padding_y * scale);

        lay = pango_layout_new(pctx);
        pango_layout_set_wrap(lay, PANGO_WRAP_WORD_CHAR);
        modes = s.modes();
        for (size_t i = 0; i < modes.size(); i++)
            if (modes[i] == s.mode) mode_i = i;
        text = initial;
        apply_font();

        int px, py;
        pointer_pos(dpy, px, py);
        if (!near.empty()) px = near.x + near.w / 2, py = near.y + near.h / 2;
        mon = monitor_at(dpy, px, py);
        fit(false);
        win_x = mon.x + (mon.w - W) / 2;
        win_y = mon.y + (mon.h - H) / 2;
        cur_w = W, cur_h = H;

        XSetWindowAttributes wa{};
        wa.background_pixel = argb ? 0 : cfg.bg;
        wa.border_pixel = 0;
        wa.colormap = cmap;
        wa.event_mask = KeyPressMask | ButtonPressMask | ButtonReleaseMask | PointerMotionMask | ExposureMask |
                        StructureNotifyMask | FocusChangeMask;
        win = XCreateWindow(dpy, root, win_x, win_y, W, H, 0, depth, InputOutput, visual,
                            CWBackPixel | CWBorderPixel | CWColormap | CWEventMask, &wa);
        XClassHint ch{(char *)"qocr", (char *)"QOcr"};
        XWMHints wmh{};
        wmh.flags = InputHint | StateHint;
        wmh.input = True;
        wmh.initial_state = NormalState;
        XSetWMProperties(dpy, win, nullptr, nullptr, nullptr, 0, nullptr, &wmh, &ch);
        XStoreName(dpy, win, "qocr");
        XChangeProperty(dpy, win, A_NET_NAME, A_UTF8, 8, PropModeReplace, (const unsigned char *)"qocr", 4);
        XSetWMProtocols(dpy, win, &A_WM_DELETE, 1);
        XChangeProperty(dpy, win, A_NET_TYPE, XA_ATOM, 32, PropModeReplace, (unsigned char *)&A_NET_TYPE_DIALOG, 1);
        Atom st[] = {A_NET_ABOVE, A_NET_SKIP_TASKBAR, A_NET_SKIP_PAGER};
        XChangeProperty(dpy, win, A_NET_STATE, XA_ATOM, 32, PropModeReplace, (unsigned char *)st, 3);
        long motif[5] = {2, 0, 0, 0, 0};  // flags = decorations, decorations = none
        XChangeProperty(dpy, win, A_MOTIF, A_MOTIF, 32, PropModeReplace, (unsigned char *)motif, 5);
        long pid = getpid();
        XChangeProperty(dpy, win, A_NET_PID, XA_CARDINAL, 32, PropModeReplace, (unsigned char *)&pid, 1);
        set_size_hints();

        cur_text = XCreateFontCursor(dpy, XC_xterm);
        cur_arrow = XCreateFontCursor(dpy, XC_left_ptr);
        cur_hand = XCreateFontCursor(dpy, XC_hand2);
        cur_move = XCreateFontCursor(dpy, XC_fleur);
        cur_resize = XCreateFontCursor(dpy, XC_bottom_right_corner);
        XDefineCursor(dpy, win, cur_arrow);

        XSetLocaleModifiers("");
        xim = XOpenIM(dpy, nullptr, nullptr, nullptr);
        if (!xim) {
            XSetLocaleModifiers("@im=none");
            xim = XOpenIM(dpy, nullptr, nullptr, nullptr);
        }
        if (xim)
            xic = XCreateIC(xim, XNInputStyle, XIMPreeditNothing | XIMStatusNothing, XNClientWindow, win,
                            XNFocusWindow, win, nullptr);
        if (xic) {
            long fev = 0;
            XGetICValues(xic, XNFilterEvents, &fev, nullptr);
            XSelectInput(dpy, win, wa.event_mask | fev);
        }
        int sev, serr;
        have_shape = XShapeQueryExtension(dpy, &sev, &serr);
        surf = cairo_xlib_surface_create(dpy, win, visual, W, H);
        apply_shape();
        bindings = build_bindings(cfg);
        XMapRaised(dpy, win);
        return true;
    }

    void loop() {
        while (!done) {
            redraw();
            XFlush(dpy);
            double t = now_ms(), wake = focused ? next_blink : 1e300;
            if (flash_until > t) wake = std::min(wake, flash_until);
            int timeout = wake > 1e299 ? -1 : std::max(0, (int)(wake - t) + 1);
            if (!XPending(dpy)) {
                pollfd fds[2] = {{ConnectionNumber(dpy), POLLIN, 0}, {cancel_fd, POLLIN, 0}};
                poll(fds, cancel_fd >= 0 ? 2 : 1, timeout);
                if (cancel_fd >= 0 && (fds[1].revents & POLLIN)) {
                    char b[64];
                    ssize_t k = read(cancel_fd, b, sizeof b);
                    (void)k;
                    break;
                }
            }
            t = now_ms();
            if (focused && t >= next_blink) {
                blink_on = !blink_on;
                next_blink = t + 530;
                need_redraw = true;
            }
            if (flash_until && t >= flash_until) flash_until = 0, need_redraw = true;
            while (XPending(dpy) && !done) {
                XEvent ev;
                XNextEvent(dpy, &ev);
                if (XFilterEvent(&ev, None)) continue;
                if (menu_win && ev.xany.window == menu_win && ev.type == Expose) {
                    if (ev.xexpose.count == 0) menu_redraw();
                    continue;
                }
                if (menu_open && (ev.type == MotionNotify || ev.type == ButtonPress || ev.type == ButtonRelease)) {
                    menu_pointer(ev);
                    continue;
                }
                if (ev.type == KeyPress) last_time = ev.xkey.time;
                if (ev.type == ButtonPress || ev.type == ButtonRelease) last_time = ev.xbutton.time;
                switch (ev.type) {
                case MapNotify:
                    activate();
                    break;
                case Expose: need_redraw = true; break;
                case ConfigureNotify:
                    if (!moving && !expanded && ev.xconfigure.send_event) win_x = ev.xconfigure.x, win_y = ev.xconfigure.y;
                    break;
                case FocusIn:
                    if (ev.xfocus.mode == NotifyGrab || ev.xfocus.mode == NotifyUngrab) break;
                    focused = true;
                    if (xic) XSetICFocus(xic);
                    blink_on = true, next_blink = now_ms() + 530, need_redraw = true;
                    break;
                case FocusOut:
                    if (ev.xfocus.mode == NotifyGrab || ev.xfocus.mode == NotifyUngrab) break;
                    if (ev.xfocus.detail == NotifyInferior || ev.xfocus.detail == NotifyPointer) break;
                    if (!pinned && focused) done = true;  // only after it had focus
                    focused = false;
                    if (xic) XUnsetICFocus(xic);
                    need_redraw = true;
                    break;
                case KeyPress: on_key(ev.xkey); break;
                case ButtonPress: on_press(ev.xbutton); break;
                case ButtonRelease: on_release(ev.xbutton); break;
                case MotionNotify: on_motion(ev.xmotion); break;
                case ClientMessage:
                    if (ev.xclient.message_type == A_WM_PROTOCOLS && (Atom)ev.xclient.data.l[0] == A_WM_DELETE) done = true;
                    break;
                }
            }
        }
    }

    void teardown() {
        if (!dpy) return;
        menu_close();
        if (menu_surf) cairo_surface_destroy(menu_surf);
        if (menu_win) XDestroyWindow(dpy, menu_win);
        if (lay) g_object_unref(lay);
        if (surf) cairo_surface_destroy(surf);
        if (xic) XDestroyIC(xic);
        if (xim) XCloseIM(xim);
        if (win) XDestroyWindow(dpy, win);
        XCloseDisplay(dpy);
        dpy = nullptr;
    }
};

}  // namespace

PopupResult show_preview(const Config &cfg, Session &s, const std::string &initial, const Rect &near, int cancel_fd) {
    Popup p(cfg, s, cancel_fd);
    if (!p.setup(initial, near)) return POP_FAILED;
    p.loop();
    p.teardown();
    return p.result;
}
