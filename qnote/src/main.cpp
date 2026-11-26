// qnoted: the scratchpad window. Stays resident with the window hidden, so showing it is instant.
#include "common.h"
#include "store.h"
#include "text.h"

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
#include <csignal>
#include <cstdlib>
#include <ctime>
#include <deque>
#include <fcntl.h>
#include <poll.h>
#include <string>
#include <sys/inotify.h>
#include <vector>

// ---------------------------------------------------------------- helpers

static double now_ms() {
    timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1e3 + ts.tv_nsec / 1e6;
}

static bool debug() {
    static int d = -1;
    if (d < 0) d = getenv("QNOTE_DEBUG") && *getenv("QNOTE_DEBUG") ? 1 : 0;
    return d == 1;
}
#define DBG(...) \
    do { \
        if (debug()) fprintf(stderr, "qnote: " __VA_ARGS__); \
    } while (0)

// ---------------------------------------------------------------- notes

enum EditKind { EK_NONE, EK_TYPE, EK_DELETE, EK_OTHER };

// One undo step: at `pos`, `del` was replaced by `ins`. Steps store only the changed text, so long
// notes don't cost a full copy per keystroke.
struct Edit {
    size_t pos;
    std::string del, ins;
    size_t cur0, anchor0;  // cursor before the edit
    int kind;
    double t;
};

static const size_t UNDO_MAX_STEPS = 1000, UNDO_MAX_BYTES = 8u << 20;

struct Note {
    int uid = 0;
    std::string text;
    size_t cur = 0, anchor = 0;
    double scroll = 0;  // px from the top of the text
    std::deque<Edit> undo, redo;
    size_t undo_bytes = 0;
    // tab
    std::string title;
    PangoLayout *tlay = nullptr;
    double tab_w = 0;
    bool title_dirty = true;

    Note() = default;
    Note(Note &&) = default;
    Note &operator=(Note &&) = default;
    Note(const Note &) = delete;
    Note &operator=(const Note &) = delete;
};

static Config cfg;
static std::vector<Note> notes;
static size_t cur_note = 0;
static int next_uid = 1;
static std::vector<std::string> trash;  // notes deleted this session, newest last (Ctrl+Shift+T)
static bool state_dirty = false;
static std::string save_buf;
static std::vector<NoteRef> save_refs;

// X / drawing
static Display *dpy;
static int scr;
static Window root, win;
static Visual *visual;
static XIM xim;
static XIC xic;
static cairo_surface_t *surf, *back;  // window surface and the back buffer every frame is drawn into
static int back_w = 0, back_h = 0;
static PangoContext *pctx;
static PangoFontDescription *fdesc, *small_font;
static PangoLayout *placeholder, *find_lay, *find_ph, *count_lay;
static Cursor cur_text, cur_arrow, cur_hand, cur_move;
static Cursor cur_current = 0;

static Atom A_WM_PROTOCOLS, A_WM_DELETE, A_NET_STATE, A_NET_ABOVE, A_NET_SKIP_TASKBAR, A_NET_SKIP_PAGER,
    A_NET_STICKY, A_NET_TYPE, A_NET_TYPE_DIALOG, A_NET_ACTIVE, A_NET_NAME, A_UTF8, A_MOTIF, A_CLIPBOARD, A_TARGETS,
    A_TEXT, A_QN_SEL, A_NET_PID, A_NET_DESKTOP, A_INCR;

static double dpi = 96, scale = 1;
static int W = 560, H = 200;
static int win_x = 0, win_y = 0;
static double pad, gap, hpad, vpad, line_h, small_h, tab_h, chip_px;
static double content_h = 0;  // height of the current note's text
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

// Pixel value for a window background: transparent with the alpha visual (redraw paints the inside).
static unsigned long bg_pixel(uint32_t c) { return argb ? 0 : c; }

static bool visible = false, mapped = false, has_focus = false, need_redraw = true;
static double show_time = 0;
static bool blink_on = true;
static double next_blink = 0;
static size_t flash_a = 0, flash_b = 0;  // briefly highlighted range after copying a line
static double flash_until = 0;
static double goal_x = -1;  // remembered column for Up/Down, in Pango units

// find bar
static bool find_open = false;
static std::string fq;  // query
static size_t find_origin_note = 0, find_origin_pos = 0;
static bool find_hit = false;
static int find_total = 0, find_index = 0;

// mouse
static bool selecting = false;
static bool win_dragging = false, user_pos = false, move_pending = false;
static int drag_root_x, drag_root_y, drag_win_x, drag_win_y;
static int press_btn = 0, hover_btn = 0;  // HIT_* of the overlay button / tab under the pointer
static int click_count = 0;
static double last_click_t = 0;
static int last_click_x = 0, last_click_y = 0;
static Time last_time = CurrentTime;

// clipboard
static std::string clip_text, prim_text;
enum { PASTE_NONE, PASTE_NOTE, PASTE_FIND };
static int paste_to = PASTE_NONE, paste_uid = -1;
static bool paste_tried_string = false;
// Large pastes arrive in chunks (the INCR protocol). Bounded: anything past the limit is dropped,
// and a transfer that stalls is abandoned.
static const size_t INCR_MAX = 4 * MAX_NOTE_BYTES;
static bool incr_active = false;
static std::string incr_buf;
static double incr_deadline = 0;

static void incr_stop() {
    incr_active = false;
    incr_deadline = 0;
    std::string().swap(incr_buf);  // give the memory back
}

static volatile sig_atomic_t quit_flag = 0;

static Note &cur() { return notes[cur_note]; }

static Note *note_by_uid(int uid) {
    for (auto &n : notes)
        if (n.uid == uid) return &n;
    return nullptr;
}

// ---------------------------------------------------------------- geometry

struct Box {
    double x, y, w, h;
    bool contains(double px, double py) const { return px >= x && py >= y && px < x + w && py < y + h; }
};

static double strip_y() { return notch_h + pad; }
static double text_box_y() { return cfg.tabs ? strip_y() + tab_h + gap : notch_h + pad; }
static double view_h_for(double ch) {
    double lo = cfg.min_lines * line_h, hi = cfg.max_lines * line_h;
    return std::round(std::clamp(std::max(ch, line_h), lo, hi));
}
static Box text_box() { return {pad, text_box_y(), W - 2 * pad, view_h_for(content_h) + 2 * vpad}; }
static double view_h() { return text_box().h - 2 * vpad; }
static double text_w() { return std::max(10.0, W - 2 * pad - 2 * hpad); }
static Box find_box() {
    Box t = text_box();
    return {pad, t.y + t.h + gap, W - 2 * pad, tab_h};
}
static int window_height() {
    Box b = find_open ? find_box() : text_box();
    return (int)std::ceil(b.y + b.h + pad);
}

static void compute_metrics() {
    scale = dpi / 96.0;
    PangoLayout *l = pango_layout_new(pctx);
    pango_layout_set_font_description(l, fdesc);
    pango_layout_set_text(l, "Ag8()", -1);
    int w = 0, h = 0;
    pango_layout_get_pixel_size(l, &w, &h);
    line_h = std::max(1, h);
    pango_layout_set_font_description(l, small_font);
    pango_layout_get_pixel_size(l, &w, &h);
    small_h = std::max(1, h);
    g_object_unref(l);
    pad = std::round(cfg.window_padding * scale);
    gap = std::round(cfg.row_gap * scale);
    hpad = std::round(cfg.box_padding_x * scale);
    vpad = std::round(cfg.box_padding_y * scale);
    tab_h = std::round(small_h + 2 * 5 * scale);
    chip_px = std::round(9 * scale);
    int nb = (int)cfg.close_button + (int)cfg.pin_button;
    double d = std::round(OB_D * scale);
    notch_h = nb ? d : 0;
    notch_w = nb * d;
    W = (int)std::round(cfg.width * scale);
}

// Overlay buttons sit in the notch at the top right: slot 0 = close, slot 1 = pin (left of it).
// Tabs: HIT_TAB0 + note index for the tab, HIT_TABX0 + note index for the small x on it.
enum { HIT_NONE, HIT_CLOSE, HIT_PIN, HIT_PLUS, HIT_LEFT, HIT_RIGHT, HIT_TAB0 = 100, HIT_TABX0 = 100000 };
static bool is_tab(int h) { return h >= HIT_TAB0 && h < HIT_TAB0 + (int)MAX_NOTES; }
static bool is_tab_x(int h) { return h >= HIT_TABX0 && h < HIT_TABX0 + (int)MAX_NOTES; }
// The small x at the right end of a tab: its size, and the gap between it and the title.
static double tab_x_size() { return std::round(small_h * 0.75); }
static double tab_x_gap() { return std::round(4 * scale); }
static Box overlay_rect(int slot) {
    double d = std::round(OB_D * scale);
    return {W - d - slot * d, 0, d, d};
}
static Box close_rect() { return overlay_rect(0); }
static Box pin_rect() { return overlay_rect(cfg.close_button ? 1 : 0); }
// Pinned: stays up when another window gets focus. Unpinned: hides then.
static bool pinned = true;

// ---------------------------------------------------------------- the text layout

static void title_of(const std::string &t, std::string &out) {
    size_t a = 0;
    while (a < t.size()) {  // first line with something on it
        size_t e = line_end(t, a);
        size_t s = a;
        while (s < e && (t[s] == ' ' || t[s] == '\t')) s++;
        if (s < e) {
            size_t z = e;
            while (z > s && (t[z - 1] == ' ' || t[z - 1] == '\t')) z--;
            z = std::min(z, s + 200);  // enough for any tab; the layout ellipsizes the rest
            z = u8_fix(t, z);
            out.assign(t, s, z - s);
            return;
        }
        a = e + 1;
    }
    out.clear();
}

static void update_title(Note &n) {
    if (!n.tlay) {
        n.tlay = pango_layout_new(pctx);
        pango_layout_set_font_description(n.tlay, small_font);
        pango_layout_set_single_paragraph_mode(n.tlay, TRUE);
        pango_layout_set_ellipsize(n.tlay, PANGO_ELLIPSIZE_END);
        n.title_dirty = true;
    }
    static std::string t;  // reused
    title_of(n.text, t);
    if (!n.title_dirty && t == n.title) return;
    n.title = t;
    n.title_dirty = false;
    const char *shown = t.empty() ? "Empty" : t.c_str();
    pango_layout_set_width(n.tlay, -1);
    pango_layout_set_text(n.tlay, shown, -1);
    int w = 0, h = 0;
    pango_layout_get_pixel_size(n.tlay, &w, &h);
    double xw = tab_x_size() + tab_x_gap();
    double maxw = std::max(1.0, std::round(cfg.tab_width * scale) - 2 * chip_px - xw);
    if (w > maxw) {
        pango_layout_set_width(n.tlay, (int)(maxw * PANGO_SCALE));
        w = (int)maxw;
    }
    n.tab_w = w + 2 * chip_px + xw;
}

// ---------------------------------------------------------------- the text view
// One PangoLayout per paragraph (logical line). Pango re-lays out a whole layout on every change,
// and that gets slower than linear with the number of lines (1000 lines: ~50 ms, 5000: ~800 ms).
// Per paragraph, an edit re-lays out only its own paragraph, and only paragraphs near the view hold
// a layout at all. Paragraphs never laid out get an estimated height until they come into view.
struct Para {
    size_t start = 0, len = 0;  // bytes in the note, without the '\n'
    double h = -1;              // laid-out height in px; -1 = not measured yet
    PangoLayout *lay = nullptr;
};
static std::vector<Para> paras;     // the current note's paragraphs (always at least one)
static std::vector<double> para_y;  // top of each paragraph, then the total height
static bool ys_dirty = true;
static int paras_uid = -1;          // whose text `paras` describes
static size_t live_layouts = 0;

static void para_free(Para &p) {
    if (!p.lay) return;
    g_object_unref(p.lay);
    p.lay = nullptr;
    live_layouts--;
}

static void paras_clear() {
    for (auto &p : paras) para_free(p);
    paras.clear();
    paras_uid = -1;
    ys_dirty = true;
}

