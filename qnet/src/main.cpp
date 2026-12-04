// qnetd: the network monitor window. Stays resident with the window hidden, so showing it is
// instant. Sampling runs only while the window is shown; hidden, it waits in poll() for a command.
#include "common.h"
#include "monitor.h"
#include "net.h"
#include "speedtest.h"
#include "store.h"

#include <X11/Xatom.h>
#include <X11/Xlib.h>
#include <X11/Xresource.h>
#include <X11/Xutil.h>
#include <X11/cursorfont.h>
#include <X11/extensions/Xrandr.h>
#include <X11/extensions/shape.h>
#include <X11/keysym.h>
#include <cairo-xlib.h>
#include <cairo.h>
#include <fontconfig/fontconfig.h>
#include <pango/pangocairo.h>

#include <algorithm>
#include <cerrno>
#include <climits>
#include <clocale>
#include <cmath>
#include <deque>
#include <csignal>
#include <cstdlib>
#include <ctime>
#include <fcntl.h>
#include <poll.h>
#include <string>
#include <sys/inotify.h>
#include <sys/stat.h>
#include <vector>

// ---------------------------------------------------------------- helpers

static double now_ms() {
    timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1e3 + ts.tv_nsec / 1e6;
}

static bool debug() {
    static int d = -1;
    if (d < 0) d = getenv("QNET_DEBUG") && *getenv("QNET_DEBUG") ? 1 : 0;
    return d == 1;
}
#define DBG(...) \
    do { \
        if (debug()) fprintf(stderr, "qnet: " __VA_ARGS__); \
    } while (0)

static Config cfg;
static Monitor mon;
static SpeedTest speed;  // its result stays while qnetd runs; a running test stops when the window hides
static std::vector<SpeedServer> servers;  // built-in + the config's own
static int speed_choice = -1;             // index into servers, -1 = auto (nearest)
static State state;                       // remembered between runs (pin, picked server)

// The server named in the state file (picked in the menu), else in the config: "auto", an exact
// name, or a part of one ("frankfurt").
static void resolve_speed_choice() {
    auto lower = [](std::string s) {
        for (auto &c : s) c = (char)tolower((unsigned char)c);
        return s;
    };
    std::string want = lower(!state.speed_server.empty() ? state.speed_server : cfg.speed_test_server);
    speed_choice = -1;
    if (want.empty() || want == "auto") return;
    for (size_t i = 0; i < servers.size(); i++)
        if (lower(servers[i].name) == want) speed_choice = (int)i;
    for (size_t i = 0; i < servers.size() && speed_choice < 0; i++)
        if (lower(servers[i].name).find(want) != std::string::npos) speed_choice = (int)i;
}

// X / drawing
static Display *dpy;
static int scr;
static Window root, win;
static Visual *visual;
static cairo_surface_t *surf, *back;  // window surface and the back buffer every frame is drawn into
static int back_w = 0, back_h = 0;
static PangoContext *pctx;
static PangoFontDescription *fdesc, *small_font, *big_font;
static Cursor cur_arrow, cur_hand, cur_move;
static Cursor cur_current = 0;

static Atom A_WM_PROTOCOLS, A_WM_DELETE, A_NET_STATE, A_NET_ABOVE, A_NET_SKIP_TASKBAR, A_NET_SKIP_PAGER,
    A_NET_STICKY, A_NET_TYPE, A_NET_TYPE_DIALOG, A_NET_ACTIVE, A_NET_NAME, A_UTF8, A_MOTIF, A_CLIPBOARD, A_TARGETS,
    A_TEXT, A_NET_PID, A_NET_DESKTOP;

static double dpi = 96, scale = 1;
static int W = 520, H = 400;
static int win_x = 0, win_y = 0;
static double pad, gap, hpad, vpad, line_h, small_h, big_h, row_h;
static double notch_h, notch_w;  // tab above the top-right edge holding the overlay buttons (0 = none)
static const double OB_D = 14;   // overlay button size, px at 96 dpi
static bool have_shape = false;
static int shape_kind = ShapeBounding;  // ShapeInput with the alpha visual: drawing is already cut out
// With a compositor running: a 32-bit visual with alpha, so the area outside the window outline is
// transparent and the Shape cut-out only applies to input. XWayland (Hyprland, sway) fills a drawing
// cut-out with black. Without a compositor, alpha has no effect, so Shape cuts out the drawing too.
static bool argb = false;
static int depth = CopyFromParent;
static Colormap cmap = None;

static unsigned long bg_pixel(uint32_t c) { return argb ? 0 : c; }

static bool visible = false, mapped = false, has_focus = false, need_redraw = true;
static bool need_border = false;  // only the window border changed (focus): see redraw_border()
static double show_time = 0;
static bool pinned = true;

// mouse
static bool win_dragging = false, user_pos = false, move_pending = false;
static int drag_root_x, drag_root_y, drag_win_x, drag_win_y;
static int press_btn = 0, hover_btn = 0;
static int hover_row = -1;
static Time last_time = CurrentTime;

// the process list: the selection follows a process (by key) while the list re-sorts
static std::string sel_key;
static int list_first = 0;  // first row shown (scrolled with the wheel)

// "End process?" confirmation, shown in the list's footer
static bool confirm_open = false;
static std::string confirm_key, confirm_name, confirm_text;
static std::vector<int> confirm_pids;

static std::string flash_text;  // a short message in the footer ("Copied ...")
static double flash_until = 0;

// clipboard
static std::string clip_text;

static volatile sig_atomic_t quit_flag = 0;

// ---------------------------------------------------------------- geometry

static double graph_h() { return std::round(34 * scale); }

struct Box {
    double x, y, w, h;
    bool contains(double px, double py) const { return px >= x && py >= y && px < x + w && py < y + h; }
};

static Box head_box() {
    return {pad, notch_h + pad, W - 2 * pad,
            std::round(2 * vpad + big_h + 6 * scale + graph_h() + 8 * scale + small_h + 2 * scale + small_h)};
}
static Box health_box() {
    Box h = head_box();
    return {pad, h.y + h.h + gap, W - 2 * pad, std::round(2 * vpad + small_h + 2 * scale + line_h + 8 * scale + line_h)};
}
static Box speed_box() {
    Box h = health_box();
    if (!cfg.speed_test) return {pad, h.y + h.h, W - 2 * pad, 0};
    return {pad, h.y + h.h + gap, W - 2 * pad, std::round(2 * vpad + small_h + 3 * scale + line_h)};
}
static Box list_box() {
    Box h = speed_box();
    return {pad, h.y + h.h + gap, W - 2 * pad, std::round(2 * vpad + small_h + 4 * scale + cfg.rows * row_h + 6 * scale + small_h)};
}
static int window_height() {
    Box l = list_box();
    return (int)std::ceil(l.y + l.h + pad);
}
static double list_rows_y() { return list_box().y + vpad + small_h + std::round(4 * scale); }
static Box footer_box() {
    Box l = list_box();
    return {l.x + hpad, l.y + l.h - vpad - small_h, l.w - 2 * hpad, small_h};
}

static void compute_metrics() {
    scale = dpi / 96.0;
    PangoLayout *l = pango_layout_new(pctx);
    pango_layout_set_text(l, "Ag8()", -1);
    int w = 0, h = 0;
    pango_layout_set_font_description(l, fdesc);
    pango_layout_get_pixel_size(l, &w, &h);
    line_h = std::max(1, h);
    pango_layout_set_font_description(l, small_font);
    pango_layout_get_pixel_size(l, &w, &h);
    small_h = std::max(1, h);
    pango_layout_set_font_description(l, big_font);
    pango_layout_get_pixel_size(l, &w, &h);
    big_h = std::max(1, h);
    g_object_unref(l);
    pad = std::round(cfg.window_padding * scale);
    gap = std::round(cfg.row_gap * scale);
    hpad = std::round(cfg.box_padding_x * scale);
    vpad = std::round(cfg.box_padding_y * scale);
    row_h = std::round(line_h + 6 * scale);
    int nb = (int)cfg.close_button + (int)cfg.pin_button;
    double d = std::round(OB_D * scale);
    notch_h = nb ? d : 0;
    notch_w = nb * d;
    W = (int)std::round(cfg.width * scale);
}

enum { HIT_NONE, HIT_CLOSE, HIT_PIN, HIT_CONFIRM_YES, HIT_CONFIRM_NO, HIT_SPEED_GO, HIT_SPEED_RESET, HIT_SPEED_SERVER };
static Box overlay_rect(int slot) {
    double d = std::round(OB_D * scale);
    return {W - d - slot * d, 0, d, d};
}
static Box close_rect() { return overlay_rect(0); }
static Box pin_rect() { return overlay_rect(cfg.close_button ? 1 : 0); }

// ---------------------------------------------------------------- text

// Layouts are kept between frames, one per text drawn, in drawing order. A frame mostly draws the
// same strings as the last one, so most calls neither set text nor lay out again.
struct TextSlot {
    PangoLayout *lay = nullptr;
    PangoFontDescription *font = nullptr;
    std::string text;
    int width = -2;
    int w = 0, h = 0;
};
// A deque: text() returns references that must stay valid while later calls add slots.
static std::deque<TextSlot> slots;
static size_t slot_i = 0;

static PangoLayout *measure_lay;  // for text widths outside a frame (hit tests)

static double text_width(PangoFontDescription *f, const std::string &s) {
    if (!measure_lay) measure_lay = pango_layout_new(pctx);
    pango_layout_set_font_description(measure_lay, f);
    pango_layout_set_text(measure_lay, s.data(), (int)s.size());
    int w = 0, h = 0;
    pango_layout_get_pixel_size(measure_lay, &w, &h);
    return w;
}

static void free_slots() {
    if (measure_lay) g_object_unref(measure_lay);
    measure_lay = nullptr;
    for (auto &s : slots)
        if (s.lay) g_object_unref(s.lay);
    slots.clear();
}

// maxw: px to ellipsize at, -1 = no limit.
static TextSlot &text(PangoFontDescription *f, const std::string &s, int maxw = -1) {
    if (slot_i >= slots.size()) slots.emplace_back();
    TextSlot &t = slots[slot_i++];
    bool dirty = false;
    if (!t.lay) {
        t.lay = pango_layout_new(pctx);
        pango_layout_set_single_paragraph_mode(t.lay, TRUE);
        pango_layout_set_ellipsize(t.lay, PANGO_ELLIPSIZE_END);
    }
    if (t.font != f) {
        pango_layout_set_font_description(t.lay, f);
        t.font = f;
        dirty = true;
    }
    maxw = maxw < 0 ? -1 : std::max(1, maxw);
    if (t.width != maxw) {
        pango_layout_set_width(t.lay, maxw < 0 ? -1 : maxw * PANGO_SCALE);
        t.width = maxw;
        dirty = true;
    }
    if (t.text != s) {
        pango_layout_set_text(t.lay, s.data(), (int)s.size());
        t.text = s;
        dirty = true;
    }
    if (dirty) pango_layout_get_pixel_size(t.lay, &t.w, &t.h);
    return t;
}

static void set_color(cairo_t *cr, uint32_t c, double a = 1) {
    cairo_set_source_rgba(cr, ((c >> 16) & 255) / 255.0, ((c >> 8) & 255) / 255.0, (c & 255) / 255.0, a);
}

static void show_text(cairo_t *cr, TextSlot &t, double x, double y, uint32_t col, double alpha = 1) {
    set_color(cr, col, alpha);
    cairo_move_to(cr, std::round(x), std::round(y));
    pango_cairo_show_layout(cr, t.lay);
}

static uint32_t level_color(int level) {
    return level == 0 ? cfg.good : level == 1 ? cfg.warn : level == 2 ? cfg.error : cfg.dim;
}

// ---------------------------------------------------------------- drawing

static void rounded(cairo_t *cr, double x, double y, double w, double h, double r) {
    r = std::min(r, std::min(w, h) / 2);
    if (r <= 0.5) {
        cairo_rectangle(cr, x, y, w, h);
        return;
    }
    cairo_new_sub_path(cr);
    cairo_arc(cr, x + w - r, y + r, r, -M_PI / 2, 0);
    cairo_arc(cr, x + w - r, y + h - r, r, 0, M_PI / 2);
    cairo_arc(cr, x + r, y + h - r, r, M_PI / 2, M_PI);
    cairo_arc(cr, x + r, y + r, r, M_PI, 3 * M_PI / 2);
    cairo_close_path(cr);
}

// Window outline: the main body (rounded by window_radius) plus the notch tab at the top right.
static void window_outline(cairo_t *cr, double inset) {
    double r = std::max(0.0, std::min(cfg.window_radius * scale, std::min((double)W, H - notch_h) / 2) - inset);
    double x0 = inset, x1 = W - inset, y0 = notch_h + inset, yb = H - inset;
    if (notch_h <= 0) {
        rounded(cr, x0, y0, x1 - x0, yb - y0, r);
        return;
    }
    cairo_new_sub_path(cr);
    double nr = std::max(0.0, std::min(cfg.window_radius * scale * 0.75, notch_h / 2) - inset),
           nx = W - notch_w + inset, ny = inset;
    cairo_arc(cr, x0 + r, y0 + r, r, M_PI, 1.5 * M_PI);
    cairo_line_to(cr, nx, y0);
    cairo_arc(cr, nx + nr, ny + nr, nr, M_PI, 1.5 * M_PI);
    cairo_arc(cr, x1 - nr, ny + nr, nr, 1.5 * M_PI, 2 * M_PI);
    cairo_arc(cr, x1 - r, yb - r, r, 0, 0.5 * M_PI);
    cairo_arc(cr, x0 + r, yb - r, r, 0.5 * M_PI, M_PI);
    cairo_close_path(cr);
}