// Split t[from, to) into paragraphs, appended to out. `to` is a paragraph end ('\n' or the end).
static void split_paras(const std::string &t, size_t from, size_t to, std::vector<Para> &out) {
    to = std::min(to, t.size());
    from = std::min(from, to);
    for (size_t s = from;;) {
        const void *nl = s < to ? memchr(t.data() + s, '\n', to - s) : nullptr;
        size_t e = nl ? (size_t)((const char *)nl - t.data()) : to;
        Para p;
        p.start = s;
        p.len = e - s;
        out.push_back(p);
        if (!nl) break;
        s = e + 1;
    }
}

static void paras_rebuild() {
    paras_clear();
    split_paras(cur().text, 0, cur().text.size(), paras);
    paras_uid = cur().uid;
}

// The paragraph holding byte offset idx (its end, before the '\n', belongs to it).
static size_t para_at(size_t idx) {
    size_t lo = 0, hi = paras.size();
    while (hi - lo > 1) {
        size_t mid = lo + (hi - lo) / 2;
        if (paras[mid].start <= idx) lo = mid;
        else hi = mid;
    }
    return lo;
}

// The current note's text changed: [pos, pos + old_len) became [pos, pos + new_len). Only the
// touched paragraphs are re-split; later ones shift.
static void paras_edit(size_t pos, size_t old_len, size_t new_len) {
    const std::string &t = cur().text;
    if (paras_uid != cur().uid || paras.empty()) return paras_rebuild();
    size_t i0 = para_at(pos), i1 = para_at(pos + old_len);  // old offsets: nothing shifted yet
    size_t from = paras[i0].start, old_end = paras[i1].start + paras[i1].len;
    if (old_end < old_len || old_end - old_len + new_len > t.size()) return paras_rebuild();  // never expected
    size_t to = old_end - old_len + new_len;
    static std::vector<Para> fresh;  // reused
    fresh.clear();
    split_paras(t, from, to, fresh);
    for (size_t i = i0; i <= i1; i++) para_free(paras[i]);
    long delta = (long)new_len - (long)old_len;
    paras.erase(paras.begin() + (long)i0, paras.begin() + (long)i1 + 1);
    paras.insert(paras.begin() + (long)i0, fresh.begin(), fresh.end());
    for (size_t i = i0 + fresh.size(); i < paras.size(); i++) paras[i].start = (size_t)((long)paras[i].start + delta);
    ys_dirty = true;
}

static PangoLayout *para_layout(size_t i) {
    Para &p = paras[i];
    if (!p.lay) {
        const std::string &t = cur().text;
        size_t s = std::min(p.start, t.size()), len = std::min(p.len, t.size() - s);
        p.lay = pango_layout_new(pctx);
        live_layouts++;
        pango_layout_set_font_description(p.lay, fdesc);
        pango_layout_set_wrap(p.lay, PANGO_WRAP_WORD_CHAR);
        pango_layout_set_width(p.lay, (int)(text_w() * PANGO_SCALE));
        pango_layout_set_text(p.lay, t.data() + s, (int)len);
        int w = 0, h = 0;
        pango_layout_get_pixel_size(p.lay, &w, &h);
        double nh = std::max((double)h, line_h);
        if (nh != p.h) {
            p.h = nh;
            ys_dirty = true;
        }
    }
    return p.lay;
}

static double para_h(const Para &p) {
    if (p.h >= 0) return p.h;
    double per_line = std::max(1.0, text_w() / std::max(1.0, line_h * 0.5));  // rough characters per line
    return line_h * std::max(1.0, std::ceil((double)p.len / per_line));
}

static void update_ys() {
    if (!ys_dirty) return;
    para_y.resize(paras.size() + 1);
    double y = 0;
    for (size_t i = 0; i < paras.size(); i++) {
        para_y[i] = y;
        y += para_h(paras[i]);
    }
    para_y[paras.size()] = y;
    content_h = std::max(y, line_h);
    ys_dirty = false;
}

// The paragraph at height y (content coordinates).
static size_t para_at_y(double y) {
    update_ys();
    size_t lo = 0, hi = paras.size();
    while (hi - lo > 1) {
        size_t mid = lo + (hi - lo) / 2;
        if (para_y[mid] <= y) lo = mid;
        else hi = mid;
    }
    return lo;
}

// Make `paras` match the current note and lay out the paragraphs in view (their real heights can
// move the ones below, so this repeats until nothing changes).
static void sync_view() {
    Note &n = cur();
    if (paras_uid != n.uid || paras.empty()) paras_rebuild();
    for (int pass = 0; pass < 4; pass++) {
        update_ys();
        double bottom = n.scroll + view_h();
        for (size_t i = para_at_y(n.scroll); i < paras.size() && para_y[i] < bottom; i++) para_layout(i);
        if (!ys_dirty) break;
    }
    update_ys();
}

// Cursor rectangle for byte offset idx, in content coordinates.
static void cursor_rect(size_t idx, double &x, double &y, double &h) {
    sync_view();
    size_t i = para_at(idx);
    PangoLayout *l = para_layout(i);
    update_ys();
    PangoRectangle r;
    size_t local = std::min(idx - std::min(idx, paras[i].start), paras[i].len);
    pango_layout_get_cursor_pos(l, (int)local, &r, nullptr);
    x = r.x / (double)PANGO_SCALE;
    y = para_y[i] + r.y / (double)PANGO_SCALE;
    h = std::max(r.height / (double)PANGO_SCALE, line_h);
}

// Byte offset at (lx, ly) in content coordinates.
static size_t index_at_content(double lx, double ly) {
    sync_view();
    const std::string &t = cur().text;
    size_t i = para_at_y(std::clamp(ly, 0.0, std::max(0.0, content_h - 1)));
    PangoLayout *l = para_layout(i);
    update_ys();
    const Para &p = paras[i];
    double local_y = std::clamp(ly - para_y[i], 0.0, std::max(0.0, para_h(p) - 1));
    int idx = 0, trailing = 0;
    pango_layout_xy_to_index(l, (int)(lx * PANGO_SCALE), (int)(local_y * PANGO_SCALE), &idx, &trailing);
    size_t end = std::min(p.start + p.len, t.size());
    size_t k = u8_fix(t, std::min(p.start + (size_t)std::max(0, idx), end));
    for (int n = 0; n < trailing && k < end; n++) k = u8_next(t, k);
    return std::min(k, end);
}

static void clamp_scroll(Note &n) { n.scroll = std::clamp(n.scroll, 0.0, std::max(0.0, content_h - view_h())); }