static void ensure_back(int w, int h) {
    if (back && back_w == w && back_h == h) return;
    if (back) cairo_surface_destroy(back);
    back = cairo_surface_create_similar(surf, argb ? CAIRO_CONTENT_COLOR_ALPHA : CAIRO_CONTENT_COLOR, w, h);
    back_w = w, back_h = h;
}

static void field_box(cairo_t *cr, const Box &b) {
    double bw = cfg.border_width > 0 ? std::max(1.0, std::round(cfg.border_width * scale)) : 0;
    rounded(cr, b.x + bw / 2, b.y + bw / 2, b.w - bw, b.h - bw, std::max(0.0, cfg.radius * scale - bw / 2));
    set_color(cr, cfg.field);
    if (bw > 0) {
        cairo_fill_preserve(cr);
        set_color(cr, cfg.border);
        cairo_set_line_width(cr, bw);
        cairo_stroke(cr);
    } else cairo_fill(cr);
}

static void dot(cairo_t *cr, double cx, double cy, double r, uint32_t col) {
    cairo_arc(cr, cx, cy, r, 0, 2 * M_PI);
    set_color(cr, col);
    cairo_fill(cr);
}

static std::string band(int mhz) {
    if (mhz >= 5925) return "6 GHz";
    if (mhz >= 4900) return "5 GHz";
    if (mhz >= 2400 && mhz < 2500) return "2.4 GHz";
    if (mhz > 0) {
        char b[32];
        snprintf(b, sizeof b, "%d MHz", mhz);
        return b;
    }
    return "";
}

static float graph_max() {
    const Snapshot &s = mon.snap();
    float mx = 1000;  // at least 1 KB/s full scale, so an idle link stays flat
    for (float v : s.hist_down) mx = std::max(mx, v);
    for (float v : s.hist_up) mx = std::max(mx, v);
    return mx;
}

static void draw_sparkline(cairo_t *cr, double x, double y, double w, double h) {
    const Snapshot &s = mon.snap();
    size_t n = std::max(s.hist_down.size(), s.hist_up.size());
    float mx = graph_max();
    set_color(cr, cfg.border, 0.6);
    cairo_set_line_width(cr, 1);
    cairo_move_to(cr, x, std::round(y + h) - 0.5);
    cairo_line_to(cr, x + w, std::round(y + h) - 0.5);
    cairo_stroke(cr);
    size_t slots_n = (size_t)std::max(2, cfg.history);
    double step = w / (double)(slots_n - 1);
    auto px = [&](size_t i, size_t count) { return x + w - (double)(count - 1 - i) * step; };
    auto py = [&](float v) { return y + h - (double)v / mx * (h - 1); };
    if (n >= 2) {
        const auto &d = s.hist_down;
        cairo_move_to(cr, px(0, d.size()), y + h);
        for (size_t i = 0; i < d.size(); i++) cairo_line_to(cr, px(i, d.size()), py(d[i]));
        cairo_line_to(cr, px(d.size() - 1, d.size()), y + h);
        cairo_close_path(cr);
        set_color(cr, cfg.download, 0.25);
        cairo_fill(cr);
        for (size_t i = 0; i < d.size(); i++) cairo_line_to(cr, px(i, d.size()), py(d[i]));
        set_color(cr, cfg.download);
        cairo_set_line_width(cr, std::max(1.0, 1.3 * scale));
        cairo_set_line_join(cr, CAIRO_LINE_JOIN_ROUND);
        cairo_stroke(cr);
        const auto &u = s.hist_up;
        for (size_t i = 0; i < u.size(); i++) cairo_line_to(cr, px(i, u.size()), py(u[i]));
        set_color(cr, cfg.upload);
        cairo_set_line_width(cr, std::max(1.0, 1.1 * scale));
        cairo_stroke(cr);
    }
}

static void draw_head(cairo_t *cr) {
    const Snapshot &s = mon.snap();
    Box b = head_box();
    field_box(cr, b);
    double x = b.x + hpad, y = b.y + vpad, iw = b.w - 2 * hpad;
    // rates, big
    std::string dn = "↓ " + (s.have_rate ? fmt_rate(s.down, cfg.bits) : std::string("…"));
    std::string up = "↑ " + (s.have_rate ? fmt_rate(s.up, cfg.bits) : std::string("…"));
    TextSlot &td = text(big_font, dn);
    show_text(cr, td, x, y, cfg.download);
    double ux = x + std::max((double)td.w, std::round(120 * scale)) + std::round(14 * scale);
    TextSlot &tu = text(big_font, up);
    show_text(cr, tu, ux, y, cfg.upload);
    // the graph's full scale and time span, right-aligned on the rates' baseline
    char span[64];
    snprintf(span, sizeof span, "peak %s · %.0f s", fmt_rate(graph_max(), cfg.bits).c_str(),
             cfg.history * cfg.interval / 1000.0);
    TextSlot &tp = text(small_font, span);
    if (x + iw - tp.w > ux + tu.w + 10 * scale)
        show_text(cr, tp, x + iw - tp.w, y + big_h - small_h - std::round(2 * scale), cfg.dim);
    y += big_h + std::round(6 * scale);
    draw_sparkline(cr, x, y, iw, graph_h());
    y += graph_h() + std::round(8 * scale);

    // the link
    std::string l1, l2;
    char buf[256];
    if (!s.connected) l1 = "Not connected";
    else if (s.wireless) {
        const Wifi &w = s.wifi;
        std::string ssid = printable(w.ssid, 64);
        l1 = "Wi-Fi";
        if (!ssid.empty()) l1 += " “" + ssid + "”";
        if (w.freq) l1 += " · " + band(w.freq);
        if (w.signal) {
            snprintf(buf, sizeof buf, " · %d dBm", w.signal);
            l1 += buf;
        }
        if (w.tx_rate > 0) {
            snprintf(buf, sizeof buf, " · %.0f Mb/s", w.tx_rate);
            l1 += buf;
        }
        if (s.retry_pct >= 0) {
            snprintf(buf, sizeof buf, " · %.0f%% resent", s.retry_pct);
            l1 += buf;
        }
        if (!w.ok) l1 = "Wi-Fi (no link details)";
    } else {
        l1 = "Wired";
        if (s.speed) l1 += " · " + std::to_string(s.speed) + " Mb/s";
    }
    if (s.connected) {
        l2 = s.ifname;
        if (!s.ip4.empty()) l2 += " · " + s.ip4;
        if (!s.gw.empty()) l2 += " · gateway " + s.gw;
        if (!s.ip6.empty()) l2 += " · " + s.ip6;
    }
    // signal color: the number that most often explains slow Wi-Fi
    int lvl = !s.connected ? 2 : s.wireless && s.wifi.signal ? (s.wifi.signal <= -82 ? 2 : s.wifi.signal <= -75 ? 1 : 0) : -1;
    double dr = std::round(3 * scale);
    if (lvl >= 0) dot(cr, x + dr, y + small_h / 2, dr, level_color(lvl));
    double tx = lvl >= 0 ? x + 2 * dr + std::round(6 * scale) : x;
    show_text(cr, text(small_font, l1, (int)(x + iw - tx)), tx, y, cfg.fg, 0.9);
    y += small_h + std::round(2 * scale);
    show_text(cr, text(small_font, l2, (int)iw), x, y, cfg.dim);
}

static void draw_check(cairo_t *cr, double x, double y, double w, const char *label, const Check &c) {
    std::string lab = label;
    if (!c.target.empty()) lab += " · " + c.target;
    show_text(cr, text(small_font, lab, (int)w), x, y, cfg.dim);
    y += small_h + std::round(2 * scale);
    double dr = std::round(3.5 * scale);
    dot(cr, x + dr, y + line_h / 2, dr, level_color(c.level));
    double vx = x + 2 * dr + std::round(6 * scale);
    std::string val, det;
    if (c.avg >= 0) {
        val = fmt_ms(c.last >= 0 ? c.last : c.avg);
        char b[64];
        b[0] = 0;
        if (c.jitter >= 0 && c.done) {  // jitter only when it says something
            if (c.jitter >= 5) snprintf(b, sizeof b, "%d%% loss · ±%.0f ms", 100 * c.lost / c.done, c.jitter);
            else snprintf(b, sizeof b, "%d%% loss", 100 * c.lost / c.done);
        } else if (c.lost) snprintf(b, sizeof b, "%d of %d failed", c.lost, c.done);
        det = b;
        if (!c.note.empty()) det = c.note;
    } else if (!c.note.empty()) det = c.note;
    else if (c.target.empty()) det = "—";
    else if (c.done > 0) val = "no reply";
    else det = "…";
    double used = 0;
    if (!val.empty()) {
        TextSlot &t = text(fdesc, val, (int)(x + w - vx));
        show_text(cr, t, vx, y, c.level >= 1 ? level_color(c.level) : cfg.fg);
        used = t.w + std::round(6 * scale);
    }
    if (!det.empty() && x + w - vx - used > 10 * scale)
        show_text(cr, text(small_font, det, (int)(x + w - vx - used)), vx + used, y + std::round((line_h - small_h) * 0.6),
                  cfg.dim);
}

static void draw_health(cairo_t *cr) {
    const Snapshot &s = mon.snap();
    Box b = health_box();
    field_box(cr, b);
    double x = b.x + hpad, y = b.y + vpad, iw = b.w - 2 * hpad;
    double cg = std::round(10 * scale), cw = (iw - 2 * cg) / 3;
    draw_check(cr, x, y, cw, "Router", s.router);
    draw_check(cr, x + cw + cg, y, cw, "Internet", s.internet);
    draw_check(cr, x + 2 * (cw + cg), y, cw, "DNS", s.dns);
    y += small_h + std::round(2 * scale) + line_h + std::round(8 * scale);
    double dr = std::round(4 * scale);
    dot(cr, x + dr, y + line_h / 2, dr, speed.running() ? cfg.dim : level_color(s.hint_level));
    double tx = x + 2 * dr + std::round(7 * scale);
    if (speed.running()) {  // the test fills the link on purpose: no diagnosis meanwhile
        show_text(cr, text(fdesc, "Speed test running: the checks show latency under load", (int)(x + iw - tx)), tx, y, cfg.dim);
        return;
    }
    show_text(cr, text(fdesc, s.hint.empty() ? "Measuring…" : s.hint, (int)(x + iw - tx)), tx, y,
              s.hint_level >= 1 ? level_color(s.hint_level) : cfg.fg);
}

// ---- the speed test box


// Its buttons, right-aligned and centered in the box: Start/Stop, and Reset once there's a result.
static bool speed_has_result() { return speed.phase == SpeedTest::DONE || speed.phase == SpeedTest::FAILED; }
static Box speed_btn(bool reset) {
    Box b = speed_box();
    double bw = std::round(58 * scale), bh = small_h + std::round(6 * scale), sp = std::round(6 * scale);
    double x = b.x + b.w - hpad - bw - (reset ? 0 : (speed_has_result() ? bw + sp : 0));
    return {x, b.y + std::round((b.h - bh) / 2), bw, bh};
}

static std::string speed_summary(const SpeedTest &speed, bool plain) {
    char b[160];
    std::string s;
    if (speed.down >= 0) s += (plain ? "down " : "↓ ") + fmt_rate(speed.down, cfg.bits);
    if (speed.up >= 0) s += std::string(s.empty() ? "" : plain ? ", " : "   ") + (plain ? "up " : "↑ ") + fmt_rate(speed.up, cfg.bits);
    double loaded = std::max(speed.loaded_down_ms, speed.loaded_up_ms);
    if (loaded >= 0) {
        if (speed.idle_ms >= 0) snprintf(b, sizeof b, "ping %s idle, %s loaded", fmt_ms(speed.idle_ms).c_str(), fmt_ms(loaded).c_str());
        else snprintf(b, sizeof b, "ping %s loaded", fmt_ms(loaded).c_str());
        s += std::string(s.empty() ? "" : plain ? "; " : "  ·  ") + b;
    }
    if (speed.stopped) s += " (stopped)";
    return s;
}

static std::string choice_name() { return speed_choice >= 0 ? servers[(size_t)speed_choice].name : "Auto (nearest server)"; }

// The box's first line: the server a result came from, else the one picked.
static std::string speed_label() {
    std::string n = !speed.server.empty() && speed.phase != SpeedTest::IDLE ? speed.server : choice_name();
    return "Speed test · " + n + " ▾";
}

static Box speed_label_box() {
    Box b = speed_box();
    Box go = speed_btn(false);
    double w = go.x - b.x - hpad - std::round(10 * scale);
    return {b.x + hpad - 3, b.y + vpad - 3, std::min(text_width(small_font, speed_label()), w) + 6, small_h + 6};
}

static std::string speed_report(const SpeedTest &t) {
    std::string r = "Speed test (" + (t.server.empty() ? choice_name() : t.server) + "): " +
                    (t.phase == SpeedTest::FAILED ? t.error : speed_summary(t, true)) + "\n";
    if (!t.skipped.empty()) r += "  skipped: " + t.skipped + "\n";
    return r;
}

// Latency under load against idle: how much the link's queues grow when it's full (bufferbloat).
static int bloat_level() {
    double loaded = std::max(speed.loaded_down_ms, speed.loaded_up_ms);
    if (loaded < 0 || speed.idle_ms < 0) return -1;
    double extra = loaded - speed.idle_ms;
    return extra >= 200 ? 2 : extra >= 60 ? 1 : 0;
}

static void draw_speed(cairo_t *cr) {
    if (!cfg.speed_test) return;
    Box b = speed_box();
    field_box(cr, b);
    double x = b.x + hpad, y = b.y + vpad;
    Box go = speed_btn(false);
    double tw = go.x - x - std::round(10 * scale);
    {  // "Speed test · server ▾": click to pick the server
        bool hov = hover_btn == HIT_SPEED_SERVER || press_btn == HIT_SPEED_SERVER;
        show_text(cr, text(small_font, speed_label(), (int)tw), x, y, hov ? cfg.fg : cfg.dim);
    }
    y += small_h + std::round(3 * scale);
    char buf[160];
    switch (speed.phase) {
    case SpeedTest::IDLE:
        snprintf(buf, sizeof buf, "Download, then upload, %d s each", cfg.speed_test_seconds);
        show_text(cr, text(fdesc, buf, (int)tw), x, y, cfg.dim);
        break;
    case SpeedTest::PICK: show_text(cr, text(fdesc, "Finding the nearest server…", (int)tw), x, y, cfg.dim); break;
    case SpeedTest::DOWN:
    case SpeedTest::UP: {
        double dx = x;
        if (speed.phase == SpeedTest::UP && speed.down >= 0) {
            TextSlot &t = text(fdesc, "↓ " + fmt_rate(speed.down, cfg.bits));
            show_text(cr, t, dx, y, cfg.download);
            dx += t.w + std::round(14 * scale);
        }
        bool dn = speed.phase == SpeedTest::DOWN;
        std::string s = std::string(dn ? "↓ " : "↑ ") + (speed.live > 0 ? fmt_rate(speed.live, cfg.bits) : std::string("…")) +
                        (dn ? "  testing download" : "  testing upload");
        show_text(cr, text(fdesc, s, (int)(x + tw - dx)), dx, y, dn ? cfg.download : cfg.upload);
        // progress along the bottom edge of the box
        double ph = std::max(2.0, std::round(2 * scale)), inset = std::round(4 * scale);
        set_color(cr, cfg.border, 0.6);
        cairo_rectangle(cr, b.x + inset, b.y + b.h - ph - inset / 2, b.w - 2 * inset, ph);
        cairo_fill(cr);
        set_color(cr, dn ? cfg.download : cfg.upload);
        cairo_rectangle(cr, b.x + inset, b.y + b.h - ph - inset / 2, (b.w - 2 * inset) * speed.progress, ph);
        cairo_fill(cr);
        break;
    }
    case SpeedTest::DONE: {
        double dx = x;
        if (speed.down >= 0) {
            TextSlot &t = text(fdesc, "↓ " + fmt_rate(speed.down, cfg.bits));
            show_text(cr, t, dx, y, cfg.download);
            dx += t.w + std::round(14 * scale);
        }
        if (speed.up >= 0) {
            TextSlot &t = text(fdesc, "↑ " + fmt_rate(speed.up, cfg.bits));
            show_text(cr, t, dx, y, cfg.upload);
            dx += t.w + std::round(14 * scale);
        }
        double loaded = std::max(speed.loaded_down_ms, speed.loaded_up_ms);
        std::string rest;
        if (loaded >= 0) {
            if (speed.idle_ms >= 0) snprintf(buf, sizeof buf, "ping %s → %s loaded", fmt_ms(speed.idle_ms).c_str(), fmt_ms(loaded).c_str());
            else snprintf(buf, sizeof buf, "ping %s loaded", fmt_ms(loaded).c_str());
            rest = buf;
        }
        if (speed.stopped) rest += rest.empty() ? "stopped" : " (stopped)";
        if (!rest.empty() && x + tw - dx > 20 * scale) {
            int lvl = bloat_level();
            show_text(cr, text(small_font, rest, (int)(x + tw - dx)), dx, y + std::round((line_h - small_h) * 0.6),
                      lvl >= 1 ? level_color(lvl) : cfg.dim);
        }
        break;
    }
    case SpeedTest::FAILED: show_text(cr, text(fdesc, speed.error, (int)tw), x, y, cfg.error); break;
    }
    for (bool reset : {false, true}) {
        if (reset && !speed_has_result()) continue;
        Box c = speed_btn(reset);
        int hit = reset ? HIT_SPEED_RESET : HIT_SPEED_GO;
        bool hov = hover_btn == hit || press_btn == hit;
        rounded(cr, c.x, c.y, c.w, c.h, std::min(cfg.radius * scale, c.h / 2) * 0.7 + 2 * scale);
        bool stop = !reset && speed.running();
        if (stop) set_color(cr, cfg.error, hov ? 0.45 : 0.28);
        else if (!reset) set_color(cr, cfg.download, hov ? 0.45 : 0.28);
        else set_color(cr, cfg.border, hov ? 0.9 : 0.55);
        cairo_fill(cr);
        const char *label = reset ? "Reset" : stop ? "Stop" : speed_has_result() ? "Again" : "Start";
        TextSlot &t = text(small_font, label);
        show_text(cr, t, c.x + (c.w - t.w) / 2, c.y + (c.h - t.h) / 2, stop ? cfg.error : cfg.fg);
    }
}

static const std::vector<ProcRow> &rows() { return mon.snap().procs; }

static int sel_index() {
    const auto &r = rows();
    for (size_t i = 0; i < r.size(); i++)
        if (r[i].key == sel_key) return (int)i;
    return -1;
}

static void clamp_list() {
    int n = (int)rows().size();
    list_first = std::clamp(list_first, 0, std::max(0, n - cfg.rows));
    int si = sel_index();
    if (si >= 0) {
        if (si < list_first) list_first = si;
        if (si >= list_first + cfg.rows) list_first = si - cfg.rows + 1;
    }
}

static std::string footer_text(uint32_t &col) {
    const Snapshot &s = mon.snap();
    col = cfg.dim;
    if (!flash_text.empty() && now_ms() < flash_until) {
        col = cfg.fg;
        return flash_text;
    }
    if (s.mode == CAP_TCP) {
        col = cfg.warn;
        if (s.cap_error == ENOENT) return "TCP only: qnet-cap is not installed next to qnetd";
        if (s.cap_error == EPERM || s.cap_error == EACCES)
            return "TCP only. For UDP/QUIC too: sudo setcap cap_net_raw=ep ~/.local/bin/qnet-cap";
        return std::string("TCP only: capture failed (") + strerror(s.cap_error) + ")";
    }
    if (s.mode == CAP_ALL) {
        if (s.cap_drops) {
            col = cfg.warn;
            return "All traffic · " + std::to_string(s.cap_drops) + " packets missed (busy link)";
        }
        return "All traffic, per process";
    }
    return "";
}

// The footer's "End" and "Cancel" buttons while confirming.
static Box confirm_btn(bool yes) {
    Box f = footer_box();
    double bw = std::round(64 * scale), bh = small_h + std::round(4 * scale), sp = std::round(6 * scale);
    double x = yes ? f.x + f.w - 2 * bw - sp : f.x + f.w - bw;
    return {x, f.y - std::round(2 * scale), bw, bh};
}

static void draw_list(cairo_t *cr) {
    const auto &r = rows();
    Box b = list_box();
    field_box(cr, b);
    double x = b.x + hpad, iw = b.w - 2 * hpad;
    double colw = std::round(84 * scale);  // a rate column
    double up_r = x + iw, dn_r = up_r - colw - std::round(8 * scale);
    double y = b.y + vpad;
    show_text(cr, text(small_font, "Process"), x, y, cfg.dim);
    TextSlot &hd = text(small_font, "↓ down");
    show_text(cr, hd, dn_r - hd.w, y, cfg.dim);
    TextSlot &hu = text(small_font, "↑ up");
    show_text(cr, hu, up_r - hu.w, y, cfg.dim);

    clamp_list();
    double ry = list_rows_y();
    // bars show each process's share of what the link carries
    double mx = std::max(1.0, mon.snap().down + mon.snap().up);
    for (const auto &p : r) mx = std::max(mx, p.down + p.up);
    int si = sel_index();
    if (r.empty()) {
        const Snapshot &s = mon.snap();
        TextSlot &t = text(fdesc, s.have_rate ? "No traffic" : "Measuring…");
        show_text(cr, t, x + (iw - t.w) / 2, ry + (cfg.rows * row_h - line_h) / 2, cfg.dim);
    }
    for (int k = 0; k < cfg.rows; k++) {
        int i = list_first + k;
        if (i >= (int)r.size()) break;
        const ProcRow &p = r[(size_t)i];
        double yy = ry + k * row_h;
        bool sel = i == si, hov = i == hover_row;
        if (sel || hov) {
            rounded(cr, b.x + std::round(4 * scale), yy, b.w - std::round(8 * scale), row_h, std::min(cfg.radius * scale, row_h / 2) * 0.7);
            set_color(cr, sel ? cfg.sel : cfg.border, sel ? 1 : 0.45);
            cairo_fill(cr);
        }
        // a bar under the name: this process's share of the traffic
        double share = (p.down + p.up) / mx, bar_w = std::max(0.0, (dn_r - colw - x - std::round(8 * scale)));
        if (share > 0.005 && !p.other) {
            double bh = std::max(2.0, std::round(2 * scale));
            set_color(cr, cfg.accent, 0.55);
            cairo_rectangle(cr, x, yy + row_h - bh - std::round(1 * scale), std::max(1.0, bar_w * share), bh);
            cairo_fill(cr);
        }
        double ty = yy + std::round((row_h - line_h) / 2);
        std::string name = p.name;
        if (!p.other && p.pids.size() > 1) name += " ×" + std::to_string(p.pids.size());
        if (!p.own && !p.other) name += " (other user)";
        show_text(cr, text(fdesc, name, (int)bar_w), x, ty, p.other ? cfg.dim : cfg.fg);
        TextSlot &d = text(fdesc, fmt_rate(p.down, cfg.bits));
        show_text(cr, d, dn_r - d.w, ty, p.down >= 1 ? cfg.fg : cfg.dim, p.other ? 0.8 : 1);
        TextSlot &u = text(fdesc, fmt_rate(p.up, cfg.bits));
        show_text(cr, u, up_r - u.w, ty, p.up >= 1 ? cfg.fg : cfg.dim, p.other ? 0.8 : 1);
    }

    Box f = footer_box();
    if (confirm_open) {
        show_text(cr, text(small_font, confirm_text, (int)(confirm_btn(true).x - f.x - 8 * scale)), f.x, f.y, cfg.fg);
        for (bool yes : {true, false}) {
            Box c = confirm_btn(yes);
            int hit = yes ? HIT_CONFIRM_YES : HIT_CONFIRM_NO;
            bool hov = hover_btn == hit || press_btn == hit;
            rounded(cr, c.x, c.y, c.w, c.h, std::min(cfg.radius * scale, c.h / 2) * 0.7 + 2 * scale);
            if (yes) set_color(cr, cfg.error, hov ? 0.45 : 0.28);
            else set_color(cr, cfg.border, hov ? 0.9 : 0.55);
            cairo_fill(cr);
            TextSlot &t = text(small_font, yes ? "End" : "Cancel");
            show_text(cr, t, c.x + (c.w - t.w) / 2, c.y + (c.h - t.h) / 2, yes ? cfg.error : cfg.fg);
        }
    } else {
        uint32_t col;
        std::string ft = footer_text(col);
        if (!ft.empty()) show_text(cr, text(small_font, ft, (int)f.w), f.x, f.y, col);
    }
}

static bool expanded = false;
static int ex_l = 0, ex_t = 0;
static int ex_body_x = 0, ex_body_y = 0;

static double prof_draw = 0, prof_tick = 0, prof_t0 = 0;
static double window_border_px() {
    return cfg.window_border > 0 ? std::max(1.0, std::round(cfg.window_border * scale)) : 0;
}

// Window background and border; the border shows keyboard focus.
static void draw_frame(cairo_t *cr) {
    set_color(cr, cfg.bg);
    if (argb) {
        window_outline(cr, 0);
        cairo_fill(cr);
    } else cairo_paint(cr);
    double wb = window_border_px();
    if (wb > 0) {
        window_outline(cr, wb / 2);
        set_color(cr, has_focus ? cfg.border_focused : cfg.border);
        cairo_set_line_width(cr, wb);
        cairo_stroke(cr);
    }
}