static void scroll_to_cursor() {
    Note &n = cur();
    double x, y, h;
    cursor_rect(n.cur, x, y, h);
    if (y < n.scroll) n.scroll = y;
    if (y + h > n.scroll + view_h()) n.scroll = y + h - view_h();
    clamp_scroll(n);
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

// While the context menu is open, the window grows (transparently) to cover the menu too.
// Focus-follows-mouse compositors (Hyprland) skip popup menus when looking for the window under the
// pointer, so without this, moving onto the part of the menu outside the body focuses the window
// behind it, and the menu closes. ex_l/ex_t: where the body sits inside the grown window.
static bool expanded = false;
static int ex_l = 0, ex_t = 0;
static int ex_body_x = 0, ex_body_y = 0;  // body position on screen while grown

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
    // Notch corners follow window_radius, a bit smaller since the tab is small.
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

// Follow the text's height (it grows from min_lines up to max_lines). Only does X work when the
// window height actually changes, which is rare while typing.
static void apply_size() {
    if (expanded) return;  // the menu is open; sizes are restored when it closes
    sync_view();
    int nh = window_height();
    if (nh == H && surf && cairo_xlib_surface_get_width(surf) == W) return;
    H = nh;
    set_size_hints();
    XResizeWindow(dpy, win, W, H);
    if (surf) cairo_xlib_surface_set_size(surf, W, H);
    apply_shape();
    need_redraw = true;
}

// ---------------------------------------------------------------- clipboard

static bool own_selection(Atom sel, const std::string &text) {
    if (text.empty()) return false;
    (sel == A_CLIPBOARD ? clip_text : prim_text) = text;
    XSetSelectionOwner(dpy, sel, win, last_time);
    return XGetSelectionOwner(dpy, sel) == win;
}

static void paste_text(const std::string &raw);

static void request_paste(Atom sel, int target) {
    incr_stop();  // a new paste replaces one still arriving
    if (XGetSelectionOwner(dpy, sel) == win) {  // our own text: no round trip
        paste_to = target;
        paste_uid = cur().uid;
        paste_text(sel == A_CLIPBOARD ? clip_text : prim_text);
        return;
    }
    paste_to = target;
    paste_uid = cur().uid;
    paste_tried_string = false;
    XConvertSelection(dpy, sel, A_UTF8, A_QN_SEL, win, last_time);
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
    const std::string &text = e.selection == A_CLIPBOARD ? clip_text : prim_text;
    if (e.target == A_TARGETS) {
        Atom t[] = {A_TARGETS, A_UTF8, XA_STRING, A_TEXT};
        XChangeProperty(dpy, e.requestor, prop, XA_ATOM, 32, PropModeReplace, (unsigned char *)t, 4);
        ev.property = prop;
    } else if (e.target == A_UTF8 || e.target == XA_STRING || e.target == A_TEXT) {
        XChangeProperty(dpy, e.requestor, prop, e.target == XA_STRING ? XA_STRING : A_UTF8, 8, PropModeReplace,
                        (const unsigned char *)text.data(), (int)std::min(text.size(), (size_t)INT_MAX));
        ev.property = prop;
    }
    XSendEvent(dpy, e.requestor, False, 0, (XEvent *)&ev);
}

// ---------------------------------------------------------------- editing

static bool has_sel(const Note &n) { return n.cur != n.anchor; }

static std::string sel_text(const Note &n) {
    size_t a = std::min(n.cur, n.anchor), b = std::max(n.cur, n.anchor);
    return n.text.substr(a, b - a);
}

static void reset_blink() {
    blink_on = true;
    next_blink = now_ms() + 530;
    need_redraw = true;
}

static void note_changed(Note &n) {
    update_title(n);
    state_dirty = true;
    need_redraw = true;
    goal_x = -1;
    if (&n == &cur()) {
        double t0 = debug() ? now_ms() : 0;
        apply_size();
        scroll_to_cursor();
        if (debug() && now_ms() - t0 > 8) DBG("slow edit: %.1f ms (%zu bytes)\n", now_ms() - t0, n.text.size());
    }
}

static void push_edit(Note &n, Edit &&e) {
    n.redo.clear();
    if (!n.undo.empty()) {
        Edit &l = n.undo.back();
        bool recent = e.kind == l.kind && e.t - l.t < 1000;
        if (recent && e.kind == EK_TYPE && l.del.empty() && e.del.empty() && e.pos == l.pos + l.ins.size() &&
            e.ins != "\n") {
            l.ins += e.ins;
            l.t = e.t;
            n.undo_bytes += e.ins.size();
            return;
        }
        if (recent && e.kind == EK_DELETE && l.ins.empty() && e.ins.empty()) {
            if (e.pos + e.del.size() == l.pos) {  // Backspace again
                l.del.insert(0, e.del);
                l.pos = e.pos;
                l.t = e.t;
                n.undo_bytes += e.del.size();
                return;
            }
            if (e.pos == l.pos) {  // Delete again
                l.del += e.del;
                l.t = e.t;
                n.undo_bytes += e.del.size();
                return;
            }
        }
    }
    n.undo_bytes += e.del.size() + e.ins.size();
    n.undo.push_back(std::move(e));
    while (n.undo.size() > 1 && (n.undo.size() > UNDO_MAX_STEPS || n.undo_bytes > UNDO_MAX_BYTES)) {
        n.undo_bytes -= std::min(n.undo_bytes, n.undo.front().del.size() + n.undo.front().ins.size());
        n.undo.pop_front();
    }
}

// The one place note text changes (besides undo/redo): replace [a, b) with `ins`, which must already
// be sanitized. Offsets are clamped to the text and to character boundaries; `ins` is cut so the
// note stays within MAX_NOTE_BYTES.
static void replace(Note &n, size_t a, size_t b, std::string ins, int kind) {
    a = u8_fix(n.text, std::min(a, n.text.size()));
    b = u8_fix(n.text, std::min(b, n.text.size()));
    if (a > b) std::swap(a, b);
    size_t keep = n.text.size() - (b - a);
    if (keep + ins.size() > MAX_NOTE_BYTES) ins.resize(u8_fix(ins, MAX_NOTE_BYTES - std::min(keep, MAX_NOTE_BYTES)));
    if (a == b && ins.empty()) return;
    Edit e{a, n.text.substr(a, b - a), ins, n.cur, n.anchor, kind, now_ms()};
    n.text.replace(a, b - a, ins);
    if (&n == &cur()) paras_edit(a, b - a, ins.size());
    n.cur = n.anchor = a + ins.size();
    push_edit(n, std::move(e));
    note_changed(n);
}

static void insert_text(Note &n, const std::string &raw, int kind) {
    size_t a = std::min(n.cur, n.anchor), b = std::max(n.cur, n.anchor);
    std::string s = sanitize(raw, MAX_NOTE_BYTES);
    if (s.empty() && a == b) return;
    replace(n, a, b, std::move(s), a != b ? EK_OTHER : kind);
}

static void delete_range(Note &n, size_t a, size_t b) {
    if (a == b) return;
    replace(n, a, b, std::string(), EK_DELETE);
}

static void delete_sel(Note &n) { delete_range(n, std::min(n.cur, n.anchor), std::max(n.cur, n.anchor)); }

static void undo(Note &n, bool redo) {
    auto &from = redo ? n.redo : n.undo;
    if (from.empty()) return;
    Edit e = std::move(from.back());
    from.pop_back();
    const std::string &now = redo ? e.del : e.ins;  // what is in the text at e.pos right now
    const std::string &then = redo ? e.ins : e.del;
    if (e.pos > n.text.size() || now.size() > n.text.size() - e.pos || n.text.compare(e.pos, now.size(), now) != 0) {
        n.undo.clear(), n.redo.clear(), n.undo_bytes = 0;  // history out of step: never apply it blindly
        return;
    }
    n.text.replace(e.pos, now.size(), then);
    if (&n == &cur()) paras_edit(e.pos, now.size(), then.size());
    size_t sz = e.del.size() + e.ins.size();
    if (redo) n.undo_bytes += sz;
    else n.undo_bytes -= std::min(n.undo_bytes, sz);
    if (redo) n.cur = n.anchor = e.pos + then.size();
    else n.cur = u8_fix(n.text, e.cur0), n.anchor = u8_fix(n.text, e.anchor0);
    (redo ? n.undo : n.redo).push_back(std::move(e));
    note_changed(n);
}

static void move_cursor(Note &n, size_t to, bool extend) {
    n.cur = u8_fix(n.text, to);
    if (!extend) n.anchor = n.cur;
    if (!n.undo.empty()) n.undo.back().kind = EK_NONE;  // next typing starts a new undo step
    scroll_to_cursor();
    reset_blink();
}

// Visual line moves (wrapped lines count as lines), across paragraphs.
static size_t line_move(int dir) {
    Note &n = cur();
    sync_view();
    size_t i = para_at(n.cur);
    PangoLayout *l = para_layout(i);
    int line = 0, x = 0;
    pango_layout_index_to_line_x(l, (int)std::min(n.cur - paras[i].start, paras[i].len), FALSE, &line, &x);
    if (goal_x < 0) goal_x = x;
    int target = line + dir;
    if (target < 0) {
        if (i == 0) return 0;
        l = para_layout(--i);
        target = pango_layout_get_line_count(l) - 1;
    } else if (target >= pango_layout_get_line_count(l)) {
        if (i + 1 >= paras.size()) return n.text.size();
        l = para_layout(++i);
        target = 0;
    }
    PangoLayoutLine *ln = pango_layout_get_line_readonly(l, std::max(0, target));
    if (!ln) return n.cur;
    const Para &p = paras[i];
    size_t end = std::min(p.start + p.len, n.text.size());
    int idx = 0, trailing = 0;
    pango_layout_line_x_to_index(ln, (int)goal_x, &idx, &trailing);
    size_t k = u8_fix(n.text, std::min(p.start + (size_t)std::max(0, idx), end));
    for (int t = 0; t < trailing && k < end; t++) k = u8_next(n.text, k);
    // The end of a wrapped line is the start of the next one: stay on this line.
    size_t lend = p.start + (size_t)ln->start_index + (size_t)ln->length;
    if (target + 1 < pango_layout_get_line_count(l) && k >= lend && lend > p.start + (size_t)ln->start_index)
        k = u8_prev(n.text, lend);
    return std::min(k, end);
}

static void visual_line_bounds(size_t at, size_t &a, size_t &b) {
    Note &n = cur();
    sync_view();
    size_t i = para_at(at);
    PangoLayout *l = para_layout(i);
    const Para &p = paras[i];
    size_t end = std::min(p.start + p.len, n.text.size());
    int line = 0, x = 0;
    pango_layout_index_to_line_x(l, (int)std::min(at - std::min(at, p.start), p.len), FALSE, &line, &x);
    PangoLayoutLine *ln = pango_layout_get_line_readonly(l, line);
    if (!ln) {
        a = p.start, b = end;
        return;
    }
    a = std::min(p.start + (size_t)ln->start_index, end);
    b = std::min(a + (size_t)ln->length, end);
    if (b > a && b < end && n.text[b - 1] == ' ') b--;  // a wrapped line: stay before its trailing space
}

static void flash_range(size_t a, size_t b) {
    flash_a = a, flash_b = b;
    flash_until = now_ms() + 350;
    need_redraw = true;
}

static void hide();

// The logical line under the cursor (or the selection) to the clipboard.
static void copy_line(bool then_hide) {
    Note &n = cur();
    if (has_sel(n)) {
        own_selection(A_CLIPBOARD, sel_text(n));
    } else {
        size_t a = line_start(n.text, n.cur), b = line_end(n.text, n.cur);
        std::string line = trim(n.text.substr(a, b - a));
        if (line.empty()) return;
        own_selection(A_CLIPBOARD, line);
        flash_range(a, b);
    }
    if (then_hide) hide();
}

// ---------------------------------------------------------------- notes list

static void free_note(Note &n) {
    if (n.tlay) g_object_unref(n.tlay);
    n.tlay = nullptr;
}

static Note make_note(std::string text, size_t cursor) {
    Note n;
    n.uid = next_uid++;
    n.text = std::move(text);
    n.cur = n.anchor = u8_fix(n.text, std::min(cursor, n.text.size()));
    return n;
}

static void close_find();

static void switch_note(size_t i) {
    if (i >= notes.size()) return;
    if (i != cur_note) {
        cur_note = i;
        goal_x = -1;
        flash_until = 0;
        state_dirty = true;  // the current note is saved too
    }
    selecting = false;
    apply_size();
    scroll_to_cursor();
    reset_blink();
}

static void new_note() {
    if (notes.size() >= MAX_NOTES) return;
    if (cur().text.empty()) return;  // already on an empty note
    notes.insert(notes.begin() + (long)cur_note + 1, make_note("", 0));
    update_title(notes[cur_note + 1]);
    switch_note(cur_note + 1);
    state_dirty = true;
}

// Delete note i (the current one for Ctrl+W, any one for the x on its tab).
static void delete_note_at(size_t i) {
    if (i >= notes.size()) return;
    Note &n = notes[i];
    if (!trim(n.text).empty()) {
        if (cfg.keep_deleted) append_deleted(n.text);  // a copy in ~/.local/share/qnote/deleted
        trash.push_back(n.text);  // memory only, for Ctrl+Shift+T
        if (trash.size() > 50) trash.erase(trash.begin());
    }
    if (notes.size() == 1) {  // the last note: just empty it (undoable)
        if (!n.text.empty()) replace(n, 0, n.text.size(), std::string(), EK_OTHER);
        return;
    }
    if (paste_uid == n.uid) paste_to = PASTE_NONE;
    bool was_current = i == cur_note;
    free_note(n);
    notes.erase(notes.begin() + (long)i);
    state_dirty = true;
    need_redraw = true;
    if (!was_current) {  // the open note stays open (its index may shift)
        if (i < cur_note) cur_note--;
        return;
    }
    paras_clear();
    cur_note = std::min(cur_note, notes.size() - 1);
    switch_note(cur_note);
}

static void delete_note() { delete_note_at(cur_note); }

static void restore_note() {
    if (trash.empty() || notes.size() >= MAX_NOTES) return;
    std::string t = std::move(trash.back());
    trash.pop_back();
    size_t at = cur().text.empty() ? cur_note : cur_note + 1;
    if (at == cur_note) {  // reuse the empty note
        replace(cur(), 0, 0, t, EK_OTHER);
        move_cursor(cur(), 0, false);
        return;
    }
    notes.insert(notes.begin() + (long)at, make_note(std::move(t), 0));
    update_title(notes[at]);
    switch_note(at);
    state_dirty = true;
}

static void move_note(int dir) {
    size_t to = dir < 0 ? (cur_note == 0 ? 0 : cur_note - 1) : std::min(cur_note + 1, notes.size() - 1);
    if (to == cur_note) return;
    std::swap(notes[cur_note], notes[to]);
    cur_note = to;
    state_dirty = true;
    need_redraw = true;
}

// ---------------------------------------------------------------- find

static bool ieq(unsigned char a, unsigned char b) { return tolower(a) == tolower(b); }

// Case-insensitive (ASCII) search for q in t, starting at `from`. back: the last match starting before `from`.
static size_t find_in(const std::string &t, const std::string &q, size_t from, bool back) {
    if (q.empty() || q.size() > t.size()) return std::string::npos;
    size_t last = t.size() - q.size();
    auto at = [&](size_t i) {
        for (size_t k = 0; k < q.size(); k++)
            if (!ieq((unsigned char)t[i + k], (unsigned char)q[k])) return false;
        return true;
    };
    if (!back) {
        for (size_t i = std::min(from, last + 1); i <= last; i++)
            if (at(i)) return i;
    } else {
        for (size_t i = std::min(from, last + 1); i-- > 0;)
            if (at(i)) return i;
    }
    return std::string::npos;
}

static void count_matches(size_t note, size_t pos) {
    find_total = find_index = 0;
    for (size_t i = 0; i < notes.size(); i++) {
        const std::string &t = notes[i].text;
        for (size_t p = find_in(t, fq, 0, false); p != std::string::npos; p = find_in(t, fq, p + 1, false)) {
            find_total++;
            if (i < note || (i == note && p <= pos)) find_index = find_total;
            if (find_total >= 9999) return;
        }
    }
}

// Select the next match from (note, pos), across all notes, wrapping around.
static void find_go(size_t note, size_t pos, bool back) {
    find_hit = false;
    if (fq.empty() || notes.empty()) {
        find_total = find_index = 0;
        need_redraw = true;
        return;
    }
    size_t N = notes.size();
    for (size_t k = 0; k <= N; k++) {
        size_t i = back ? (note + N * 2 - k) % N : (note + k) % N;
        const std::string &t = notes[i].text;
        // k == N: back in the starting note, for the part skipped at k == 0
        size_t from = k == 0 ? pos : back ? t.size() : 0;
        size_t p = find_in(t, fq, from, back);
        if (p == std::string::npos) continue;
        switch_note(i);
        Note &n = cur();
        n.anchor = p;
        n.cur = u8_fix(n.text, p + fq.size());
        find_hit = true;
        count_matches(i, p);
        scroll_to_cursor();
        need_redraw = true;
        return;
    }
    find_total = find_index = 0;
    need_redraw = true;
}

static void find_changed() {
    pango_layout_set_text(find_lay, fq.data(), (int)fq.size());
    find_go(find_origin_note, find_origin_pos, false);
}

static void open_find() {
    if (find_open) return;
    find_open = true;
    Note &n = cur();
    find_origin_note = cur_note;
    find_origin_pos = std::min(n.cur, n.anchor);
    if (has_sel(n)) {  // search for the selected text
        std::string s = sanitize(sel_text(n), 200, true);
        if (!s.empty()) fq = s;
    }
    pango_layout_set_text(find_lay, fq.data(), (int)fq.size());
    if (!fq.empty()) find_go(find_origin_note, find_origin_pos, false);
    apply_size();
    reset_blink();
}

static void close_find() {
    if (!find_open) return;
    find_open = false;
    apply_size();
    need_redraw = true;
}

static void find_next(bool back) {
    if (!find_open) {
        open_find();
        if (fq.empty()) return;
    }
    Note &n = cur();
    size_t a = std::min(n.cur, n.anchor), b = std::max(n.cur, n.anchor);
    find_go(cur_note, back ? a : (find_hit ? a + 1 : b), back);
    if (find_hit) find_origin_note = cur_note, find_origin_pos = std::min(cur().cur, cur().anchor);
}

static void find_insert(const std::string &raw) {
    if (fq.size() >= 1000) return;
    sanitize_append(raw.data(), raw.size(), fq, 1000 - fq.size(), true);
    find_changed();
}

static void paste_text(const std::string &raw) {
    int to = paste_to;
    paste_to = PASTE_NONE;
    if (to == PASTE_FIND) {
        if (find_open) find_insert(raw);
        return;
    }
    if (to != PASTE_NOTE) return;
    Note *n = note_by_uid(paste_uid);
    if (n) insert_text(*n, raw, EK_OTHER);
}

// ---------------------------------------------------------------- drawing

static void set_color(cairo_t *cr, uint32_t c, double a = 1) {
    cairo_set_source_rgba(cr, ((c >> 16) & 255) / 255.0, ((c >> 8) & 255) / 255.0, (c & 255) / 255.0, a);
}

// Tab strip: what is drawn where, rebuilt on every redraw into a reused vector.
struct Chip {
    double x, w;
    int hit;  // HIT_TAB0 + note index, HIT_PLUS, HIT_LEFT, HIT_RIGHT
};
static std::vector<Chip> chips;
static size_t strip_first = 0;  // first visible tab

static void layout_strip() {
    chips.clear();
    if (!cfg.tabs) return;
    double x0 = pad, x1 = W - pad;
    double plus_w = tab_h, arrow_w = std::round(tab_h * 0.7), sp = std::round(2 * scale);
    for (auto &n : notes)
        if (!n.tlay || n.title_dirty) update_title(n);
    double total = 0;
    for (auto &n : notes) total += n.tab_w + sp;
    bool overflow = x0 + total + plus_w > x1;
    double avail = x1 - x0 - plus_w - (overflow ? 2 * (arrow_w + sp) : 0);
    // Keep the current tab visible.
    if (!overflow) strip_first = 0;
    strip_first = std::min(strip_first, cur_note);
    while (strip_first < cur_note) {
        double w = 0;
        for (size_t i = strip_first; i <= cur_note; i++) w += notes[i].tab_w + sp;
        if (w <= avail) break;
        strip_first++;
    }
    double x = x0;
    if (overflow) {
        chips.push_back({x, arrow_w, HIT_LEFT});
        x += arrow_w + sp;
    }
    size_t i = strip_first;
    for (; i < notes.size(); i++) {
        double w = std::min(notes[i].tab_w, avail);
        if (x + w > x0 + (overflow ? arrow_w + sp : 0) + avail + 0.5 && i > strip_first) break;
        chips.push_back({x, w, HIT_TAB0 + (int)i});
        x += w + sp;
    }
    if (overflow) {
        chips.push_back({x1 - plus_w - sp - arrow_w, arrow_w, HIT_RIGHT});
        chips.push_back({x1 - plus_w, plus_w, HIT_PLUS});
    } else chips.push_back({x, plus_w, HIT_PLUS});
}

static void draw_chevron(cairo_t *cr, double cx, double cy, double k, int dir) {
    cairo_move_to(cr, cx - dir * k * 0.5, cy - k);
    cairo_line_to(cr, cx + dir * k * 0.5, cy);
    cairo_line_to(cr, cx - dir * k * 0.5, cy + k);
    cairo_stroke(cr);
}

static void ensure_back(int w, int h) {
    if (back && back_w == w && back_h == h) return;
    if (back) cairo_surface_destroy(back);
    back = cairo_surface_create_similar(surf, argb ? CAIRO_CONTENT_COLOR_ALPHA : CAIRO_CONTENT_COLOR, w, h);
    back_w = w, back_h = h;
}

static void redraw_inner();
static void redraw() {
    if (!surf || !mapped) return;
    double t0 = debug() ? now_ms() : 0;
    redraw_inner();
    if (debug() && now_ms() - t0 > 8) DBG("slow redraw: %.1f ms\n", now_ms() - t0);
}

// Selection-style background behind bytes [a, b) of the note, within paragraph i drawn at (x, y).
// When the range covers the paragraph's newline, a narrow block after the line's end shows it.
static void para_highlight(cairo_t *cr, size_t i, size_t a, size_t b, double x, double y) {
    const Para &p = paras[i];
    if (a >= b || b <= p.start || a > p.start + p.len) return;
    PangoLayout *l = p.lay;
    if (!l) return;
    int s = (int)(std::max(a, p.start) - p.start), e = (int)(std::min(b, p.start + p.len) - p.start);
    bool eol = b > p.start + p.len;
    PangoLayoutIter *it = pango_layout_get_iter(l);
    do {
        PangoLayoutLine *ln = pango_layout_iter_get_line_readonly(it);
        int y0 = 0, y1 = 0;
        pango_layout_iter_get_line_yrange(it, &y0, &y1);
        int ls = ln->start_index, le = ln->start_index + ln->length;
        bool last = pango_layout_iter_at_last_line(it);
        if (e > ls && s < le) {
            int *ranges = nullptr, nr = 0;
            pango_layout_line_get_x_ranges(ln, std::max(s, ls), std::min(e, le), &ranges, &nr);
            for (int k = 0; k < nr; k++)
                cairo_rectangle(cr, x + ranges[2 * k] / (double)PANGO_SCALE, y + y0 / (double)PANGO_SCALE,
                                (ranges[2 * k + 1] - ranges[2 * k]) / (double)PANGO_SCALE, (y1 - y0) / (double)PANGO_SCALE);
            g_free(ranges);
        }
        if (last && eol) {  // the newline: a narrow block after the line's end
            int lx = 0;
            pango_layout_line_index_to_x(ln, le, FALSE, &lx);
            cairo_rectangle(cr, x + lx / (double)PANGO_SCALE, y + y0 / (double)PANGO_SCALE, std::round(line_h * 0.3),
                            (y1 - y0) / (double)PANGO_SCALE);
        }
    } while (pango_layout_iter_next_line(it));
    pango_layout_iter_free(it);
    cairo_fill(cr);
}

static void redraw_inner() {
    need_redraw = false;
    sync_view();
    Note &n = cur();
    int sw = expanded ? cairo_xlib_surface_get_width(surf) : W, sh = expanded ? cairo_xlib_surface_get_height(surf) : H;
    ensure_back(sw, sh);
    cairo_t *cr = cairo_create(back);
    if (argb) {
        cairo_set_operator(cr, CAIRO_OPERATOR_CLEAR);
        cairo_paint(cr);
        cairo_set_operator(cr, CAIRO_OPERATOR_OVER);
    }
    if (expanded) cairo_translate(cr, ex_l, ex_t);

    set_color(cr, cfg.bg);
    if (argb) {  // transparent around the outline; fill only the outline
        window_outline(cr, 0);
        cairo_fill(cr);
    } else cairo_paint(cr);
    double wb = cfg.window_border > 0 ? std::max(1.0, std::round(cfg.window_border * scale)) : 0;
    if (wb > 0) {
        window_outline(cr, wb / 2);
        set_color(cr, has_focus ? cfg.border_focused : cfg.border);
        cairo_set_line_width(cr, wb);
        cairo_stroke(cr);
    }
    double bw = cfg.border_width > 0 ? std::max(1.0, std::round(cfg.border_width * scale)) : 0;
    double br = cfg.radius * scale;

    // tabs
    layout_strip();
    double sy = strip_y();
    for (auto &c : chips) {
        bool hov = hover_btn == c.hit || press_btn == c.hit;
        if (is_tab(c.hit)) {
            size_t i = (size_t)(c.hit - HIT_TAB0);
            if (i >= notes.size()) continue;
            Note &t = notes[i];
            bool active = i == cur_note;
            int xhit = HIT_TABX0 + (int)i;
            bool xhov = hover_btn == xhit || press_btn == xhit;
            hov = hov || xhov;
            if (active || hov) {
                rounded(cr, c.x + bw / 2, sy + bw / 2, c.w - bw, tab_h - bw, std::max(0.0, br - bw / 2));
                set_color(cr, active ? cfg.field : cfg.border, active ? 1 : 0.45);
                if (active && bw > 0) {
                    cairo_fill_preserve(cr);
                    set_color(cr, cfg.border);
                    cairo_set_line_width(cr, bw);
                    cairo_stroke(cr);
                } else cairo_fill(cr);
            }
            double xs = tab_x_size();
            pango_layout_set_width(t.tlay, std::max(1, (int)((c.w - 2 * chip_px - xs - tab_x_gap()) * PANGO_SCALE)));
            set_color(cr, active ? (t.title.empty() ? cfg.dim : cfg.fg) : cfg.dim);
            cairo_move_to(cr, c.x + chip_px, sy + std::round((tab_h - small_h) / 2));
            pango_cairo_show_layout(cr, t.tlay);
            // the small x that deletes this note
            double xcx = c.x + c.w - chip_px - xs / 2, xcy = sy + tab_h / 2, k = xs * 0.24;
            if (xhov) {
                cairo_arc(cr, xcx, xcy, xs / 2 + std::round(1 * scale), 0, 2 * M_PI);
                set_color(cr, cfg.error, press_btn == xhit ? 0.35 : 0.2);
                cairo_fill(cr);
            }
            set_color(cr, xhov ? cfg.error : cfg.dim, xhov || active || hov ? 1 : 0.6);
            cairo_set_line_width(cr, std::max(1.0, 1.1 * scale));
            cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND);
            cairo_move_to(cr, xcx - k, xcy - k);
            cairo_line_to(cr, xcx + k, xcy + k);
            cairo_move_to(cr, xcx + k, xcy - k);
            cairo_line_to(cr, xcx - k, xcy + k);
            cairo_stroke(cr);
        } else {
            if (hov) {
                rounded(cr, c.x, sy, c.w, tab_h, br);
                set_color(cr, cfg.border, press_btn == c.hit ? 0.9 : 0.45);
                cairo_fill(cr);
            }
            double cx = c.x + c.w / 2, cy = sy + tab_h / 2, k = std::round(tab_h * 0.18);
            set_color(cr, hov ? cfg.fg : cfg.dim);
            cairo_set_line_width(cr, std::max(1.0, 1.3 * scale));
            cairo_set_line_cap(cr, CAIRO_LINE_CAP_ROUND);
            if (c.hit == HIT_PLUS) {
                cairo_move_to(cr, cx - k, cy);
                cairo_line_to(cr, cx + k, cy);
                cairo_move_to(cr, cx, cy - k);
                cairo_line_to(cr, cx, cy + k);
                cairo_stroke(cr);
            } else draw_chevron(cr, cx, cy, k, c.hit == HIT_LEFT ? -1 : 1);
        }
    }

    // text box
    Box b = text_box();
    bool editing = has_focus && !find_open;
    rounded(cr, b.x + bw / 2, b.y + bw / 2, b.w - bw, b.h - bw, std::max(0.0, br - bw / 2));
    set_color(cr, cfg.field);
    cairo_fill_preserve(cr);
    if (bw > 0) {
        set_color(cr, editing ? cfg.accent : cfg.border, editing ? 0.9 : 1);
        cairo_set_line_width(cr, bw);
        cairo_stroke(cr);
    } else cairo_new_path(cr);

    cairo_save(cr);
    cairo_rectangle(cr, b.x + bw, b.y + bw, b.w - 2 * bw, b.h - 2 * bw);
    cairo_clip(cr);
    double tx = b.x + hpad, ty = b.y + vpad - n.scroll;
    if (n.text.empty()) {
        set_color(cr, cfg.dim, 0.7);
        cairo_move_to(cr, tx, ty);
        pango_cairo_show_layout(cr, placeholder);
    }
    size_t sa = std::min(n.cur, n.anchor), sb = std::max(n.cur, n.anchor);
    size_t first = para_at_y(n.scroll), last = first;
    for (size_t i = first; i < paras.size() && para_y[i] < n.scroll + view_h(); i++) {
        last = i;
        para_layout(i);
        double py = ty + para_y[i];
        if (sa < sb) {
            set_color(cr, cfg.sel, has_focus ? 1 : 0.6);
            para_highlight(cr, i, sa, sb, tx, py);
        }
        if (flash_until > 0) {
            set_color(cr, cfg.accent, 0.45);
            para_highlight(cr, i, flash_a, flash_b, tx, py);
        }
        set_color(cr, cfg.fg);
        cairo_move_to(cr, tx, py);
        pango_cairo_show_layout(cr, paras[i].lay);
    }
    if (has_focus && blink_on && !find_open) {
        double cx, cy, ch;
        cursor_rect(n.cur, cx, cy, ch);
        set_color(cr, cfg.accent);
        cairo_rectangle(cr, std::round(tx + cx), ty + cy, std::max(1.0, std::round(1.5 * scale)), ch);
        cairo_fill(cr);
    }
    if (live_layouts > 256) {  // keep only the layouts around the view (and the cursor's)
        size_t keep = para_at(n.cur);
        for (size_t i = 0; i < paras.size(); i++)
            if ((i + 64 < first || i > last + 64) && i != keep) para_free(paras[i]);
    }
    if (content_h > view_h() + 1) {  // scroll position indicator
        double track = b.h - 2 * vpad, th = std::max(16 * scale, track * view_h() / content_h);
        double y = b.y + vpad + (track - th) * n.scroll / (content_h - view_h());
        rounded(cr, b.x + b.w - 5 * scale, y, 3 * scale, th, 1.5 * scale);
        set_color(cr, cfg.dim, 0.6);
        cairo_fill(cr);
    }
    cairo_restore(cr);

    // find bar
    if (find_open) {
        Box f = find_box();
        rounded(cr, f.x + bw / 2, f.y + bw / 2, f.w - bw, f.h - bw, std::max(0.0, br - bw / 2));
        set_color(cr, cfg.field);
        cairo_fill_preserve(cr);
        if (bw > 0) {
            set_color(cr, has_focus ? cfg.accent : cfg.border, has_focus ? 0.9 : 1);
            cairo_set_line_width(cr, bw);
            cairo_stroke(cr);
        } else cairo_new_path(cr);
        char cnt[48];
        if (fq.empty()) cnt[0] = 0;
        else if (!find_hit) snprintf(cnt, sizeof cnt, "No match");
        else snprintf(cnt, sizeof cnt, "%d/%d%s", find_index, find_total, find_total >= 9999 ? "+" : "");
        pango_layout_set_text(count_lay, cnt, -1);
        int cw = 0, chh = 0;
        pango_layout_get_pixel_size(count_lay, &cw, &chh);
        double fy = f.y + std::round((f.h - small_h) / 2), fx = f.x + hpad;
        double qmax = f.w - 2 * hpad - (cw ? cw + hpad : 0);
        cairo_save(cr);
        cairo_rectangle(cr, fx - 2, f.y, std::max(0.0, qmax + 4), f.h);
        cairo_clip(cr);
        int qw = 0, qh = 0;
        pango_layout_get_pixel_size(find_lay, &qw, &qh);
        double qx = fx - std::max(0.0, qw - qmax + 2 * scale);  // keep the end of a long query in view
        if (fq.empty()) {
            set_color(cr, cfg.dim, 0.7);
            cairo_move_to(cr, fx, fy);
            pango_cairo_show_layout(cr, find_ph);
        }
        set_color(cr, cfg.fg);
        cairo_move_to(cr, qx, fy);
        pango_cairo_show_layout(cr, find_lay);
        if (has_focus && blink_on) {
            set_color(cr, cfg.accent);
            cairo_rectangle(cr, std::round(qx + qw), fy, std::max(1.0, std::round(1.5 * scale)), small_h);
            cairo_fill(cr);
        }
        cairo_restore(cr);
        if (cw) {
            set_color(cr, find_hit ? cfg.dim : cfg.error);
            cairo_move_to(cr, f.x + f.w - hpad - cw, fy);
            pango_cairo_show_layout(cr, count_lay);
        }
    }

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
        if (pinned) {  // pressed look: a small rounded square behind it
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
        if (pinned) {
            cairo_fill_preserve(cr);  // fills the head; the needle is an open line, stroked below
        }
        cairo_stroke(cr);
    }
    cairo_destroy(cr);

    cr = cairo_create(surf);
    cairo_set_source_surface(cr, back, 0, 0);
    cairo_set_operator(cr, CAIRO_OPERATOR_SOURCE);
    cairo_paint(cr);
    cairo_destroy(cr);
    cairo_surface_flush(surf);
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

// Center on the monitor under the pointer. Uses the height at its largest (max_lines), so the
// window grows downward from a fixed top while typing and never runs off the screen.
static void center_pos() {
    int mx, my, mw, mh;
    monitor_under_pointer(mx, my, mw, mh);
    double full = text_box_y() + cfg.max_lines * line_h + 2 * vpad + pad;
    win_x = mx + (mw - W) / 2;
    win_y = my + std::max(0, (int)((mh - std::min((double)mh, full)) / 2));
}

static void show() {
    if (visible) {
        activate();
        return;
    }
    sync_view();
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
    reset_blink();
}

// Forget a dragged position and center on the monitor under the pointer.
static void center_window() {
    user_pos = false;
    if (!visible) return;
    center_pos();
    set_size_hints();
    XMoveWindow(dpy, win, win_x, win_y);
}

// Unsynced saves sit in the page cache, which a crash or power cut would lose. So a sync follows
// at most this long after the first unsynced save (never one per keystroke).
static const double SYNC_DELAY_MS = 1000;
static double sync_at = 0;  // 0 = everything on disk is synced

static void save(bool sync) {
    if (sync) sync_at = 0;
    else if (sync_at == 0) sync_at = now_ms() + SYNC_DELAY_MS;
    save_refs.clear();
    for (auto &n : notes) save_refs.push_back({&n.text, n.cur});
    if (!save_notes(save_refs.data(), save_refs.size(), cur_note, pinned, save_buf, sync))
        DBG("could not save %s: %s\n", notes_path().c_str(), strerror(errno));
    else if (sync) DBG("saved and synced\n");
    state_dirty = false;
}

static void menu_close();

static void toggle_pin() {
    pinned = !pinned;
    save(false);
    need_redraw = true;
}

static void hide() {
    menu_close();
    if (!visible) return;
    find_open = false;  // the next show starts in the text
    XWithdrawWindow(dpy, win, scr);
    visible = mapped = has_focus = false;
    selecting = win_dragging = false;
    press_btn = hover_btn = HIT_NONE;
    save(true);
}

// ---------------------------------------------------------------- shortcuts

enum Action {
    ACT_HIDE, ACT_NEW_NOTE, ACT_DELETE_NOTE, ACT_RESTORE_NOTE, ACT_NEXT_NOTE, ACT_PREV_NOTE, ACT_MOVE_LEFT,
    ACT_MOVE_RIGHT, ACT_FIND, ACT_FIND_NEXT, ACT_FIND_PREV, ACT_COPY, ACT_COPY_LINE, ACT_CUT, ACT_PASTE, ACT_UNDO,
    ACT_REDO, ACT_SELECT_ALL, ACT_DEL_START, ACT_DEL_END, ACT_RELOAD, ACT_CENTER, ACT_PIN, ACT_EMPTY_DELETED, ACT_QUIT, ACT_COUNT
};

// Config name (key_<name>) and default shortcuts for each action.
static const struct {
    const char *name, *defaults;
} ACTIONS[ACT_COUNT] = {
    {"hide", "Escape"},
    {"new_note", "ctrl+n, ctrl+t"},
    {"delete_note", "ctrl+w"},
    {"restore_note", "ctrl+shift+t"},
    {"next_note", "ctrl+Tab, ctrl+Page_Down"},
    {"prev_note", "ctrl+shift+Tab, ctrl+Page_Up"},
    {"move_note_left", "ctrl+shift+Page_Up"},
    {"move_note_right", "ctrl+shift+Page_Down"},
    {"find", "ctrl+f"},
    {"find_next", "F3, ctrl+g"},
    {"find_prev", "shift+F3, ctrl+shift+g"},
    {"copy", "ctrl+c, ctrl+Insert"},
    {"copy_line", "ctrl+Return, ctrl+KP_Enter"},
    {"cut", "ctrl+x, shift+Delete"},
    {"paste", "ctrl+v, shift+Insert"},
    {"undo", "ctrl+z"},
    {"redo", "ctrl+shift+z, ctrl+y"},
    {"select_all", "ctrl+a"},
    {"delete_to_start", "ctrl+u"},
    {"delete_to_end", "ctrl+k"},
    {"reload", "ctrl+shift+r"},
    {"center", "ctrl+shift+0"},
    {"pin", "ctrl+p"},
    {"empty_deleted", ""},
    {"quit", ""},
};

struct Binding {
    unsigned mods;
    KeySym ks;
    int action;
};
static std::vector<Binding> bindings;
static const unsigned MOD_MASK = ControlMask | ShiftMask | Mod1Mask | Mod4Mask;

// Same key regardless of case, keypad vs. main block, or Shift+Tab's special keysym.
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

static void run_action(int a) {
    Note &n = cur();
    switch (a) {
    case ACT_HIDE:
        if (find_open) close_find();
        else hide();
        break;
    case ACT_NEW_NOTE: close_find(); new_note(); break;
    case ACT_DELETE_NOTE: close_find(); delete_note(); break;
    case ACT_RESTORE_NOTE: close_find(); restore_note(); break;
    case ACT_NEXT_NOTE: switch_note((cur_note + 1) % notes.size()); break;
    case ACT_PREV_NOTE: switch_note((cur_note + notes.size() - 1) % notes.size()); break;
    case ACT_MOVE_LEFT: move_note(-1); break;
    case ACT_MOVE_RIGHT: move_note(1); break;
    case ACT_FIND: open_find(); break;
    case ACT_FIND_NEXT: find_next(false); break;
    case ACT_FIND_PREV: find_next(true); break;
    case ACT_COPY: copy_line(false); break;
    case ACT_COPY_LINE: copy_line(cfg.copy_line_hides); break;
    case ACT_CUT:
        if (find_open) break;
        if (has_sel(n)) {
            own_selection(A_CLIPBOARD, sel_text(n));
            delete_sel(n);
        }
        break;
    case ACT_PASTE: request_paste(A_CLIPBOARD, find_open ? PASTE_FIND : PASTE_NOTE); break;
    case ACT_UNDO:
        if (!find_open) undo(n, false);
        break;
    case ACT_REDO:
        if (!find_open) undo(n, true);
        break;
    case ACT_SELECT_ALL:
        if (find_open) break;
        n.anchor = 0;
        n.cur = n.text.size();
        need_redraw = true;
        break;
    case ACT_DEL_START:
        if (find_open) fq.clear(), find_changed();
        else delete_range(n, line_start(n.text, n.cur), n.cur);
        break;
    case ACT_DEL_END:
        if (!find_open) delete_range(n, n.cur, line_end(n.text, n.cur));
        break;
    case ACT_RELOAD: reload_config(); break;
    case ACT_CENTER: center_window(); break;
    case ACT_PIN: toggle_pin(); break;
    case ACT_EMPTY_DELETED:  // deleted notes are gone for good: the file and Ctrl+Shift+T's list
        clear_deleted();
        trash.clear();
        trash.shrink_to_fit();
        need_redraw = true;
        break;
    case ACT_QUIT: quit_flag = 1; break;
    }
    need_redraw = true;
}

// ---------------------------------------------------------------- context menu
// A small popup (override-redirect window) opened by right-clicking the window.

static const struct {
    const char *label;
    int action;
    bool sep_after;
    bool danger;
} MENU[] = {
    {"Close", ACT_HIDE, false, false},
    {"Pinned", ACT_PIN, false, false},
    {"Center", ACT_CENTER, true, false},
    {"New note", ACT_NEW_NOTE, false, false},
    {"Find", ACT_FIND, false, false},
    {"Delete note", ACT_DELETE_NOTE, false, false},
    {"Restore deleted note", ACT_RESTORE_NOTE, false, false},
    {"Empty deleted notes", ACT_EMPTY_DELETED, true, true},
    {"Reload config", ACT_RELOAD, true, false},
    {"Quit qnote", ACT_QUIT, false, true},
};
static const int MENU_N = sizeof MENU / sizeof MENU[0];

static Window menu_win = 0;
static cairo_surface_t *menu_surf;
static bool menu_open = false, menu_moved = false;
static int menu_x, menu_y, menu_w, menu_h, menu_hover = -1, menu_press = -1, menu_ox, menu_oy;
static double m_item_h, m_sep_h, m_padx, m_pady;
static PangoLayout *menu_lays[MENU_N], *menu_hints[MENU_N];  // made when the menu opens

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
        return s + key;
    }
    return "";
}