static void redraw();

// Focus changes repaint only a ring along the window edge: from the window rectangle in to one
// pixel past the border (window_padding keeps content off it). The clip is not antialiased, so
// each pixel in it is redrawn whole and matches what a full redraw draws there.
static void redraw_border() {
    need_border = false;
    if (!surf || !mapped) return;
    int sw = expanded ? cairo_xlib_surface_get_width(surf) : W, sh = expanded ? cairo_xlib_surface_get_height(surf) : H;
    if (!back || back_w != sw || back_h != sh) return redraw();
    double wb = window_border_px();
    if (wb <= 0) return;
    if (pad < wb + 1) return redraw();  // content reaches into the ring
    for (int pass = 0; pass < 2; pass++) {  // 0: into the back buffer, 1: back buffer -> window
        cairo_t *cr = cairo_create(pass ? surf : back);
        if (expanded) cairo_translate(cr, ex_l, ex_t);
        cairo_set_antialias(cr, CAIRO_ANTIALIAS_NONE);
        cairo_set_fill_rule(cr, CAIRO_FILL_RULE_EVEN_ODD);
        cairo_rectangle(cr, 0, 0, W, H);
        window_outline(cr, wb + 1);
        cairo_clip(cr);
        cairo_set_antialias(cr, CAIRO_ANTIALIAS_DEFAULT);
        cairo_set_fill_rule(cr, CAIRO_FILL_RULE_WINDING);
        if (pass) {
            if (expanded) cairo_translate(cr, -ex_l, -ex_t);
            cairo_set_source_surface(cr, back, 0, 0);
            cairo_set_operator(cr, CAIRO_OPERATOR_SOURCE);
            cairo_paint(cr);
        } else {
            if (argb) {
                cairo_set_operator(cr, CAIRO_OPERATOR_CLEAR);
                cairo_paint(cr);
                cairo_set_operator(cr, CAIRO_OPERATOR_OVER);
            }
            draw_frame(cr);
        }
        cairo_destroy(cr);
    }
    cairo_surface_flush(surf);
}

static int prof_draws = 0, prof_wakes = 0;
static void redraw() {
    if (!surf || !mapped) return;
    prof_draws++;
    double tp = now_ms();
    double t0 = debug() ? now_ms() : 0;
    need_redraw = need_border = false;
    slot_i = 0;
    int sw = expanded ? cairo_xlib_surface_get_width(surf) : W, sh = expanded ? cairo_xlib_surface_get_height(surf) : H;
    ensure_back(sw, sh);
    cairo_t *cr = cairo_create(back);
    if (argb) {
        cairo_set_operator(cr, CAIRO_OPERATOR_CLEAR);
        cairo_paint(cr);
        cairo_set_operator(cr, CAIRO_OPERATOR_OVER);
    }
    if (expanded) cairo_translate(cr, ex_l, ex_t);
    draw_frame(cr);
    draw_head(cr);
    draw_health(cr);
    draw_speed(cr);
    draw_list(cr);

    // overlay buttons: just the icon on the window background; hover changes its color
    if (cfg.close_button) {
        Box c = close_rect();
        bool hov = hover_btn == HIT_CLOSE || press_btn == HIT_CLOSE;
        double ccx = c.x + c.w / 2, ccy = c.y + c.h / 2, ck = c.w * 0.17;
        set_color(cr, hov ? cfg.error : cfg.dim, press_btn == HIT_CLOSE ? 0.7 : 1);
        cairo_set_line_width(cr, std::max(1.0, 1.2 * scale));
        cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND);
        cairo_move_to(cr, ccx - ck, ccy - ck);
        cairo_line_to(cr, ccx + ck, ccy + ck);
        cairo_move_to(cr, ccx + ck, ccy - ck);
        cairo_line_to(cr, ccx - ck, ccy + ck);
        cairo_stroke(cr);
    }
    if (cfg.pin_button) {  // a push pin: upright and filled when pinned, tilted outline when not
        Box c = pin_rect();
        bool hov = hover_btn == HIT_PIN || press_btn == HIT_PIN;
        double ccx = c.x + c.w / 2, ccy = c.y + c.h / 2, u = c.w * 0.085;
        if (pinned) {
            double s = std::round(c.w * 0.72);
            rounded(cr, std::round(ccx - s / 2), std::round(ccy - s / 2), s, s, std::round(3 * scale));
            set_color(cr, cfg.field);
            cairo_fill(cr);
        }
        cairo_save(cr);
        cairo_translate(cr, ccx, ccy + 0.1 * u);
        if (!pinned) cairo_rotate(cr, M_PI / 4);
        static const double P[][2] = {{-1.2, -2.6}, {1.2, -2.6}, {1.2, -2.0}, {0.75, -2.0}, {0.75, -0.7},
                                      {1.7, 0.3},   {-1.7, 0.3}, {-0.75, -0.7}, {-0.75, -2.0}, {-1.2, -2.0}};
        for (size_t i = 0; i < sizeof P / sizeof P[0]; i++) cairo_line_to(cr, P[i][0] * u, P[i][1] * u);
        cairo_close_path(cr);
        cairo_move_to(cr, 0, 0.3 * u);
        cairo_line_to(cr, 0, 2.7 * u);
        cairo_restore(cr);
        uint32_t col = pinned ? cfg.accent : hov ? cfg.fg : cfg.dim;
        set_color(cr, col, press_btn == HIT_PIN ? 0.7 : 1);
        cairo_set_line_width(cr, std::max(1.0, 1.1 * scale));
        cairo_set_line_join(cr, CAIRO_LINE_JOIN_ROUND);
        cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND);
        if (pinned) cairo_fill_preserve(cr);
        cairo_stroke(cr);
    }
    cairo_destroy(cr);

    cr = cairo_create(surf);
    cairo_set_source_surface(cr, back, 0, 0);
    cairo_set_operator(cr, CAIRO_OPERATOR_SOURCE);
    cairo_paint(cr);
    cairo_destroy(cr);
    cairo_surface_flush(surf);
    // Text the last frames drew but this one didn't: free its layouts (rows that went away).
    while (slots.size() > slot_i + 8) {
        if (slots.back().lay) g_object_unref(slots.back().lay);
        slots.pop_back();
    }
    prof_draw += now_ms() - tp;
    if (debug() && now_ms() - t0 > 2) DBG("slow redraw: %.1f ms\n", now_ms() - t0);
}

// ---------------------------------------------------------------- window geometry

static void set_size_hints_to(int x, int y, int w, int h_) {
    XSizeHints *h = XAllocSizeHints();
    if (!h) return;
    h->flags = PPosition | USPosition | PMinSize | PMaxSize;
    h->x = x;
    h->y = y;
    h->min_width = h->max_width = w;
    h->min_height = h->max_height = h_;
    XSetWMNormalHints(dpy, win, h);
    XFree(h);
}

static void set_size_hints() { set_size_hints_to(win_x, win_y, W, H); }

// Cut the window to its outline with the X Shape extension (works without a compositor).
static void apply_shape() {
    if (!have_shape) return;
    if (notch_h <= 0 && cfg.window_radius <= 0) {
        XShapeCombineMask(dpy, win, shape_kind, 0, 0, None, ShapeSet);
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
    window_outline(cr, 0);
    cairo_fill(cr);
    cairo_destroy(cr);
    cairo_surface_flush(ms);
    cairo_surface_destroy(ms);
    XShapeCombineMask(dpy, win, shape_kind, 0, 0, pm, ShapeSet);
    XFreePixmap(dpy, pm);
}

// ---------------------------------------------------------------- clipboard

static void own_clipboard(const std::string &t) {
    if (t.empty()) return;
    clip_text = t;
    XSetSelectionOwner(dpy, A_CLIPBOARD, win, last_time);
}

static void handle_selection_request(XSelectionRequestEvent &e) {
    XSelectionEvent ev{};
    ev.type = SelectionNotify;
    ev.display = e.display;
    ev.requestor = e.requestor;
    ev.selection = e.selection;
    ev.target = e.target;
    ev.time = e.time;
    ev.property = None;
    Atom prop = e.property == None ? e.target : e.property;
    if (e.selection == A_CLIPBOARD && !clip_text.empty()) {
        if (e.target == A_TARGETS) {
            Atom t[] = {A_TARGETS, A_UTF8, XA_STRING, A_TEXT};
            XChangeProperty(dpy, e.requestor, prop, XA_ATOM, 32, PropModeReplace, (unsigned char *)t, 4);
            ev.property = prop;
        } else if (e.target == A_UTF8 || e.target == XA_STRING || e.target == A_TEXT) {
            XChangeProperty(dpy, e.requestor, prop, e.target == XA_STRING ? XA_STRING : A_UTF8, 8, PropModeReplace,
                            (const unsigned char *)clip_text.data(), (int)std::min(clip_text.size(), (size_t)INT_MAX));
            ev.property = prop;
        }
    }
    XSendEvent(dpy, e.requestor, False, 0, (XEvent *)&ev);
}

static void flash(const std::string &t) {
    flash_text = t;
    flash_until = now_ms() + 2500;
    need_redraw = true;
}

static void copy(const std::string &what, const std::string &t) {
    if (t.empty()) return;
    own_clipboard(t);
    flash("Copied " + what);
}

// ---------------------------------------------------------------- show / hide

static void set_wm_state() {
    Atom st[] = {A_NET_ABOVE, A_NET_SKIP_TASKBAR, A_NET_SKIP_PAGER, A_NET_STICKY};
    XChangeProperty(dpy, win, A_NET_STATE, XA_ATOM, 32, PropModeReplace, (unsigned char *)st, 4);
    long desk = 0xFFFFFFFF;
    XChangeProperty(dpy, win, A_NET_DESKTOP, XA_CARDINAL, 32, PropModeReplace, (unsigned char *)&desk, 1);
}

static void monitor_under_pointer(int &mx, int &my, int &mw, int &mh) {
    mx = 0, my = 0, mw = DisplayWidth(dpy, scr), mh = DisplayHeight(dpy, scr);
    Window rr, cr;
    int px = mw / 2, py = mh / 2, wx, wy;
    unsigned mask;
    XQueryPointer(dpy, root, &rr, &cr, &px, &py, &wx, &wy, &mask);
    int n = 0;
    XRRMonitorInfo *mons = XRRGetMonitors(dpy, root, True, &n);
    if (!mons) return;
    int pick = -1;
    for (int i = 0; i < n; i++) {
        if (px >= mons[i].x && px < mons[i].x + mons[i].width && py >= mons[i].y && py < mons[i].y + mons[i].height)
            pick = i;
        if (pick < 0 && mons[i].primary) pick = i;
    }
    if (pick < 0 && n > 0) pick = 0;
    if (pick >= 0) mx = mons[pick].x, my = mons[pick].y, mw = mons[pick].width, mh = mons[pick].height;
    XRRFreeMonitors(mons);
}

static void activate() {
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

static void center_pos() {
    int mx, my, mw, mh;
    monitor_under_pointer(mx, my, mw, mh);
    win_x = mx + (mw - W) / 2;
    win_y = my + std::max(0, (mh - H) / 2);
}

static void show() {
    if (visible) {
        activate();
        return;
    }
    mon.start(cfg, now_ms());
    mon.tick(now_ms());
    H = window_height();
    if (!user_pos) center_pos();
    set_size_hints();
    set_wm_state();
    XMoveResizeWindow(dpy, win, win_x, win_y, W, H);
    if (surf) cairo_xlib_surface_set_size(surf, W, H);
    apply_shape();
    XMapRaised(dpy, win);
    visible = true;
    show_time = now_ms();
    need_redraw = true;
}

static void center_window() {
    user_pos = false;
    if (!visible) return;
    center_pos();
    set_size_hints();
    XMoveWindow(dpy, win, win_x, win_y);
}

static void menu_close();

static void toggle_pin() {
    pinned = !pinned;
    state.pinned = pinned ? 1 : 0;
    save_state(state);
    need_redraw = true;
}

static void close_confirm() {
    confirm_open = false;
    confirm_pids.clear();
    need_redraw = true;
}

static void hide() {
    menu_close();
    if (!visible) return;
    XWithdrawWindow(dpy, win, scr);
    visible = mapped = has_focus = false;
    win_dragging = false;
    press_btn = hover_btn = HIT_NONE;
    hover_row = -1;
    close_confirm();
    sel_key.clear();
    list_first = 0;
    speed.stop();  // a test in progress ends with the window (its partial result stays)
    mon.stop();  // no sampling while hidden
    free_slots();
}

// ---------------------------------------------------------------- ending a process

static bool own_pid(int pid) {
    char path[32];
    snprintf(path, sizeof path, "/proc/%d", pid);
    struct stat st;
    return stat(path, &st) == 0 && st.st_uid == getuid();
}

// The processes to signal for a row: for each pid with traffic, the topmost ancestor with the same
// name (the browser's main process, not each of its helpers), so ending it closes the program.
static std::vector<int> kill_roots(const ProcRow &p) {
    std::vector<int> out;
    for (int pid : p.pids) {
        int top = pid;
        for (int depth = 0; depth < 64; depth++) {
            int pp = proc_ppid(top);
            if (pp <= 1 || !own_pid(pp) || proc_name(pp) != p.name) break;
            top = pp;
        }
        if (std::find(out.begin(), out.end(), top) == out.end()) out.push_back(top);
    }
    return out;
}

static void do_kill() {
    int sent = 0;
    for (int pid : confirm_pids)  // checked again: the pid must still be that program and ours
        if (pid > 1 && own_pid(pid) && proc_name(pid) == confirm_name && kill(pid, SIGTERM) == 0) sent++;
    close_confirm();
    flash(sent ? "Asked " + confirm_name + " to quit (SIGTERM)" : "Could not end " + confirm_name);
}

static void ask_kill() {
    int si = sel_index();
    if (si < 0) return;
    const ProcRow &p = rows()[(size_t)si];
    if (!p.own || p.pids.empty()) return;
    confirm_key = p.key;
    confirm_name = p.name;
    confirm_pids = kill_roots(p);
    if (confirm_pids.empty()) return;
    if (!cfg.confirm_kill) {
        do_kill();
        return;
    }
    char b[200];
    if (confirm_pids.size() == 1) snprintf(b, sizeof b, "End %s (pid %d)?", p.name.c_str(), confirm_pids[0]);
    else snprintf(b, sizeof b, "End %s (%zu processes)?", p.name.c_str(), confirm_pids.size());
    confirm_text = b;
    confirm_open = true;
    need_redraw = true;
}

// ---------------------------------------------------------------- shortcuts

enum Action {
    ACT_HIDE, ACT_COPY_IP, ACT_COPY_IP6, ACT_COPY_GW, ACT_COPY_REPORT, ACT_KILL, ACT_UNITS, ACT_RELOAD, ACT_CENTER,
    ACT_PIN, ACT_SPEED, ACT_SPEED_RESET, ACT_QUIT, ACT_COUNT,
    ACT_SPEED_SERVER  // from the server menu only (arg: server index, -1 = auto)
};

static const struct {
    const char *name, *defaults;
} ACTIONS[ACT_COUNT] = {
    {"hide", "Escape"},
    {"copy_ip", "ctrl+c"},
    {"copy_ipv6", "ctrl+6"},
    {"copy_gateway", "ctrl+g"},
    {"copy_report", "ctrl+shift+c"},
    {"end_process", "Delete"},
    {"units", "ctrl+b"},
    {"reload", "ctrl+shift+r"},
    {"center", "ctrl+shift+0"},
    {"pin", "ctrl+p"},
    {"speed_test", "ctrl+t"},
    {"speed_test_reset", ""},
    {"quit", ""},
};

struct Binding {
    unsigned mods;
    KeySym ks;
    int action;
};
static std::vector<Binding> bindings;
static const unsigned MOD_MASK = ControlMask | ShiftMask | Mod1Mask | Mod4Mask;

static KeySym norm_keysym(KeySym k) {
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
    case XK_KP_Enter: return XK_Return;
    }
    KeySym lo, up;
    XConvertCase(k, &lo, &up);
    return lo;
}

static KeySym parse_keysym(std::string name) {
    KeySym k = XStringToKeysym(name.c_str());
    if (k == NoSymbol && !name.empty()) {  // accept "escape", "return", "f5", "page_up", ...
        std::string c = name;
        for (auto &ch : c) ch = (char)tolower((unsigned char)ch);
        bool up = true;
        for (auto &ch : c) {
            if (up) ch = (char)toupper((unsigned char)ch);
            up = ch == '_';
        }
        k = XStringToKeysym(c.c_str());
        if (k == NoSymbol) {
            for (auto &ch : c) ch = (char)toupper((unsigned char)ch);
            k = XStringToKeysym(c.c_str());
        }
    }
    return k;
}

static std::string trim_sp(const std::string &s) {
    size_t a = s.find_first_not_of(" \t"), b = s.find_last_not_of(" \t");
    return a == std::string::npos ? "" : s.substr(a, b - a + 1);
}

// "ctrl+shift+r, F5" -> bindings for one action. Returns false if any part is invalid.
static bool parse_shortcuts(const std::string &spec, int action, std::vector<Binding> &out) {
    bool ok = true;
    size_t pos = 0;
    while (pos <= spec.size()) {
        size_t comma = spec.find(',', pos);
        if (comma == std::string::npos) comma = spec.size();
        std::string combo = trim_sp(spec.substr(pos, comma - pos));
        pos = comma + 1;
        if (combo.empty()) continue;
        unsigned mods = 0;
        KeySym ks = NoSymbol;
        size_t p = 0;
        while (p <= combo.size()) {
            size_t plus = combo.find('+', p);
            if (plus == p && plus + 1 == combo.size()) plus = std::string::npos;  // "ctrl++" -> key '+'
            if (plus == std::string::npos) plus = combo.size();
            std::string tok = trim_sp(combo.substr(p, plus - p));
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

static void build_bindings() {
    bindings.clear();
    for (int a = 0; a < ACT_COUNT; a++) {
        std::string spec = ACTIONS[a].defaults;
        for (auto &kv : cfg.keys)  // last setting for this action wins
            if (kv.first == ACTIONS[a].name) spec = kv.second;
        if (spec == "none") continue;
        if (!parse_shortcuts(spec, a, bindings)) DBG("bad shortcut in key_%s = %s\n", ACTIONS[a].name, spec.c_str());
    }
    if (debug())
        for (auto &kv : cfg.keys) {
            bool known = false;
            for (auto &d : ACTIONS) known |= kv.first == d.name;
            if (!known) DBG("unknown action key_%s\n", kv.first.c_str());
        }
}

static void reload_config();

static void run_action(int a, int arg = 0) {
    const Snapshot &s = mon.snap();
    switch (a) {
    case ACT_HIDE:
        if (confirm_open) close_confirm();
        else hide();
        break;
    case ACT_COPY_IP: copy(s.ip4.empty() ? s.ip6 : s.ip4, s.ip4.empty() ? s.ip6 : s.ip4); break;
    case ACT_COPY_IP6: copy(s.ip6, s.ip6); break;
    case ACT_COPY_GW: copy("gateway " + s.gw, s.gw); break;
    case ACT_COPY_REPORT: {
        std::string r = mon.report();
        if (speed_has_result()) r += speed_report(speed);
        copy("report", r);
        break;
    }
    case ACT_SPEED:
        if (speed.running()) speed.stop();
        else if (cfg.speed_test && visible) {
            double t = now_ms();
            const Snapshot &sn = mon.snap();
            speed.start(cfg, servers, speed_choice, sn.connected ? sn.ifname : "", sn.internet.avg, t);
            if (speed.running()) mon.set_fast_ping(true, t);
        }
        break;
    case ACT_SPEED_RESET:
        if (!speed.running()) speed.reset();
        break;
    case ACT_SPEED_SERVER:
        if (speed.running() || arg < -1 || arg >= (int)servers.size()) break;
        speed_choice = arg;
        state.speed_server = arg < 0 ? "auto" : servers[(size_t)arg].name;
        save_state(state);
        if (speed_has_result()) speed.reset();  // the result belonged to another server
        break;
    case ACT_KILL: ask_kill(); break;
    case ACT_UNITS:
        cfg.bits = !cfg.bits;
        mon.set_bits(cfg.bits);
        break;
    case ACT_RELOAD: reload_config(); break;
    case ACT_CENTER: center_window(); break;
    case ACT_PIN: toggle_pin(); break;
    case ACT_QUIT: quit_flag = 1; break;
    }
    need_redraw = true;
}

// ---------------------------------------------------------------- context menu
// A small popup (override-redirect window) opened by right-clicking the window.

// The right-click menu's items. The server picker (click the speed test's server name) uses the
// same popup with a list made when it opens.
static const struct {
    const char *label;
    int action;
    bool sep_after;
    bool danger;
} MAIN_MENU[] = {
    {"Close", ACT_HIDE, false, false},
    {"Pinned", ACT_PIN, false, false},
    {"Center", ACT_CENTER, true, false},
    {"Copy local IP", ACT_COPY_IP, false, false},
    {"Copy IPv6 address", ACT_COPY_IP6, false, false},
    {"Copy gateway", ACT_COPY_GW, false, false},
    {"Copy report", ACT_COPY_REPORT, true, false},
    {"End process…", ACT_KILL, true, true},
    {"Start speed test", ACT_SPEED, false, false},
    {"Clear speed test", ACT_SPEED_RESET, true, false},
    {"Rates in bits/s", ACT_UNITS, true, false},
    {"Reload config", ACT_RELOAD, true, false},
    {"Quit qnet", ACT_QUIT, false, true},
};

struct MenuItem {
    std::string label;
    int action, arg;
    bool sep_after, danger;
};
static std::vector<MenuItem> menu_items;  // what the open menu shows

static Window menu_win = 0;
static cairo_surface_t *menu_surf;
static bool menu_open = false, menu_moved = false;
static int menu_x, menu_y, menu_w, menu_h, menu_hover = -1, menu_press = -1, menu_ox, menu_oy;
static double m_item_h, m_sep_h, m_padx, m_pady;
static std::vector<PangoLayout *> menu_lays, menu_hints;  // made when the menu opens

static std::string shortcut_hint(int action) {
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
        else if (key == "Delete") key = "Del";
        return s + key;
    }
    return "";
}

static bool menu_disabled(int i) {
    const Snapshot &s = mon.snap();
    switch (menu_items[i].action) {
    case ACT_COPY_IP: return s.ip4.empty() && s.ip6.empty();
    case ACT_COPY_IP6: return s.ip6.empty();
    case ACT_COPY_GW: return s.gw.empty();
    case ACT_SPEED: return !cfg.speed_test;
    case ACT_SPEED_RESET: return !cfg.speed_test || !speed_has_result();
    case ACT_SPEED_SERVER: return speed.running();
    case ACT_KILL: {
        int si = sel_index();
        return si < 0 || !rows()[(size_t)si].own || rows()[(size_t)si].pids.empty();
    }
    }
    return false;
}

// Pick-one lists (the speed test servers): a check mark in a column left of the names.
static bool menu_radio(int i, bool &on) {
    if (menu_items[i].action != ACT_SPEED_SERVER) return false;
    on = menu_items[i].arg == speed_choice;
    return true;
}
static double menu_radio_w() { return std::round(small_h * 0.8) + std::round(8 * scale); }
static bool menu_has_radio() { return !menu_items.empty() && menu_items[0].action == ACT_SPEED_SERVER; }

static bool menu_checkbox(int i, bool &on) {
    if (menu_items[i].action == ACT_PIN) on = pinned;
    else if (menu_items[i].action == ACT_UNITS) on = cfg.bits;
    else return false;
    return true;
}

static double menu_check_w() { return std::round(small_h * 0.8) + std::round(8 * scale); }

static double menu_item_y(int i) {
    double y = m_pady;
    for (int k = 0; k < i; k++) y += m_item_h + (menu_items[k].sep_after ? m_sep_h : 0);
    return y;
}

static int menu_item_at(int x, int y) {
    if (x < 0 || x >= menu_w) return -1;
    for (int i = 0; i < (int)menu_items.size(); i++) {
        double iy = menu_item_y(i);
        if (y >= iy && y < iy + m_item_h) return i;
    }
    return -1;
}

static void shape_rounded(Window w, int ww, int hh, double r) {
    if (!have_shape) return;
    if (r <= 0.5) {
        XShapeCombineMask(dpy, w, shape_kind, 0, 0, None, ShapeSet);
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
    XShapeCombineMask(dpy, w, shape_kind, 0, 0, pm, ShapeSet);
    XFreePixmap(dpy, pm);
}

static void menu_redraw() {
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
    double inset = std::round(4 * scale);
    for (int i = 0; i < (int)menu_items.size(); i++) {
        double y = menu_item_y(i);
        bool dis = menu_disabled(i), hov = i == menu_hover && !dis;
        if (hov) {
            rounded(cr, inset, y, menu_w - 2 * inset, m_item_h, std::min(r, m_item_h / 2) * 0.7);
            if (menu_items[i].danger) set_color(cr, cfg.error, 0.22);
            else set_color(cr, cfg.sel);
            cairo_fill(cr);
        }
        double ty = y + std::round((m_item_h - small_h) / 2);
        if (dis) set_color(cr, cfg.dim, 0.7);
        else set_color(cr, menu_items[i].danger && hov ? cfg.error : cfg.fg);
        double lx = m_padx + (menu_has_radio() ? menu_radio_w() : 0);
        cairo_move_to(cr, lx, ty);
        pango_cairo_show_layout(cr, menu_lays[i]);
        double hx = menu_w - m_padx;
        bool on = false;
        if (menu_radio(i, on) && on) {  // the check mark of the chosen item
            double s = std::round(small_h * 0.8), bx = m_padx, by = std::round(y + (m_item_h - s) / 2);
            set_color(cr, cfg.accent);
            cairo_set_line_width(cr, std::max(1.2, 1.6 * scale));
            cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND);
            cairo_set_line_join(cr, CAIRO_LINE_JOIN_ROUND);
            cairo_move_to(cr, bx + s * 0.15, by + s * 0.52);
            cairo_line_to(cr, bx + s * 0.40, by + s * 0.78);
            cairo_line_to(cr, bx + s * 0.88, by + s * 0.22);
            cairo_stroke(cr);
            cairo_set_line_width(cr, 1);
        }
        if (menu_checkbox(i, on)) {  // a check box right after the label
            int lw = 0, lh = 0;
            pango_layout_get_pixel_size(menu_lays[i], &lw, &lh);
            double s = std::round(small_h * 0.8), bx = m_padx + lw + std::round(8 * scale),
                   by = std::round(y + (m_item_h - s) / 2);
            rounded(cr, bx + 0.5, by + 0.5, s - 1, s - 1, std::round(2 * scale));
            if (on) {
                set_color(cr, cfg.accent);
                cairo_fill(cr);
                set_color(cr, cfg.field);
                cairo_set_line_width(cr, std::max(1.2, 1.6 * scale));
                cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND);
                cairo_set_line_join(cr, CAIRO_LINE_JOIN_ROUND);
                cairo_move_to(cr, bx + s * 0.25, by + s * 0.52);
                cairo_line_to(cr, bx + s * 0.43, by + s * 0.70);
                cairo_line_to(cr, bx + s * 0.76, by + s * 0.32);
                cairo_stroke(cr);
                cairo_set_line_width(cr, 1);
            } else {
                set_color(cr, cfg.dim);
                cairo_set_line_width(cr, 1);
                cairo_stroke(cr);
            }
        }
        int hw = 0, hh = 0;
        pango_layout_get_pixel_size(menu_hints[i], &hw, &hh);
        if (hw > 0) {
            set_color(cr, cfg.dim, dis ? 0.7 : 1);
            cairo_move_to(cr, hx - hw, ty);
            pango_cairo_show_layout(cr, menu_hints[i]);
        }
        if (menu_items[i].sep_after && i < (int)menu_items.size() - 1) {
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

// While the context menu is open, the window grows (transparently) to cover the menu too.
// Focus-follows-mouse compositors (Hyprland) skip popup menus when looking for the window under the
// pointer, so without this, moving onto the part of the menu outside the body focuses the window
// behind it, and the menu closes. ex_l/ex_t: where the body sits inside the grown window.
static void grow_for_menu() {
    if (!argb || !visible) return;  // without a compositor the Shape cut-out can't be transparent
    Window child;
    int bx, by;
    XTranslateCoordinates(dpy, win, root, 0, 0, &bx, &by, &child);
    int x0 = std::min(bx, menu_x), y0 = std::min(by, menu_y);
    int x1 = std::max(bx + W, menu_x + menu_w), y1 = std::max(by + H, menu_y + menu_h);
    if (x0 == bx && y0 == by && x1 == bx + W && y1 == by + H) return;  // menu fits inside the body
    expanded = true;
    ex_body_x = bx;
    ex_body_y = by;
    ex_l = bx - x0;
    ex_t = by - y0;
    set_size_hints_to(x0, y0, x1 - x0, y1 - y0);
    XMoveResizeWindow(dpy, win, x0, y0, x1 - x0, y1 - y0);
    if (surf) cairo_xlib_surface_set_size(surf, x1 - x0, y1 - y0);
    if (have_shape) XShapeCombineMask(dpy, win, ShapeInput, 0, 0, None, ShapeSet);
    need_redraw = true;
}

static void shrink_after_menu() {
    if (!expanded) return;
    expanded = false;
    ex_l = ex_t = 0;
    win_x = ex_body_x;
    win_y = ex_body_y;
    H = window_height();
    set_size_hints();
    XMoveResizeWindow(dpy, win, win_x, win_y, W, H);
    if (surf) cairo_xlib_surface_set_size(surf, W, H);
    apply_shape();
    need_redraw = true;
}

static void free_menu_layouts() {
    for (PangoLayout *l : menu_lays)
        if (l) g_object_unref(l);
    for (PangoLayout *l : menu_hints)
        if (l) g_object_unref(l);
    menu_lays.clear();
    menu_hints.clear();
}

static void menu_close() {
    if (!menu_open) return;
    menu_open = false;
    XUngrabPointer(dpy, CurrentTime);
    XUnmapWindow(dpy, menu_win);
    menu_hover = menu_press = -1;
    free_menu_layouts();
    shrink_after_menu();
}

// servers: the speed test's server picker instead of the right-click menu.
static void menu_open_at(int rx, int ry, bool servers_menu = false) {
    if (!menu_win) {
        XSetWindowAttributes wa{};
        wa.override_redirect = True;
        wa.save_under = True;
        wa.background_pixel = bg_pixel(cfg.field);
        wa.border_pixel = 0;
        wa.colormap = cmap;
        wa.event_mask = ExposureMask | ButtonPressMask | ButtonReleaseMask | PointerMotionMask | LeaveWindowMask;
        menu_win = XCreateWindow(dpy, root, 0, 0, 10, 10, 0, depth, InputOutput, visual,
                                 CWOverrideRedirect | CWSaveUnder | CWBackPixel | CWBorderPixel | CWColormap | CWEventMask,
                                 &wa);
        Atom popup = XInternAtom(dpy, "_NET_WM_WINDOW_TYPE_POPUP_MENU", False);
        XChangeProperty(dpy, menu_win, A_NET_TYPE, XA_ATOM, 32, PropModeReplace, (unsigned char *)&popup, 1);
        menu_surf = cairo_xlib_surface_create(dpy, menu_win, visual, 10, 10);
    }
    XSetWindowBackground(dpy, menu_win, bg_pixel(cfg.field));

    free_menu_layouts();
    menu_items.clear();
    if (servers_menu) {
        menu_items.push_back({"Auto (nearest server)", ACT_SPEED_SERVER, -1, true, false});
        for (size_t i = 0; i < servers.size(); i++) menu_items.push_back({servers[i].name, ACT_SPEED_SERVER, (int)i, false, false});
    } else
        for (const auto &m : MAIN_MENU) menu_items.push_back({m.label, m.action, 0, m.sep_after, m.danger});
    menu_lays.assign(menu_items.size(), nullptr);
    menu_hints.assign(menu_items.size(), nullptr);
    m_padx = std::round(12 * scale);
    m_pady = std::round(4 * scale);
    m_item_h = std::round(small_h + 2 * 5 * scale);
    m_sep_h = std::round(7 * scale);
    double maxw = 0;
    int si = sel_index();
    for (int i = 0; i < (int)menu_items.size(); i++) {
        std::string label = menu_items[i].label;
        if (menu_items[i].action == ACT_SPEED && speed.running()) label = "Stop speed test";
        if (menu_items[i].action == ACT_KILL && si >= 0 && rows()[(size_t)si].own && !rows()[(size_t)si].pids.empty())
            label = "End " + rows()[(size_t)si].name + "…";
        menu_lays[i] = pango_layout_new(pctx);
        pango_layout_set_font_description(menu_lays[i], small_font);
        pango_layout_set_text(menu_lays[i], label.data(), (int)label.size());
        pango_layout_set_width(menu_lays[i], (int)(260 * scale) * PANGO_SCALE);
        pango_layout_set_ellipsize(menu_lays[i], PANGO_ELLIPSIZE_END);
        menu_hints[i] = pango_layout_new(pctx);
        pango_layout_set_font_description(menu_hints[i], small_font);
        std::string hint = shortcut_hint(menu_items[i].action);
        pango_layout_set_text(menu_hints[i], hint.data(), (int)hint.size());
        int aw = 0, ah = 0, bw = 0, bh = 0;
        pango_layout_get_pixel_size(menu_lays[i], &aw, &ah);
        pango_layout_get_pixel_size(menu_hints[i], &bw, &bh);
        bool on;
        double cb = menu_checkbox(i, on) ? menu_check_w() : menu_radio(i, on) ? menu_radio_w() : 0;
        maxw = std::max(maxw, aw + (bw ? std::round(28 * scale) + bw : 0) + cb);
    }
    menu_w = (int)std::max(std::round(150 * scale), maxw + 2 * m_padx);
    menu_h = (int)std::round(menu_item_y((int)menu_items.size()) + m_pady);

    int mx = 0, my = 0, mw = DisplayWidth(dpy, scr), mh = DisplayHeight(dpy, scr);
    monitor_under_pointer(mx, my, mw, mh);
    menu_x = rx + 1;
    menu_y = ry + 1;
    if (menu_x + menu_w > mx + mw) menu_x = rx - menu_w;
    if (menu_y + menu_h > my + mh) menu_y = ry - menu_h;
    menu_x = std::max(mx, menu_x);
    menu_y = std::max(my, menu_y);
    menu_ox = rx;
    menu_oy = ry;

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

static void menu_activate(int i) {
    bool ok = i >= 0 && i < (int)menu_items.size() && !menu_disabled(i);
    menu_close();
    if (!ok) return;
    run_action(menu_items[i].action, menu_items[i].arg);
    need_redraw = true;
}

static void menu_pointer(XEvent &ev) {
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
        // Click on an item, or press-drag-release from the right-click that opened the menu.
        if (idx >= 0 && (idx == menu_press || (menu_press == -1 && menu_moved))) menu_activate(idx);
        menu_press = -1;
    }
}

static void menu_key(KeySym ks) {
    auto step = [&](int d) {
        for (int k = 0; k < (int)menu_items.size(); k++) {  // skip disabled items
            menu_hover = menu_hover < 0 ? (d > 0 ? 0 : (int)menu_items.size() - 1) : (menu_hover + d + (int)menu_items.size()) % (int)menu_items.size();
            if (!menu_disabled(menu_hover)) break;
        }
        menu_redraw();
    };
    switch (norm_keysym(ks)) {
    case XK_Escape: menu_close(); break;
    case XK_Up: step(-1); break;
    case XK_Down: step(1); break;
    case XK_Return:
    case XK_space:
        if (menu_hover >= 0) menu_activate(menu_hover);
        break;
    }
}

// ---------------------------------------------------------------- input

static void move_selection(int d) {
    const auto &r = rows();
    if (r.empty()) return;
    int si = sel_index();
    int n = (int)r.size();
    if (si < 0) si = d > 0 ? 0 : n - 1;
    else si = std::clamp(si + d, 0, n - 1);
    sel_key = r[(size_t)si].key;
    clamp_list();
    need_redraw = true;
}

static void on_key(XKeyEvent &ev) {
    char buf[64];
    KeySym ks = NoSymbol;
    XLookupString(&ev, buf, sizeof buf - 1, &ks, nullptr);
    if (menu_open) {
        menu_key(ks);
        return;
    }
    unsigned mods = ev.state & MOD_MASK;
    KeySym nk = norm_keysym(ks);
    if (confirm_open && mods == 0) {
        if (nk == XK_Return || nk == XK_y) {
            do_kill();
            return;
        }
        if (nk == XK_Escape || nk == XK_n) {
            close_confirm();
            return;
        }
    }
    // Unshifted key, so "ctrl+shift+0" matches although it arrives as ')'. Only with Shift held, and
    // never for the keypad: there the unshifted symbol is the NumLock-off one (KP_8 -> Up).
    KeySym base = (mods & ShiftMask) && !IsKeypadKey(ks) ? norm_keysym(XLookupKeysym(&ev, 0)) : nk;
    for (auto &b : bindings)
        if (b.ks == base && b.mods == mods && base != nk) {
            run_action(b.action);
            return;
        }
    for (auto &b : bindings)
        if (b.ks == nk && b.mods == mods) {
            run_action(b.action);
            return;
        }
    if (mods) return;
    if (nk == XK_Up) move_selection(-1);
    else if (nk == XK_Down) move_selection(1);
    else if (nk == XK_Page_Up) move_selection(-cfg.rows);
    else if (nk == XK_Page_Down) move_selection(cfg.rows);
    else if (nk == XK_Home) move_selection(-100000);
    else if (nk == XK_End) move_selection(100000);
}

static int row_at(int x, int y) {
    Box b = list_box();
    double ry = list_rows_y();
    if (x < b.x || x >= b.x + b.w || y < ry || y >= ry + cfg.rows * row_h) return -1;
    int i = list_first + (int)((y - ry) / row_h);
    return i < (int)rows().size() ? i : -1;
}

static int hit(int x, int y) {
    auto near = [&](Box r) { return x >= r.x - 3 && x < r.x + r.w + 3 && y >= r.y - 3 && y < r.y + r.h + 3; };
    if (cfg.close_button && near(close_rect())) return HIT_CLOSE;
    if (cfg.pin_button && near(pin_rect())) return HIT_PIN;
    if (confirm_open) {
        if (confirm_btn(true).contains(x, y)) return HIT_CONFIRM_YES;
        if (confirm_btn(false).contains(x, y)) return HIT_CONFIRM_NO;
    }
    if (cfg.speed_test) {
        if (speed_btn(false).contains(x, y)) return HIT_SPEED_GO;
        if (speed_has_result() && speed_btn(true).contains(x, y)) return HIT_SPEED_RESET;
        if (!speed.running() && speed_label_box().contains(x, y)) return HIT_SPEED_SERVER;
    }
    return HIT_NONE;
}

static void set_cursor_shape(Cursor c) {
    if (c == cur_current) return;
    XDefineCursor(dpy, win, c);
    cur_current = c;
}

static void on_button_press(XButtonEvent &e) {
    int h = hit(e.x, e.y);
    if (e.button == Button4 || e.button == Button5) {
        list_first += e.button == Button4 ? -1 : 1;
        int n = (int)rows().size();
        list_first = std::clamp(list_first, 0, std::max(0, n - cfg.rows));
        need_redraw = true;
        return;
    }
    int r = row_at(e.x, e.y);
    if (e.button == Button3) {
        if (r >= 0) sel_key = rows()[(size_t)r].key;
        need_redraw = true;
        if (cfg.context_menu && h != HIT_CLOSE && h != HIT_PIN) {
            if (need_redraw && mapped) redraw();
            menu_open_at(e.x_root, e.y_root);
        }
        return;
    }
    if (e.button != Button1) return;
    if (h != HIT_NONE) {
        press_btn = h;
        need_redraw = true;
        return;
    }
    if (r >= 0) {
        sel_key = rows()[(size_t)r].key;
        need_redraw = true;
        return;
    }
    // background: start moving the window
    Window child;
    XTranslateCoordinates(dpy, win, root, 0, 0, &drag_win_x, &drag_win_y, &child);
    drag_root_x = e.x_root;
    drag_root_y = e.y_root;
    win_dragging = true;
    set_cursor_shape(cur_move);
}

static void on_motion(XMotionEvent &e) {
    if (win_dragging) {  // applied once per event batch, see main loop
        win_x = drag_win_x + (e.x_root - drag_root_x);
        win_y = drag_win_y + (e.y_root - drag_root_y);
        move_pending = true;
        return;
    }
    int h = hit(e.x, e.y), r = row_at(e.x, e.y);
    if (h != hover_btn || r != hover_row) {
        hover_btn = h;
        hover_row = r;
        need_redraw = true;
    }
    set_cursor_shape(h != HIT_NONE || r >= 0 ? cur_hand : cur_arrow);
}

static void on_button_release(XButtonEvent &e) {
    if (e.button != Button1) return;
    if (win_dragging) {
        win_dragging = false;
        if (win_x != drag_win_x || win_y != drag_win_y) user_pos = true;
        set_cursor_shape(cur_arrow);
        return;
    }
    if (press_btn != HIT_NONE) {
        int b = press_btn, h = hit(e.x, e.y);
        press_btn = HIT_NONE;
        need_redraw = true;
        if (b != h) return;
        if (b == HIT_CLOSE) hide();
        else if (b == HIT_PIN) toggle_pin();
        else if (b == HIT_CONFIRM_YES) do_kill();
        else if (b == HIT_CONFIRM_NO) close_confirm();
        else if (b == HIT_SPEED_GO) run_action(ACT_SPEED);
        else if (b == HIT_SPEED_RESET) run_action(ACT_SPEED_RESET);
        else if (b == HIT_SPEED_SERVER) menu_open_at(e.x_root, e.y_root, true);
    }
}

// ---------------------------------------------------------------- setup

static int x_error(Display *, XErrorEvent *e) {
    DBG("X error %d req %d.%d res 0x%lx\n", e->error_code, e->request_code, e->minor_code, e->resourceid);
    return 0;
}

static int x_io_error(Display *) {
    DBG("exit: X connection lost\n");
    mon.stop();
    _exit(0);
}

static volatile sig_atomic_t last_signal = 0;
static void on_signal(int sig) {
    last_signal = sig;
    quit_flag = 1;
}

static void read_xresources(cairo_font_options_t *fo) {
    char *rm = XResourceManagerString(dpy);
    if (!rm) return;
    XrmInitialize();
    XrmDatabase db = XrmGetStringDatabase(rm);
    if (!db) return;
    char *type;
    XrmValue v;
    if (XrmGetResource(db, "Xft.dpi", "Xft.Dpi", &type, &v) && v.addr) {
        double d = atof(v.addr);
        if (d > 30 && d < 1000) dpi = d;
    }
    if (XrmGetResource(db, "Xft.antialias", "Xft.Antialias", &type, &v) && v.addr)
        cairo_font_options_set_antialias(fo, atoi(v.addr) ? CAIRO_ANTIALIAS_GRAY : CAIRO_ANTIALIAS_NONE);
    if (XrmGetResource(db, "Xft.rgba", "Xft.Rgba", &type, &v) && v.addr) {
        std::string s = v.addr;
        if (s == "rgb" || s == "bgr" || s == "vrgb" || s == "vbgr") {
            cairo_font_options_set_antialias(fo, CAIRO_ANTIALIAS_SUBPIXEL);
            cairo_font_options_set_subpixel_order(fo, s == "rgb"    ? CAIRO_SUBPIXEL_ORDER_RGB
                                                      : s == "bgr"  ? CAIRO_SUBPIXEL_ORDER_BGR
                                                      : s == "vrgb" ? CAIRO_SUBPIXEL_ORDER_VRGB
                                                                    : CAIRO_SUBPIXEL_ORDER_VBGR);
        }
    }
    if (XrmGetResource(db, "Xft.hintstyle", "Xft.Hintstyle", &type, &v) && v.addr) {
        std::string s = v.addr;
        cairo_font_options_set_hint_style(fo, s == "hintnone"     ? CAIRO_HINT_STYLE_NONE
                                              : s == "hintslight" ? CAIRO_HINT_STYLE_SLIGHT
                                              : s == "hintmedium" ? CAIRO_HINT_STYLE_MEDIUM
                                              : s == "hintfull"   ? CAIRO_HINT_STYLE_FULL
                                                                  : CAIRO_HINT_STYLE_DEFAULT);
    }
    XrmDestroyDatabase(db);
}

static void setup_fonts() {
    for (PangoFontDescription **f : {&fdesc, &small_font, &big_font})
        if (*f) pango_font_description_free(*f), *f = nullptr;
    fdesc = pango_font_description_from_string(cfg.font.c_str());
    if (pango_font_description_get_size(fdesc) <= 0) pango_font_description_set_size(fdesc, 10 * PANGO_SCALE);
    int sz = pango_font_description_get_size(fdesc);
    small_font = pango_font_description_copy(fdesc);
    pango_font_description_set_size(small_font, std::max(PANGO_SCALE, (int)(sz * 0.88)));
    big_font = pango_font_description_copy(fdesc);
    pango_font_description_set_size(big_font, (int)(sz * 1.5));
    pango_font_description_set_weight(big_font, PANGO_WEIGHT_SEMIBOLD);
    free_slots();
    compute_metrics();
}

static void setup_x() {
    dpy = XOpenDisplay(nullptr);
    if (!dpy) {
        fprintf(stderr, "qnetd: cannot open display\n");
        exit(1);
    }
    XSetErrorHandler(x_error);
    XSetIOErrorHandler(x_io_error);
    fcntl(ConnectionNumber(dpy), F_SETFD, FD_CLOEXEC);  // not for the capture helper
    scr = DefaultScreen(dpy);
    root = RootWindow(dpy, scr);
    visual = DefaultVisual(dpy, scr);
    cmap = DefaultColormap(dpy, scr);
    XVisualInfo vi;
    char cm_name[32];
    snprintf(cm_name, sizeof cm_name, "_NET_WM_CM_S%d", scr);
    bool compositor = XGetSelectionOwner(dpy, XInternAtom(dpy, cm_name, False)) != None;
    if (compositor && XMatchVisualInfo(dpy, scr, 32, TrueColor, &vi)) {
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
    ATOM(A_NET_STICKY, "_NET_WM_STATE_STICKY");
    ATOM(A_NET_TYPE, "_NET_WM_WINDOW_TYPE");
    ATOM(A_NET_TYPE_DIALOG, "_NET_WM_WINDOW_TYPE_DIALOG");
    ATOM(A_NET_ACTIVE, "_NET_ACTIVE_WINDOW");
    ATOM(A_NET_NAME, "_NET_WM_NAME");
    ATOM(A_UTF8, "UTF8_STRING");
    ATOM(A_MOTIF, "_MOTIF_WM_HINTS");
    ATOM(A_CLIPBOARD, "CLIPBOARD");
    ATOM(A_TARGETS, "TARGETS");
    ATOM(A_TEXT, "TEXT");
    ATOM(A_NET_PID, "_NET_WM_PID");
    ATOM(A_NET_DESKTOP, "_NET_WM_DESKTOP");
#undef ATOM

    cairo_font_options_t *fo = cairo_font_options_create();
    read_xresources(fo);
    PangoFontMap *fm = pango_cairo_font_map_get_default();
    pctx = pango_font_map_create_context(fm);
    pango_cairo_context_set_resolution(pctx, dpi);
    pango_cairo_context_set_font_options(pctx, fo);
    cairo_font_options_destroy(fo);
    setup_fonts();
    H = window_height();

    XSetWindowAttributes wa{};
    wa.background_pixel = bg_pixel(cfg.bg);
    wa.border_pixel = 0;
    wa.colormap = cmap;
    wa.event_mask = KeyPressMask | ButtonPressMask | ButtonReleaseMask | PointerMotionMask | ExposureMask |
                    StructureNotifyMask | FocusChangeMask | LeaveWindowMask;
    win = XCreateWindow(dpy, root, 0, 0, W, H, 0, depth, InputOutput, visual,
                        CWBackPixel | CWBorderPixel | CWColormap | CWEventMask, &wa);

    XClassHint ch{(char *)"qnet", (char *)"QNet"};
    XWMHints wmh{};
    wmh.flags = InputHint | StateHint;
    wmh.input = True;
    wmh.initial_state = NormalState;
    XSetWMProperties(dpy, win, nullptr, nullptr, nullptr, 0, nullptr, &wmh, &ch);
    XStoreName(dpy, win, "qnet");
    XChangeProperty(dpy, win, A_NET_NAME, A_UTF8, 8, PropModeReplace, (const unsigned char *)"qnet", 4);
    XSetWMProtocols(dpy, win, &A_WM_DELETE, 1);
    XChangeProperty(dpy, win, A_NET_TYPE, XA_ATOM, 32, PropModeReplace, (unsigned char *)&A_NET_TYPE_DIALOG, 1);
    long motif[5] = {2, 0, 0, 0, 0};  // flags = decorations, decorations = none
    XChangeProperty(dpy, win, A_MOTIF, A_MOTIF, 32, PropModeReplace, (unsigned char *)motif, 5);
    long pid = getpid();
    XChangeProperty(dpy, win, A_NET_PID, XA_CARDINAL, 32, PropModeReplace, (unsigned char *)&pid, 1);

    cur_arrow = XCreateFontCursor(dpy, XC_left_ptr);
    cur_hand = XCreateFontCursor(dpy, XC_hand2);
    cur_move = XCreateFontCursor(dpy, XC_fleur);
    set_cursor_shape(cur_arrow);

    int sev, serr;
    have_shape = XShapeQueryExtension(dpy, &sev, &serr);
    if (argb) shape_kind = ShapeInput;
    surf = cairo_xlib_surface_create(dpy, win, visual, W, H);
}

// omarchy_theme: watch the folder holding the current Omarchy theme. `omarchy theme set` replaces
// its "theme" folder and rewrites "theme.name", so either one means new colors.
// On a fresh install that folder may not exist yet. Then the closest existing parent is watched
// for the next folder down, and the watch moves down as each one appears.
static int theme_fd = -1, theme_wd = -1;
static std::string theme_wait;
static double theme_reload_at = 0;

static void watch_theme() {
    if (theme_wd >= 0) inotify_rm_watch(theme_fd, theme_wd);
    theme_wd = -1;
    if (!cfg.omarchy_theme) return;
    if (theme_fd < 0) theme_fd = inotify_init1(IN_NONBLOCK | IN_CLOEXEC);
    if (theme_fd < 0) return;
    std::string dir = omarchy_current_dir();
    theme_wait.clear();
    while (dir.size() > 1) {
        theme_wd = inotify_add_watch(theme_fd, dir.c_str(), IN_MOVED_TO | IN_CREATE | IN_CLOSE_WRITE | IN_ONLYDIR);
        if (theme_wd >= 0) return;
        size_t slash = dir.rfind('/');
        if (slash == std::string::npos) return;
        theme_wait = dir.substr(slash + 1);
        dir = slash ? dir.substr(0, slash) : "/";
    }
}

static void read_theme_events() {
    alignas(inotify_event) char buf[4096];
    ssize_t n;
    bool rewatch = false;
    while ((n = read(theme_fd, buf, sizeof buf)) > 0)
        for (char *p = buf; p + sizeof(inotify_event) <= buf + n;) {
            auto *e = (inotify_event *)p;
            if (p + sizeof(inotify_event) + e->len > buf + n) break;
            std::string name = e->len ? std::string(e->name, strnlen(e->name, e->len)) : "";
            if (e->wd == theme_wd) {
                if (!theme_wait.empty()) rewatch |= name == theme_wait;
                else if (name == "theme" || name == "theme.name") theme_reload_at = now_ms() + 200;  // let it settle
            }
            p += sizeof(inotify_event) + e->len;
        }
    if (rewatch) {
        watch_theme();
        theme_reload_at = now_ms() + 200;
    }
}

static void reload_theme_colors() {
    Config c = load_config();
    cfg.bg = c.bg, cfg.field = c.field, cfg.border = c.border, cfg.fg = c.fg, cfg.dim = c.dim;
    cfg.accent = c.accent, cfg.download = c.download, cfg.upload = c.upload, cfg.sel = c.sel, cfg.good = c.good, cfg.warn = c.warn;
    cfg.error = c.error, cfg.border_focused = c.border_focused;
    XSetWindowBackground(dpy, win, bg_pixel(cfg.bg));
    need_redraw = true;
    if (menu_open) menu_redraw();
}

static void reload_config() {
    menu_close();
    int cx = win_x + W / 2;
    bool bits = cfg.bits;
    Config old = cfg;
    cfg = load_config();
    if (cfg.bits == old.bits) cfg.bits = bits;  // keep a units toggle unless the config changed it
    servers = speed_servers(cfg);
    resolve_speed_choice();
    build_bindings();
    setup_fonts();
    XSetWindowBackground(dpy, win, bg_pixel(cfg.bg));
    H = window_height();
    if (visible) {
        win_x = cx - W / 2;
        set_size_hints();
        XMoveResizeWindow(dpy, win, win_x, win_y, W, H);
        // probes read the config when they start
        mon.stop();
        mon.start(cfg, now_ms());
    }
    if (surf) cairo_xlib_surface_set_size(surf, W, H);
    apply_shape();
    need_redraw = true;
    watch_theme();
    flash("Config reloaded");
}

// Free everything at exit, so leak checkers only see what the libraries keep for themselves.
static void cleanup() {
    menu_close();
    free_menu_layouts();
    mon.stop();
    free_slots();
    for (PangoFontDescription **f : {&fdesc, &small_font, &big_font})
        if (*f) pango_font_description_free(*f), *f = nullptr;
    if (pctx) g_object_unref(pctx);
    pctx = nullptr;
    pango_cairo_font_map_set_default(nullptr);  // drops the font map and the fonts it caches
    // The X display's cairo device outlives its surfaces in glyph caches; finish it explicitly.
    cairo_device_t *dev = surf ? cairo_device_reference(cairo_surface_get_device(surf)) : nullptr;
    if (back) cairo_surface_destroy(back);
    if (surf) cairo_surface_destroy(surf);
    if (menu_surf) cairo_surface_destroy(menu_surf);
    back = surf = menu_surf = nullptr;
    // cairo keeps the display's device and recently used fonts (with their X glyph caches) after
    // their last user. Finish the device (closes its fonts), drop the font caches, then the device.
    cairo_debug_reset_static_data();
    if (dev) {
        cairo_device_finish(dev);
        cairo_device_destroy(dev);
    }
    cairo_debug_reset_static_data();
    if (theme_fd >= 0) close(theme_fd);
    for (Cursor c : {cur_arrow, cur_hand, cur_move}) XFreeCursor(dpy, c);
    if (menu_win) XDestroyWindow(dpy, menu_win);
    XDestroyWindow(dpy, win);
    if (argb) XFreeColormap(dpy, cmap);
    XCloseDisplay(dpy);
    FcFini();
}

static void handle_command(const char *c) {
    DBG("command %s (visible %d focus %d)\n", c, visible, has_focus);
    if (!strcmp(c, "show")) show();
    else if (!strcmp(c, "hide")) hide();
    else if (!strcmp(c, "toggle")) {
        if (visible && has_focus) hide();
        else show();
    } else if (!strcmp(c, "quit")) quit_flag = 1;
    else if (!strcmp(c, "reload")) reload_config();
}

// qnetd --report [seconds]: sample without a window and print the report (handy over ssh, and
// for checking what qnet sees).
// With speed_test: measure for 2 s, then run the speed test and add its result.
static int run_report(double seconds, bool speed_test) {
    Monitor m;
    SpeedTest st;
    double t0 = now_ms(), end = t0 + (speed_test ? 2000 : seconds * 1000);
    bool testing = false;
    m.start(cfg, t0);
    std::vector<double> rtts;
    while (!quit_flag) {
        double t = now_ms();
        if (t >= end && speed_test && !testing) {
            const Snapshot &sn = m.snap();
            st.start(cfg, servers, speed_choice, sn.connected ? sn.ifname : "", sn.internet.avg, t);
            m.set_fast_ping(true, t);
            testing = true;
            fprintf(stderr, "Speed test (%s), %d s each way...\n", choice_name().c_str(), cfg.speed_test_seconds);
        }
        if (t >= end && !st.running()) break;
        m.tick(t);
        if (st.running()) {
            m.take_inet_rtts(rtts);
            st.tick(t, rtts);
        }
        std::vector<pollfd> fds;
        m.add_fds(fds);
        double due = std::min(m.next_due(), st.running() ? st.next_due() : end);
        int timeout = std::max(0, (int)(due - now_ms()) + 1);
        int n = poll(fds.data(), fds.size(), timeout);
        if (n > 0) m.handle(fds, 0, now_ms());
    }
    if (quit_flag) st.stop();
    std::string r = m.report();
    m.stop();
    if (speed_test) {
        r += speed_report(st);
    }
    fwrite(r.data(), 1, r.size(), stdout);
    return 0;
}

int main(int argc, char **argv) {
    bool start_show = false;
    double report_s = -1;
    bool speed_cli = false;
    for (int i = 1; i < argc; i++) {
        std::string a = argv[i];
        if (a == "--show") start_show = true;
        else if (a == "--speed-test") speed_cli = true;
        else if (a == "--report") {
            report_s = 3;
            if (i + 1 < argc && argv[i + 1][0] >= '0' && argv[i + 1][0] <= '9')
                report_s = std::clamp(atof(argv[++i]), 1.0, 600.0);
        } else if (a == "-h" || a == "--help") {
            puts("usage: qnetd [--show | --report [seconds] | --speed-test]\n"
                 "The qnet background process. Use the `qnet` command to show/hide it.\n"
                 "  --report      sample for a few seconds (default 3) without a window and print a report\n"
                 "  --speed-test  the report, plus a speed test (download, then upload)");
            return 0;
        }
    }

    setlocale(LC_ALL, "");
    signal(SIGPIPE, SIG_IGN);
    struct sigaction sa {};
    sa.sa_handler = on_signal;
    sigaction(SIGTERM, &sa, nullptr);
    sigaction(SIGINT, &sa, nullptr);
    sigaction(SIGHUP, &sa, nullptr);
    cfg = load_config();
    state = load_state();
    servers = speed_servers(cfg);
    resolve_speed_choice();
    if (report_s > 0 || speed_cli) return run_report(report_s, speed_cli);

    // One daemon per user. If one is already running, hand the command over.
    int sock = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    sockaddr_un addr;
    socklen_t alen = qn_sock_addr(&addr);
    if (sock < 0 || bind(sock, (sockaddr *)&addr, alen) != 0) {
        if (start_show) {
            int c = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
            if (c >= 0) {
                sendto(c, "show", 4, 0, (sockaddr *)&addr, alen);
                close(c);
            }
        }
        return 0;
    }

    build_bindings();
    int sp = state.pinned;
    pinned = sp >= 0 ? sp == 1 : cfg.pinned;
    setup_x();
    watch_theme();
    if (start_show) handle_command("show");
    XFlush(dpy);

    int xfd = ConnectionNumber(dpy);
    std::vector<pollfd> fds;
    while (!quit_flag) {
        while (XPending(dpy)) {
            XEvent ev;
            XNextEvent(dpy, &ev);
            if (menu_win && ev.xany.window == menu_win && ev.type == Expose) {
                if (ev.xexpose.count == 0) menu_redraw();
                continue;
            }
            if (menu_open && (ev.type == MotionNotify || ev.type == ButtonPress || ev.type == ButtonRelease)) {
                menu_pointer(ev);
                continue;
            }
            switch (ev.type) {
            case Expose:
                if (ev.xexpose.count == 0) need_redraw = true;
                break;
            case MapNotify:
                mapped = true;
                need_redraw = true;
                if (visible) activate();
                break;
            case UnmapNotify: mapped = false; break;
            case ConfigureNotify:
                if (ev.xconfigure.width != W || ev.xconfigure.height != H) need_redraw = true;
                break;
            case FocusIn:
                if (ev.xfocus.mode == NotifyGrab || ev.xfocus.mode == NotifyUngrab) break;
                if (!has_focus) need_border = true;
                has_focus = true;
                break;
            case FocusOut:
                if (ev.xfocus.mode == NotifyGrab || ev.xfocus.detail == NotifyInferior ||
                    ev.xfocus.detail == NotifyPointer)
                    break;
                if (has_focus) need_border = true;
                has_focus = false;
                menu_close();
                if (!pinned && visible && now_ms() - show_time > 250) hide();
                break;
            case KeyPress:
                last_time = ev.xkey.time;
                on_key(ev.xkey);
                break;
            case ButtonPress:
                last_time = ev.xbutton.time;
                on_button_press(ev.xbutton);
                break;
            case ButtonRelease:
                last_time = ev.xbutton.time;
                on_button_release(ev.xbutton);
                break;
            case MotionNotify: on_motion(ev.xmotion); break;
            case LeaveNotify:
                if (hover_btn != HIT_NONE || hover_row >= 0) {
                    hover_btn = HIT_NONE;
                    hover_row = -1;
                    need_redraw = true;
                }
                break;
            case ClientMessage:
                if (ev.xclient.message_type == A_WM_PROTOCOLS && (Atom)ev.xclient.data.l[0] == A_WM_DELETE) hide();
                break;
            case SelectionRequest: handle_selection_request(ev.xselectionrequest); break;
            case SelectionClear:
                if (ev.xselectionclear.selection == A_CLIPBOARD) clip_text.clear();
                break;
            case MappingNotify: XRefreshKeyboardMapping(&ev.xmapping); break;
            }
        }

        if (move_pending) {
            move_pending = false;
            set_size_hints();
            XMoveWindow(dpy, win, win_x, win_y);
        }
        double t = now_ms();
        if (visible) {
            double t1 = debug() ? now_ms() : 0;
            mon.tick(t);
            if (speed.running()) {
                static std::vector<double> rtts;  // reused
                mon.take_inet_rtts(rtts);
                speed.tick(t, rtts);
            }
            if (!speed.running()) mon.set_fast_ping(false, t);  // finished, stopped or failed
            if (speed.take_changed()) need_redraw = true;
            prof_tick += now_ms() - t1;
            prof_wakes++;
            if (debug() && t - prof_t0 > 10000) {
                DBG("10s: ticks %.0f ms, draws %d = %.0f ms, wakeups %d\n", prof_tick, prof_draws, prof_draw, prof_wakes);
                prof_t0 = t, prof_tick = prof_draw = 0, prof_draws = prof_wakes = 0;
            }
            if (mon.take_changed()) {
                need_redraw = true;
                // the process under the pointer moves when the list re-sorts
                if (confirm_open && sel_index() < 0) close_confirm();
            }
        }
        if (flash_until > 0 && t >= flash_until) {
            flash_until = 0;
            flash_text.clear();
            need_redraw = true;
        }
        if (theme_reload_at > 0 && t >= theme_reload_at) {
            theme_reload_at = 0;
            reload_theme_colors();
        }
        if (need_redraw && visible && mapped) redraw();
        else if (need_border && visible && mapped) redraw_border();
        XFlush(dpy);
        // Round trips above can read events into Xlib's queue; the socket is then quiet, so poll()
        // would sleep on them. Handle them first.
        if (XEventsQueued(dpy, QueuedAlready) > 0) continue;

        int timeout = -1;
        auto until = [&](double at) {
            int ms = std::max(0, (int)(at - t) + 1);
            timeout = timeout < 0 ? ms : std::min(timeout, ms);
        };
        if (visible && mon.running()) until(mon.next_due());
        if (speed.running()) until(speed.next_due());
        if (flash_until > 0) until(flash_until);
        if (theme_reload_at > 0) until(theme_reload_at);

        fds.clear();
        fds.push_back({xfd, POLLIN, 0});
        fds.push_back({sock, POLLIN, 0});
        if (theme_fd >= 0) fds.push_back({theme_fd, POLLIN, 0});
        size_t mon_first = fds.size();
        if (visible) mon.add_fds(fds);
        int n = poll(fds.data(), fds.size(), timeout);
        if (n < 0 && errno != EINTR) {
            DBG("exit: poll: %s\n", strerror(errno));
            break;
        }
        if (n <= 0) continue;
        if (theme_fd >= 0 && (fds[2].revents & POLLIN)) read_theme_events();
        if (visible) mon.handle(fds, mon_first, now_ms());
        if (fds[1].revents & POLLIN) {
            char buf[64];
            ssize_t k;
            while ((k = recv(sock, buf, sizeof buf - 1, 0)) > 0) {
                buf[k] = 0;
                handle_command(buf);
            }
        }
    }

    DBG("exit: quit (signal %d)\n", (int)last_signal);
    cleanup();
    return 0;
}