static bool menu_have_deleted = false;  // checked when the menu opens, not on every redraw

static bool menu_disabled(int i) {
    if (MENU[i].action == ACT_RESTORE_NOTE) return trash.empty();
    if (MENU[i].action == ACT_EMPTY_DELETED) return !menu_have_deleted;
    if (MENU[i].action == ACT_NEW_NOTE) return cur().text.empty() || notes.size() >= MAX_NOTES;
    return false;
}

static double menu_check_w() { return std::round(small_h * 0.8) + std::round(8 * scale); }

static double menu_item_y(int i) {
    double y = m_pady;
    for (int k = 0; k < i; k++) y += m_item_h + (MENU[k].sep_after ? m_sep_h : 0);
    return y;
}

static int menu_item_at(int x, int y) {
    if (x < 0 || x >= menu_w) return -1;
    for (int i = 0; i < MENU_N; i++) {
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
    for (int i = 0; i < MENU_N; i++) {
        double y = menu_item_y(i);
        bool dis = menu_disabled(i), hov = i == menu_hover && !dis;
        if (hov) {
            rounded(cr, inset, y, menu_w - 2 * inset, m_item_h, std::min(r, m_item_h / 2) * 0.7);
            if (MENU[i].danger) set_color(cr, cfg.error, 0.22);
            else set_color(cr, cfg.sel);
            cairo_fill(cr);
        }
        double ty = y + std::round((m_item_h - small_h) / 2);
        if (dis) set_color(cr, cfg.dim, 0.7);
        else set_color(cr, MENU[i].danger && hov ? cfg.error : cfg.fg);
        cairo_move_to(cr, m_padx, ty);
        pango_cairo_show_layout(cr, menu_lays[i]);
        double hx = menu_w - m_padx;
        if (MENU[i].action == ACT_PIN) {  // a check box right after the label
            int lw = 0, lh = 0;
            pango_layout_get_pixel_size(menu_lays[i], &lw, &lh);
            double s = std::round(small_h * 0.8), bx = m_padx + lw + std::round(8 * scale),
                   by = std::round(y + (m_item_h - s) / 2);
            rounded(cr, bx + 0.5, by + 0.5, s - 1, s - 1, std::round(2 * scale));
            if (pinned) {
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
        if (MENU[i].sep_after && i < MENU_N - 1) {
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
    for (int i = 0; i < MENU_N; i++) {
        if (menu_lays[i]) g_object_unref(menu_lays[i]);
        if (menu_hints[i]) g_object_unref(menu_hints[i]);
        menu_lays[i] = menu_hints[i] = nullptr;
    }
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

static void menu_open_at(int rx, int ry) {
    menu_have_deleted = !trash.empty() || have_deleted();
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

    // measure
    free_menu_layouts();
    m_padx = std::round(12 * scale);
    m_pady = std::round(4 * scale);
    m_item_h = std::round(small_h + 2 * 5 * scale);
    m_sep_h = std::round(7 * scale);
    double maxw = 0;
    for (int i = 0; i < MENU_N; i++) {
        menu_lays[i] = pango_layout_new(pctx);
        pango_layout_set_font_description(menu_lays[i], small_font);
        pango_layout_set_text(menu_lays[i], MENU[i].label, -1);
        menu_hints[i] = pango_layout_new(pctx);
        pango_layout_set_font_description(menu_hints[i], small_font);
        std::string hint = shortcut_hint(MENU[i].action);
        pango_layout_set_text(menu_hints[i], hint.data(), (int)hint.size());
        int aw = 0, ah = 0, bw = 0, bh = 0;
        pango_layout_get_pixel_size(menu_lays[i], &aw, &ah);
        pango_layout_get_pixel_size(menu_hints[i], &bw, &bh);
        double cb = MENU[i].action == ACT_PIN ? menu_check_w() : 0;
        maxw = std::max(maxw, aw + (bw ? std::round(28 * scale) + bw : 0) + cb);
    }
    menu_w = (int)std::max(std::round(150 * scale), maxw + 2 * m_padx);
    menu_h = (int)std::round(menu_item_y(MENU_N) + m_pady);

    // place at the pointer, flipped to stay on the monitor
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
    selecting = false;
    XGrabPointer(dpy, menu_win, False, ButtonPressMask | ButtonReleaseMask | PointerMotionMask, GrabModeAsync,
                 GrabModeAsync, None, cur_arrow, last_time);
}

static void menu_activate(int i) {
    bool ok = i >= 0 && i < MENU_N && !menu_disabled(i);
    menu_close();
    if (!ok) return;
    run_action(MENU[i].action);
    need_redraw = true;
}

// Pointer events while the menu is open (the menu holds a pointer grab, so they all come here).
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
        for (int k = 0; k < MENU_N; k++) {  // skip disabled items
            menu_hover = menu_hover < 0 ? (d > 0 ? 0 : MENU_N - 1) : (menu_hover + d + MENU_N) % MENU_N;
            if (!menu_disabled(menu_hover)) break;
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

// ---------------------------------------------------------------- input

static void find_key(KeySym nk, unsigned mods, const char *buf, int len) {
    bool ctrl = mods & ControlMask, shift = mods & ShiftMask;
    switch (nk) {
    case XK_Escape: close_find(); return;
    case XK_Return:
    case XK_KP_Enter:
        if (!ctrl) {
            find_next(shift);
            return;
        }
        break;
    case XK_Down: find_next(false); return;
    case XK_Up: find_next(true); return;
    case XK_BackSpace:
        if (!fq.empty()) {
            size_t to = ctrl ? word_left(fq, fq.size()) : u8_prev(fq, fq.size());
            fq.resize(to);
            find_changed();
        }
        return;
    }
    for (auto &b : bindings)
        if (b.ks == nk && b.mods == mods) {
            run_action(b.action);
            return;
        }
    if (ctrl || (mods & Mod4Mask)) return;
    if (len > 0 && (unsigned char)buf[0] >= 0x20 && buf[0] != 0x7f) find_insert(buf);
}

static void on_key(XKeyEvent &ev) {
    char buf[256];
    KeySym ks = NoSymbol;
    Status st = 0;
    int len;
    if (xic) len = Xutf8LookupString(xic, &ev, buf, sizeof buf - 1, &ks, &st);
    else len = XLookupString(&ev, buf, sizeof buf - 1, &ks, nullptr);
    if (xic && st == XBufferOverflow) return;
    if (len < 0) len = 0;
    if (len > (int)sizeof buf - 1) len = (int)sizeof buf - 1;
    buf[len] = 0;
    if (menu_open) {
        menu_key(ks);
        return;
    }
    if (notes.empty()) return;
    reset_blink();

    unsigned mods = ev.state & MOD_MASK;
    bool ctrl = mods & ControlMask, shift = mods & ShiftMask;
    KeySym nk = norm_keysym(ks);
    // Unshifted key, so "ctrl+shift+0" matches although it arrives as ')'. Only with Shift held, and
    // never for the keypad: there the unshifted symbol is the NumLock-off one (KP_8 -> Up).
    KeySym base = (mods & ShiftMask) && !IsKeypadKey(ks) ? norm_keysym(XLookupKeysym(&ev, 0)) : nk;
    for (auto &b : bindings)
        if (b.ks == base && b.mods == mods && base != nk) {
            run_action(b.action);
            return;
        }
    if (find_open) {
        find_key(nk, mods, buf, len);
        return;
    }
    for (auto &b : bindings)
        if (b.ks == nk && b.mods == mods) {
            run_action(b.action);
            return;
        }
    // Alt+1..9: jump to that note (Alt+9: the last one, like browsers).
    if (mods == Mod1Mask && base >= XK_1 && base <= XK_9) {
        size_t i = base == XK_9 ? notes.size() - 1 : (size_t)(base - XK_1);
        if (i < notes.size()) switch_note(i);
        return;
    }

    Note &n = cur();
    // Cursor movement and deletion (fixed).
    switch (nk) {
    case XK_Left:
        if (has_sel(n) && !shift) move_cursor(n, std::min(n.cur, n.anchor), false);
        else move_cursor(n, ctrl ? word_left(n.text, n.cur) : u8_prev(n.text, n.cur), shift);
        goal_x = -1;
        return;
    case XK_Right:
        if (has_sel(n) && !shift) move_cursor(n, std::max(n.cur, n.anchor), false);
        else move_cursor(n, ctrl ? word_right(n.text, n.cur) : u8_next(n.text, n.cur), shift);
        goal_x = -1;
        return;
    case XK_Up:
    case XK_Down: {
        if (ctrl) {  // scroll without moving the cursor
            n.scroll += (nk == XK_Up ? -1 : 1) * line_h;
            clamp_scroll(n);
            return;
        }
        size_t to = line_move(nk == XK_Up ? -1 : 1);
        double g = goal_x;
        move_cursor(n, to, shift);
        goal_x = g;
        return;
    }
    case XK_Page_Up:
    case XK_Page_Down: {
        int lines = std::max(1, (int)(view_h() / line_h) - 1);
        size_t save_cur = n.cur;
        for (int i = 0; i < lines; i++) {
            size_t to = line_move(nk == XK_Page_Up ? -1 : 1);
            if (to == n.cur) break;
            n.cur = to;
        }
        size_t to = n.cur;
        n.cur = save_cur;
        double g = goal_x;
        move_cursor(n, to, shift);
        goal_x = g;
        return;
    }
    case XK_Home: {
        size_t a, b;
        visual_line_bounds(n.cur, a, b);
        move_cursor(n, ctrl ? 0 : a, shift);
        goal_x = -1;
        return;
    }
    case XK_End: {
        size_t a, b;
        visual_line_bounds(n.cur, a, b);
        move_cursor(n, ctrl ? n.text.size() : b, shift);
        goal_x = -1;
        return;
    }
    case XK_BackSpace:
        if (has_sel(n)) delete_sel(n);
        else delete_range(n, ctrl ? word_left(n.text, n.cur) : u8_prev(n.text, n.cur), n.cur);
        return;
    case XK_Delete:
        if (has_sel(n)) delete_sel(n);
        else delete_range(n, n.cur, ctrl ? word_right(n.text, n.cur) : u8_next(n.text, n.cur));
        return;
    case XK_Return:
    case XK_KP_Enter:
        if (!ctrl && !(mods & (Mod1Mask | Mod4Mask))) insert_text(n, "\n", EK_TYPE);
        return;
    case XK_Tab:
        if (!mods) insert_text(n, "\t", EK_TYPE);
        return;
    }

    if (ctrl || (mods & Mod4Mask)) return;  // unbound shortcut: don't type it
    if (len > 0 && (unsigned char)buf[0] >= 0x20 && buf[0] != 0x7f) insert_text(n, std::string(buf, (size_t)len), EK_TYPE);
}

static int hit(int x, int y) {
    auto near = [&](Box r) { return x >= r.x - 3 && x < r.x + r.w + 3 && y >= r.y - 3 && y < r.y + r.h + 3; };
    if (cfg.close_button && near(close_rect())) return HIT_CLOSE;
    if (cfg.pin_button && near(pin_rect())) return HIT_PIN;
    if (cfg.tabs && y >= strip_y() && y < strip_y() + tab_h)
        for (auto &c : chips)
            if (x >= c.x && x < c.x + c.w) {
                if (is_tab(c.hit) && x >= c.x + c.w - chip_px - tab_x_size() - 3) return c.hit - HIT_TAB0 + HIT_TABX0;
                return c.hit;
            }
    return HIT_NONE;
}

static size_t index_at(int x, int y) {
    Box b = text_box();
    return index_at_content(x - b.x - hpad, y - b.y - vpad + cur().scroll);
}

static void set_cursor_shape(Cursor c) {
    if (c == cur_current) return;
    XDefineCursor(dpy, win, c);
    cur_current = c;
}

static void on_button_press(XButtonEvent &e) {
    int h = hit(e.x, e.y);
    Box b = text_box();
    if (e.button == Button4 || e.button == Button5) {
        int dir = e.button == Button4 ? -1 : 1;
        if (is_tab(h) || is_tab_x(h) || h == HIT_LEFT || h == HIT_RIGHT || h == HIT_PLUS) {  // wheel over the tabs: switch
            switch_note((size_t)((long)cur_note + (long)notes.size() + dir) % notes.size());
            return;
        }
        Note &n = cur();
        n.scroll += dir * 3 * line_h;
        clamp_scroll(n);
        need_redraw = true;
        return;
    }
    if (e.button == Button3) {
        if (cfg.context_menu && h != HIT_CLOSE && h != HIT_PIN) menu_open_at(e.x_root, e.y_root);
        return;
    }
    if (e.button == Button2 && (is_tab(h) || is_tab_x(h))) {  // middle-click a tab: delete it, like browsers
        close_find();
        delete_note_at((size_t)(is_tab(h) ? h - HIT_TAB0 : h - HIT_TABX0));
        hover_btn = HIT_NONE;
        return;
    }
    if (e.button == Button1 && h != HIT_NONE) {
        press_btn = h;
        need_redraw = true;
        return;
    }
    bool in_text = b.contains(e.x, e.y);
    if (e.button == Button2) {
        if (in_text) {
            if (find_open) close_find();
            Note &n = cur();
            n.cur = n.anchor = index_at(e.x, e.y);
            request_paste(XA_PRIMARY, PASTE_NOTE);
        } else if (find_open && find_box().contains(e.x, e.y))
            request_paste(XA_PRIMARY, PASTE_FIND);
        return;
    }
    if (e.button != Button1) return;
    if (!in_text) {
        if (find_open && find_box().contains(e.x, e.y)) return;
        // background: start moving the window
        Window child;
        XTranslateCoordinates(dpy, win, root, 0, 0, &drag_win_x, &drag_win_y, &child);
        drag_root_x = e.x_root;
        drag_root_y = e.y_root;
        win_dragging = true;
        set_cursor_shape(cur_move);
        return;
    }
    if (find_open) close_find();
    Note &n = cur();
    double t = now_ms();
    if (t - last_click_t < 400 && std::abs(e.x - last_click_x) < 5 && std::abs(e.y - last_click_y) < 5)
        click_count = click_count % 3 + 1;
    else click_count = 1;
    last_click_t = t, last_click_x = e.x, last_click_y = e.y;
    size_t i = index_at(e.x, e.y);
    goal_x = -1;
    if (click_count == 2) {  // word
        size_t a = i, z = i;
        size_t probe = i < n.text.size() ? i : u8_prev(n.text, i);
        if (!n.text.empty() && char_class(n.text, probe) != 3) {
            int c = char_class(n.text, probe);
            a = probe, z = u8_next(n.text, probe);
            while (a > 0 && char_class(n.text, u8_prev(n.text, a)) == c) a = u8_prev(n.text, a);
            while (z < n.text.size() && char_class(n.text, z) == c) z = u8_next(n.text, z);
        }
        n.anchor = a, n.cur = z;
        if (has_sel(n)) own_selection(XA_PRIMARY, sel_text(n));
    } else if (click_count == 3) {  // the whole line
        n.anchor = line_start(n.text, i);
        n.cur = line_end(n.text, i);
        if (has_sel(n)) own_selection(XA_PRIMARY, sel_text(n));
    } else {
        n.cur = i;
        if (!(e.state & ShiftMask)) n.anchor = i;
        selecting = true;
    }
    if (!n.undo.empty()) n.undo.back().kind = EK_NONE;
    reset_blink();
}

static void on_motion(XMotionEvent &e) {
    if (win_dragging) {  // applied once per event batch, see main loop
        win_x = drag_win_x + (e.x_root - drag_root_x);
        win_y = drag_win_y + (e.y_root - drag_root_y);
        move_pending = true;
        return;
    }
    if (selecting) {
        Note &n = cur();
        Box b = text_box();
        if (e.y < b.y) n.scroll -= line_h / 2;
        if (e.y > b.y + b.h) n.scroll += line_h / 2;
        clamp_scroll(n);
        size_t i = index_at(e.x, e.y);
        if (i != n.cur) {
            n.cur = i;
            need_redraw = true;
        }
        return;
    }
    int h = hit(e.x, e.y);
    if (h != hover_btn) {
        hover_btn = h;
        need_redraw = true;
    }
    bool in_text = text_box().contains(e.x, e.y) || (find_open && find_box().contains(e.x, e.y));
    set_cursor_shape(h != HIT_NONE ? cur_hand : in_text ? cur_text : cur_move);
}

static void on_button_release(XButtonEvent &e) {
    if (e.button != Button1) return;
    if (win_dragging) {
        win_dragging = false;
        if (win_x != drag_win_x || win_y != drag_win_y) user_pos = true;
        return;
    }
    if (press_btn != HIT_NONE) {
        int b = press_btn, h = hit(e.x, e.y);
        press_btn = HIT_NONE;
        need_redraw = true;
        if (b != h) return;
        if (b == HIT_CLOSE) hide();
        else if (b == HIT_PIN) toggle_pin();
        else if (b == HIT_PLUS) run_action(ACT_NEW_NOTE);
        else if (b == HIT_LEFT) run_action(ACT_PREV_NOTE);
        else if (b == HIT_RIGHT) run_action(ACT_NEXT_NOTE);
        else if (is_tab(b) && (size_t)(b - HIT_TAB0) < notes.size()) {
            close_find();
            switch_note((size_t)(b - HIT_TAB0));
        } else if (is_tab_x(b) && (size_t)(b - HIT_TABX0) < notes.size()) {
            close_find();
            delete_note_at((size_t)(b - HIT_TABX0));
            hover_btn = HIT_NONE;
        }
        return;
    }
    if (selecting) {
        selecting = false;
        if (has_sel(cur())) own_selection(XA_PRIMARY, sel_text(cur()));
    }
}

static void on_selection_notify(XSelectionEvent &e) {
    if (e.property != A_QN_SEL || paste_to == PASTE_NONE) {
        if (e.property == None && e.target == A_UTF8 && !paste_tried_string && paste_to != PASTE_NONE) {
            paste_tried_string = true;  // owner does not speak UTF8_STRING: try plain STRING
            XConvertSelection(dpy, e.selection, XA_STRING, A_QN_SEL, win, e.time);
        } else paste_to = PASTE_NONE;
        return;
    }
    Atom type;
    int fmt;
    unsigned long n = 0, after = 0;
    unsigned char *data = nullptr;
    // Up to 4 MiB (the length is in 32-bit units); a note holds 1 MiB at most anyway.
    incr_stop();
    if (XGetWindowProperty(dpy, win, A_QN_SEL, 0, 1 << 20, True, AnyPropertyType, &type, &fmt, &n, &after, &data) !=
        Success)
        data = nullptr, type = None;
    if (type == A_INCR) {  // deleting the property (done above) asks the owner for the first chunk
        incr_active = true;
        incr_deadline = now_ms() + 3000;
    } else if (data && fmt == 8) paste_text(std::string((char *)data, n));
    else paste_to = PASTE_NONE;
    if (data) XFree(data);
}

static void on_property_notify(XPropertyEvent &e) {
    if (!incr_active || e.atom != A_QN_SEL || e.state != PropertyNewValue) return;
    Atom type;
    int fmt;
    unsigned long n = 0, after = 0;
    unsigned char *data = nullptr;
    if (XGetWindowProperty(dpy, win, A_QN_SEL, 0, 1 << 20, True, AnyPropertyType, &type, &fmt, &n, &after, &data) !=
            Success ||
        !data) {
        incr_stop();
        paste_to = PASTE_NONE;
        return;
    }
    if (fmt == 8 && n > 0) {
        if (incr_buf.size() < INCR_MAX) incr_buf.append((char *)data, std::min((size_t)n, INCR_MAX - incr_buf.size()));
        incr_deadline = now_ms() + 3000;
    } else if (n == 0) {  // an empty chunk ends the transfer
        std::string text;
        text.swap(incr_buf);
        incr_stop();
        paste_text(text);
    }
    XFree(data);
}

// ---------------------------------------------------------------- setup

static int x_error(Display *, XErrorEvent *e) {
    DBG("X error %d req %d.%d res 0x%lx\n", e->error_code, e->request_code, e->minor_code, e->resourceid);
    return 0;
}

static int x_io_error(Display *) {
    DBG("exit: X connection lost\n");
    save(true);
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

static PangoLayout *new_layout(PangoFontDescription *f, const char *text) {
    PangoLayout *l = pango_layout_new(pctx);
    pango_layout_set_font_description(l, f);
    if (text) pango_layout_set_text(l, text, -1);
    return l;
}

static void setup_fonts() {
    if (fdesc) pango_font_description_free(fdesc);
    if (small_font) pango_font_description_free(small_font);
    fdesc = pango_font_description_from_string(cfg.font.c_str());
    if (pango_font_description_get_size(fdesc) <= 0) pango_font_description_set_size(fdesc, 10 * PANGO_SCALE);
    small_font = pango_font_description_copy(fdesc);
    pango_font_description_set_size(small_font, std::max(PANGO_SCALE, (int)(pango_font_description_get_size(fdesc) * 0.92)));
    compute_metrics();
    for (PangoLayout **l : {&placeholder, &find_lay, &find_ph, &count_lay})
        if (*l) g_object_unref(*l), *l = nullptr;
    paras_clear();  // re-laid out with the new font and width
    placeholder = new_layout(fdesc, "Type a note…");
    find_lay = new_layout(small_font, fq.c_str());
    pango_layout_set_single_paragraph_mode(find_lay, TRUE);
    find_ph = new_layout(small_font, "Find in all notes…");
    count_lay = new_layout(small_font, "");
    for (auto &n : notes) {
        free_note(n);
        n.title_dirty = true;
    }
}

static void setup_x() {
    dpy = XOpenDisplay(nullptr);
    if (!dpy) {
        fprintf(stderr, "qnoted: cannot open display\n");
        exit(1);
    }
    XSetErrorHandler(x_error);
    XSetIOErrorHandler(x_io_error);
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
    ATOM(A_QN_SEL, "QNOTE_SELECTION");
    ATOM(A_NET_PID, "_NET_WM_PID");
    ATOM(A_NET_DESKTOP, "_NET_WM_DESKTOP");
    ATOM(A_INCR, "INCR");
#undef ATOM

    cairo_font_options_t *fo = cairo_font_options_create();
    read_xresources(fo);
    PangoFontMap *fm = pango_cairo_font_map_get_default();
    pctx = pango_font_map_create_context(fm);
    pango_cairo_context_set_resolution(pctx, dpi);
    pango_cairo_context_set_font_options(pctx, fo);
    cairo_font_options_destroy(fo);
    setup_fonts();

    XSetWindowAttributes wa{};
    wa.background_pixel = bg_pixel(cfg.bg);
    wa.border_pixel = 0;
    wa.colormap = cmap;
    wa.event_mask = KeyPressMask | ButtonPressMask | ButtonReleaseMask | PointerMotionMask | ExposureMask | PropertyChangeMask |
                    StructureNotifyMask | FocusChangeMask | LeaveWindowMask;
    win = XCreateWindow(dpy, root, 0, 0, W, H, 0, depth, InputOutput, visual,
                        CWBackPixel | CWBorderPixel | CWColormap | CWEventMask, &wa);

    XClassHint ch{(char *)"qnote", (char *)"QNote"};
    XWMHints wmh{};
    wmh.flags = InputHint | StateHint;
    wmh.input = True;
    wmh.initial_state = NormalState;
    XSetWMProperties(dpy, win, nullptr, nullptr, nullptr, 0, nullptr, &wmh, &ch);
    XStoreName(dpy, win, "qnote");
    XChangeProperty(dpy, win, A_NET_NAME, A_UTF8, 8, PropModeReplace, (const unsigned char *)"qnote", 5);
    XSetWMProtocols(dpy, win, &A_WM_DELETE, 1);
    XChangeProperty(dpy, win, A_NET_TYPE, XA_ATOM, 32, PropModeReplace, (unsigned char *)&A_NET_TYPE_DIALOG, 1);
    long motif[5] = {2, 0, 0, 0, 0};  // flags = decorations, decorations = none
    XChangeProperty(dpy, win, A_MOTIF, A_MOTIF, 32, PropModeReplace, (unsigned char *)motif, 5);
    long pid = getpid();
    XChangeProperty(dpy, win, A_NET_PID, XA_CARDINAL, 32, PropModeReplace, (unsigned char *)&pid, 1);

    cur_text = XCreateFontCursor(dpy, XC_xterm);
    cur_arrow = XCreateFontCursor(dpy, XC_left_ptr);
    cur_hand = XCreateFontCursor(dpy, XC_hand2);
    cur_move = XCreateFontCursor(dpy, XC_fleur);
    set_cursor_shape(cur_text);

    // Input method, for dead keys and compose.
    XSetLocaleModifiers("");
    xim = XOpenIM(dpy, nullptr, nullptr, nullptr);
    if (!xim) {
        XSetLocaleModifiers("@im=none");
        xim = XOpenIM(dpy, nullptr, nullptr, nullptr);
    }
    if (xim)
        xic = XCreateIC(xim, XNInputStyle, XIMPreeditNothing | XIMStatusNothing, XNClientWindow, win, XNFocusWindow,
                        win, nullptr);
    if (xic) {
        long fev = 0;
        XGetICValues(xic, XNFilterEvents, &fev, nullptr);
        XSelectInput(dpy, win, wa.event_mask | fev);
    }

    int sev, serr;
    have_shape = XShapeQueryExtension(dpy, &sev, &serr);
    if (argb) shape_kind = ShapeInput;
    surf = cairo_xlib_surface_create(dpy, win, visual, W, H);
}

static void restore_notes() {
    SavedNotes s;
    if (load_notes(s))
        for (auto &sn : s.notes) notes.push_back(make_note(std::move(sn.text), sn.cursor));
    if (notes.empty()) notes.push_back(make_note("", 0));
    cur_note = std::min(s.current, notes.size() - 1);
    pinned = s.pinned >= 0 ? s.pinned == 1 : cfg.pinned;
    for (auto &n : notes) update_title(n);
    sync_view();
    H = window_height();
}

// omarchy_theme: watch the folder holding the current Omarchy theme. `omarchy theme set` replaces
// its "theme" folder and rewrites "theme.name", so either one means new colors.
// On a fresh install that folder may not exist yet. Then the closest existing parent is watched
// for the next folder down, and the watch moves down as each one appears.
static int theme_fd = -1, theme_wd = -1;
static std::string theme_wait;      // name awaited in the watched parent ("" = watching the theme folder)
static double theme_reload_at = 0;  // reload colors at this time (ms), 0 = nothing pending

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
        theme_reload_at = now_ms() + 200;  // the theme may have landed before the new watch was set
    }
}

// New theme colors only: no layout change, so the window stays where it is.
static void reload_theme_colors() {
    Config c = load_config();
    cfg.bg = c.bg, cfg.field = c.field, cfg.border = c.border, cfg.fg = c.fg;
    cfg.dim = c.dim, cfg.accent = c.accent, cfg.sel = c.sel, cfg.error = c.error;
    cfg.border_focused = c.border_focused;
    XSetWindowBackground(dpy, win, bg_pixel(cfg.bg));
    need_redraw = true;
    if (menu_open) menu_redraw();
}

static void reload_config() {
    menu_close();
    int cx = win_x + W / 2;
    cfg = load_config();
    build_bindings();
    setup_fonts();
    for (auto &n : notes) update_title(n);
    XSetWindowBackground(dpy, win, bg_pixel(cfg.bg));
    sync_view();
    H = window_height();
    if (visible) {  // keep it where it was (same top, same horizontal center)
        win_x = cx - W / 2;
        set_size_hints();
        XMoveResizeWindow(dpy, win, win_x, win_y, W, H);
    }
    if (surf) cairo_xlib_surface_set_size(surf, W, H);
    apply_shape();
    scroll_to_cursor();
    need_redraw = true;
    watch_theme();
}

// Free everything at exit, so leak checkers only see what the libraries keep for themselves.
static void cleanup() {
    menu_close();
    free_menu_layouts();
    for (auto &n : notes) free_note(n);
    notes.clear();
    paras_clear();
    for (PangoLayout **l : {&placeholder, &find_lay, &find_ph, &count_lay})
        if (*l) g_object_unref(*l), *l = nullptr;
    if (fdesc) pango_font_description_free(fdesc);
    if (small_font) pango_font_description_free(small_font);
    fdesc = small_font = nullptr;
    if (pctx) g_object_unref(pctx);
    pctx = nullptr;
    pango_cairo_font_map_set_default(nullptr);  // drops the font map and the fonts it caches
    if (back) cairo_surface_destroy(back);
    if (surf) cairo_surface_destroy(surf);
    if (menu_surf) cairo_surface_destroy(menu_surf);
    back = surf = menu_surf = nullptr;
    if (xic) XDestroyIC(xic);
    if (xim) XCloseIM(xim);
    if (theme_fd >= 0) close(theme_fd);
    for (Cursor c : {cur_text, cur_arrow, cur_hand, cur_move}) XFreeCursor(dpy, c);
    if (menu_win) XDestroyWindow(dpy, menu_win);
    XDestroyWindow(dpy, win);
    if (argb) XFreeColormap(dpy, cmap);
    XCloseDisplay(dpy);
    FcFini();  // fontconfig's caches, so leak checkers only report real leaks
}

static void handle_command(const char *c) {
    DBG("command %s (visible %d focus %d)\n", c, visible, has_focus);
    if (!strcmp(c, "show")) show();
    else if (!strcmp(c, "hide")) hide();
    else if (!strcmp(c, "toggle")) {
        if (visible && has_focus) hide();
        else show();
    } else if (!strcmp(c, "new")) {
        show();
        close_find();
        if (!cur().text.empty()) {
            if (notes.back().text.empty()) switch_note(notes.size() - 1);
            else {
                cur_note = notes.size() - 1;
                new_note();
            }
        }
    } else if (!strcmp(c, "quit")) quit_flag = 1;
    else if (!strcmp(c, "reload")) reload_config();
}

int main(int argc, char **argv) {
    const char *start_cmd = nullptr;
    for (int i = 1; i < argc; i++) {
        std::string a = argv[i];
        if (a == "--show") start_cmd = "show";
        else if (a == "--new") start_cmd = "new";
        else if (a == "-h" || a == "--help") {
            puts("usage: qnoted [--show|--new]\nThe qnote background process. Use the `qnote` command to show/hide it.");
            return 0;
        }
    }

    // One daemon per user. If one is already running, hand the command over.
    int sock = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    sockaddr_un addr;
    socklen_t alen = qn_sock_addr(&addr);
    if (sock < 0 || bind(sock, (sockaddr *)&addr, alen) != 0) {
        if (start_cmd) {
            int c = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC, 0);
            if (c >= 0) {
                sendto(c, start_cmd, strlen(start_cmd), 0, (sockaddr *)&addr, alen);
                close(c);
            }
        }
        return 0;
    }

    setlocale(LC_ALL, "");
    signal(SIGPIPE, SIG_IGN);
    struct sigaction sa {};
    sa.sa_handler = on_signal;
    sigaction(SIGTERM, &sa, nullptr);
    sigaction(SIGINT, &sa, nullptr);
    sigaction(SIGHUP, &sa, nullptr);

    cfg = load_config();
    build_bindings();
    setup_x();
    restore_notes();
    watch_theme();
    if (start_cmd) handle_command(start_cmd);
    XFlush(dpy);

    int xfd = ConnectionNumber(dpy);
    while (!quit_flag) {
        while (XPending(dpy)) {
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
                has_focus = true;
                if (xic) XSetICFocus(xic);
                reset_blink();
                break;
            case FocusOut:
                if (ev.xfocus.mode == NotifyGrab || ev.xfocus.detail == NotifyInferior ||
                    ev.xfocus.detail == NotifyPointer)
                    break;
                has_focus = false;
                menu_close();
                if (xic) XUnsetICFocus(xic);
                need_redraw = true;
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
                if (hover_btn != HIT_NONE) {
                    hover_btn = HIT_NONE;
                    need_redraw = true;
                }
                break;
            case ClientMessage:
                if (ev.xclient.message_type == A_WM_PROTOCOLS && (Atom)ev.xclient.data.l[0] == A_WM_DELETE) hide();
                break;
            case SelectionRequest: handle_selection_request(ev.xselectionrequest); break;
            case SelectionClear: break;
            case SelectionNotify: on_selection_notify(ev.xselection); break;
            case PropertyNotify: on_property_notify(ev.xproperty); break;
            case MappingNotify: XRefreshKeyboardMapping(&ev.xmapping); break;
            }
        }

        if (move_pending) {
            move_pending = false;
            set_size_hints();
            XMoveWindow(dpy, win, win_x, win_y);
        }
        if (state_dirty) save(false);
        if (sync_at > 0 && now_ms() >= sync_at) save(true);

        double t = now_ms();
        if (has_focus && visible && t >= next_blink) {
            blink_on = !blink_on;
            next_blink = t + 530;
            need_redraw = true;
        }
        if (flash_until > 0 && t >= flash_until) {
            flash_until = 0;
            need_redraw = true;
        }
        if (incr_active && t >= incr_deadline) {  // the owner stopped sending
            incr_stop();
            paste_to = PASTE_NONE;
        }
        if (theme_reload_at > 0 && t >= theme_reload_at) {
            theme_reload_at = 0;
            reload_theme_colors();
        }
        if (need_redraw && visible && mapped) redraw();
        XFlush(dpy);
        // Round trips above (pointer queries, selection owner checks) can read events into Xlib's
        // queue; the socket is then quiet, so poll() would sleep on them. Handle them first.
        if (XEventsQueued(dpy, QueuedAlready) > 0) continue;

        int timeout = -1;
        if (has_focus && visible) timeout = std::max(0, (int)(next_blink - t) + 1);
        auto until = [&](double at) {
            int ms = std::max(0, (int)(at - t) + 1);
            timeout = timeout < 0 ? ms : std::min(timeout, ms);
        };
        if (flash_until > 0) until(flash_until);
        if (incr_active) until(incr_deadline);
        if (sync_at > 0) until(sync_at);
        if (theme_reload_at > 0) until(theme_reload_at);

        pollfd fds[3] = {{xfd, POLLIN, 0}, {sock, POLLIN, 0}, {theme_fd, POLLIN, 0}};
        int n = poll(fds, theme_fd >= 0 ? 3 : 2, timeout);
        if (n < 0 && errno != EINTR) {
            DBG("exit: poll: %s\n", strerror(errno));
            break;
        }
        if (n <= 0) continue;
        if (theme_fd >= 0 && (fds[2].revents & POLLIN)) read_theme_events();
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
    save(true);
    cleanup();
    return 0;
}
