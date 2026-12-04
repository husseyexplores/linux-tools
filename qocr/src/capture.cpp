#include "capture.h"

#include "util.h"

#include <X11/Xatom.h>
#include <X11/Xutil.h>
#include <X11/cursorfont.h>
#include <X11/keysym.h>
#include <cairo-xlib.h>
#include <pango/pangocairo.h>

#include <algorithm>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <poll.h>
#include <unistd.h>
#include <vector>

// ---------------------------------------------------------------- PNG / pixels

struct PngReader {
    const std::string *data;
    size_t pos;
};

static cairo_status_t png_read(void *closure, unsigned char *buf, unsigned int len) {
    auto *r = (PngReader *)closure;
    if (r->pos + len > r->data->size()) return CAIRO_STATUS_READ_ERROR;
    memcpy(buf, r->data->data() + r->pos, len);
    r->pos += len;
    return CAIRO_STATUS_SUCCESS;
}

// Any cairo image -> ARGB32 (what the OCR code expects), or null.
static cairo_surface_t *to_argb(cairo_surface_t *s) {
    if (!s || cairo_surface_status(s) != CAIRO_STATUS_SUCCESS) {
        if (s) cairo_surface_destroy(s);
        return nullptr;
    }
    if (cairo_image_surface_get_format(s) == CAIRO_FORMAT_ARGB32) return s;
    int w = cairo_image_surface_get_width(s), h = cairo_image_surface_get_height(s);
    cairo_surface_t *o = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, w, h);
    cairo_t *cr = cairo_create(o);
    cairo_set_source_rgb(cr, 1, 1, 1);
    cairo_paint(cr);
    cairo_set_source_surface(cr, s, 0, 0);
    cairo_paint(cr);
    cairo_destroy(cr);
    cairo_surface_destroy(s);
    return o;
}

static cairo_surface_t *png_from_memory(const std::string &data) {
    if (data.size() < 8 || memcmp(data.data(), "\x89PNG", 4) != 0) return nullptr;
    PngReader r{&data, 0};
    return to_argb(cairo_image_surface_create_from_png_stream(png_read, &r));
}

CaptureStatus capture_file(const std::string &path, Capture &out) {
    std::string data;
    if (path == "-") {
        char buf[65536];
        ssize_t n;
        while ((n = read(0, buf, sizeof buf)) > 0) data.append(buf, (size_t)n);
    } else if (!read_file(path, data)) {
        out.error = "cannot read " + path;
        return CAP_FAIL;
    }
    out.img = png_from_memory(data);
    if (!out.img) {
        out.error = "not a PNG image: " + path;
        return CAP_FAIL;
    }
    return CAP_OK;
}

static cairo_surface_t *ximage_to_surface(XImage *xi) {
    cairo_surface_t *s = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, xi->width, xi->height);
    cairo_surface_flush(s);
    unsigned char *dst = cairo_image_surface_get_data(s);
    int stride = cairo_image_surface_get_stride(s);
    bool fast = xi->bits_per_pixel == 32 && xi->red_mask == 0xff0000 && xi->green_mask == 0xff00 &&
                xi->blue_mask == 0xff && xi->byte_order == LSBFirst;
    for (int y = 0; y < xi->height; y++) {
        auto *row = (uint32_t *)(dst + (size_t)y * stride);
        if (fast) {
            auto *src = (const uint32_t *)(xi->data + (size_t)y * xi->bytes_per_line);
            for (int x = 0; x < xi->width; x++) row[x] = 0xff000000u | (src[x] & 0xffffff);
            continue;
        }
        for (int x = 0; x < xi->width; x++) {  // any other layout: slow but correct
            unsigned long p = XGetPixel(xi, x, y);
            auto chan = [&](unsigned long mask) -> uint32_t {
                if (!mask) return 0;
                int shift = __builtin_ctzl(mask);
                unsigned long m = mask >> shift, v = (p & mask) >> shift;
                return (uint32_t)(v * 255 / m);
            };
            row[x] = 0xff000000u | chan(xi->red_mask) << 16 | chan(xi->green_mask) << 8 | chan(xi->blue_mask);
        }
    }
    cairo_surface_mark_dirty(s);
    return s;
}

// ---------------------------------------------------------------- X11 selector

namespace {

struct Selector {
    const Config &cfg;
    Display *dpy = nullptr;
    int scr = 0, SW = 0, SH = 0;
    Window root = 0, win = 0;
    Visual *visual = nullptr;
    Pixmap shot = 0, dim = 0, buf = 0;
    GC gc = 0;
    cairo_surface_t *buf_surf = nullptr;
    PangoContext *pctx = nullptr;
    PangoFontDescription *font = nullptr;
    double scale = 1;
    std::vector<Rect> wins;  // top-level windows on screen, topmost first
    bool dragging = false;
    int ax = 0, ay = 0, px = 0, py = 0;
    Rect drawn;  // what the last frame covered beyond the dimmed backdrop

    explicit Selector(const Config &c) : cfg(c) {}

    Rect current() const {
        if (dragging) {
            int x0 = std::min(ax, px), y0 = std::min(ay, py);
            return {x0, y0, std::abs(px - ax) + 1, std::abs(py - ay) + 1};
        }
        return hover_at(px, py);
    }

    Rect hover_at(int x, int y) const {
        for (auto &r : wins)
            if (r.contains(x, y)) {
                if (r.w >= SW && r.h >= SH) return monitor_at(dpy, x, y);  // the desktop: use the monitor
                return r;
            }
        return monitor_at(dpy, x, y);
    }

    // The application window inside a window manager frame: the one with WM_STATE.
    Window client_of(Window w, Atom wm_state, int depth = 0) {
        Atom type;
        int fmt;
        unsigned long n, after;
        unsigned char *data = nullptr;
        if (XGetWindowProperty(dpy, w, wm_state, 0, 0, False, AnyPropertyType, &type, &fmt, &n, &after, &data) ==
                Success &&
            type != None) {
            if (data) XFree(data);
            return w;
        }
        if (data) XFree(data);
        if (depth >= 3) return None;
        Window rr, pr, *kids = nullptr;
        unsigned nk = 0;
        Window found = None;
        if (XQueryTree(dpy, w, &rr, &pr, &kids, &nk))
            for (unsigned i = 0; i < nk && !found; i++) found = client_of(kids[i], wm_state, depth + 1);
        if (kids) XFree(kids);
        return found;
    }

    // Panels, docks and the desktop aren't something to pick: Plank, for one, keeps a
    // full-width transparent window over the dock area even while the dock is hidden.
    bool skip_window(Window w) {
        static Atom wm_state = XInternAtom(dpy, "WM_STATE", False);
        static Atom wtype = XInternAtom(dpy, "_NET_WM_WINDOW_TYPE", False);
        static Atom dock = XInternAtom(dpy, "_NET_WM_WINDOW_TYPE_DOCK", False);
        static Atom desktop = XInternAtom(dpy, "_NET_WM_WINDOW_TYPE_DESKTOP", False);
        Window c = client_of(w, wm_state);
        if (!c) c = w;
        Atom type;
        int fmt;
        unsigned long n = 0, after;
        unsigned char *data = nullptr;
        bool skip = false;
        if (XGetWindowProperty(dpy, c, wtype, 0, 16, False, XA_ATOM, &type, &fmt, &n, &after, &data) == Success &&
            data && fmt == 32)
            for (unsigned long i = 0; i < n; i++) {
                Atom t = ((Atom *)data)[i];
                if (t == dock || t == desktop) skip = true;
            }
        if (data) XFree(data);
        return skip;
    }

    void list_windows() {
        Window rr, pr, *kids = nullptr;
        unsigned n = 0;
        if (!XQueryTree(dpy, root, &rr, &pr, &kids, &n)) return;
        Rect screen{0, 0, SW, SH};
        for (int i = (int)n - 1; i >= 0; i--) {  // XQueryTree lists bottom to top
            XWindowAttributes a;
            if (!XGetWindowAttributes(dpy, kids[i], &a)) continue;
            if (a.map_state != IsViewable || a.c_class != InputOutput || a.width < 8 || a.height < 8) continue;
            if (a.override_redirect || skip_window(kids[i])) {  // menus, tooltips, panels, docks
                DBG("skip window 0x%lx %dx%d+%d+%d\n", kids[i], a.width, a.height, a.x, a.y);
                continue;
            }
            Rect r = rect_intersect({a.x, a.y, a.width + 2 * a.border_width, a.height + 2 * a.border_width}, screen);
            if (!r.empty()) wins.push_back(r);
            DBG("window %dx%d+%d+%d\n", r.w, r.h, r.x, r.y);
        }
        if (kids) XFree(kids);
    }

    PangoLayout *text_layout(const std::string &s, double size_factor) {
        PangoLayout *l = pango_layout_new(pctx);
        PangoFontDescription *f = pango_font_description_copy(font);
        pango_font_description_set_size(f, (int)(pango_font_description_get_size(font) * size_factor));
        pango_layout_set_font_description(l, f);
        pango_font_description_free(f);
        pango_layout_set_text(l, s.c_str(), -1);
        return l;
    }

    // A small rounded label with text; returns the area it covers.
    Rect pill(cairo_t *cr, const std::string &s, double x, double y, bool measure_only, double factor = 0.85) {
        PangoLayout *l = text_layout(s, factor);
        int tw, th;
        pango_layout_get_pixel_size(l, &tw, &th);
        double padx = std::round(8 * scale), pady = std::round(4 * scale);
        Rect r{(int)std::floor(x), (int)std::floor(y), (int)std::ceil(tw + 2 * padx), (int)std::ceil(th + 2 * pady)};
        if (!measure_only) {
            rounded(cr, r.x, r.y, r.w, r.h, std::min(6.0 * scale, r.h / 2.0));
            set_color(cr, cfg.bg, 0.92);
            cairo_fill(cr);
            set_color(cr, cfg.fg);
            cairo_move_to(cr, r.x + padx, r.y + pady);
            pango_cairo_show_layout(cr, l);
        }
        g_object_unref(l);
        return r;
    }

    Rect label_rect(const Rect &sel, std::string &text, cairo_t *cr) {
        text = std::to_string(sel.w) + " × " + std::to_string(sel.h);
        Rect m = pill(cr, text, 0, 0, true);
        double gap = std::round(6 * scale);
        int x = sel.x, y = sel.y - m.h - (int)gap;
        if (y < 0) y = sel.y + (int)gap;  // no room above: put it inside
        x = std::clamp(x, 0, std::max(0, SW - m.w));
        return {x, y, m.w, m.h};
    }

    void frame() {
        Rect sel = current();
        double bw = std::max(1.0, std::round(2 * scale));
        Rect area = sel.empty() ? Rect{} : Rect{sel.x - (int)bw, sel.y - (int)bw, sel.w + 2 * (int)bw, sel.h + 2 * (int)bw};
        cairo_t *cr = cairo_create(buf_surf);
        std::string label;
        Rect lr;
        if (!sel.empty()) {
            lr = label_rect(sel, label, cr);
            area = rect_union(area, lr);
        }
        Rect dirty = rect_intersect(rect_union(drawn, area), {0, 0, SW, SH});
        drawn = area;
        if (dirty.empty()) {
            cairo_destroy(cr);
            return;
        }
        XCopyArea(dpy, dim, buf, gc, dirty.x, dirty.y, dirty.w, dirty.h, dirty.x, dirty.y);
        // Only a dragged area is shown undimmed. A hovered window keeps the dim and gets just the
        // dashed outline: it is often maximized or the whole monitor, which would undim everything.
        Rect bright = dragging ? rect_intersect(sel, dirty) : Rect{};
        if (!bright.empty()) XCopyArea(dpy, shot, buf, gc, bright.x, bright.y, bright.w, bright.h, bright.x, bright.y);
        cairo_surface_mark_dirty(buf_surf);
        if (!sel.empty()) {
            cairo_rectangle(cr, dirty.x, dirty.y, dirty.w, dirty.h);
            cairo_clip(cr);
            set_color(cr, cfg.accent);
            cairo_set_line_width(cr, bw);
            cairo_rectangle(cr, sel.x - bw / 2, sel.y - bw / 2, sel.w + bw, sel.h + bw);
            if (!dragging) {  // a window/monitor under the pointer: dashed, so it reads as "click to pick"
                double d = 6 * scale;
                cairo_set_dash(cr, &d, 1, 0);
            }
            cairo_stroke(cr);
            cairo_set_dash(cr, nullptr, 0, 0);
            pill(cr, label, lr.x, lr.y, false);
        }
        cairo_destroy(cr);
        cairo_surface_flush(buf_surf);
        XCopyArea(dpy, buf, win, gc, dirty.x, dirty.y, dirty.w, dirty.h, dirty.x, dirty.y);
        XFlush(dpy);
    }

    bool grab(Cursor cur) {
        bool ptr = false, kbd = false;
        for (int i = 0; i < 100 && !(ptr && kbd); i++) {  // the hotkey daemon may still hold a grab briefly
            if (!ptr)
                ptr = XGrabPointer(dpy, win, False, ButtonPressMask | ButtonReleaseMask | PointerMotionMask,
                                   GrabModeAsync, GrabModeAsync, None, cur, CurrentTime) == GrabSuccess;
            if (!kbd) kbd = XGrabKeyboard(dpy, win, False, GrabModeAsync, GrabModeAsync, CurrentTime) == GrabSuccess;
            if (!(ptr && kbd)) usleep(5000);
        }
        if (!kbd) DBG("could not grab the keyboard (Esc won't work; right-click cancels)\n");
        return ptr;
    }

    CaptureStatus run(Capture &out, int cancel_fd) {
        dpy = XOpenDisplay(nullptr);
        if (!dpy) {
            out.error = "cannot open display";
            return CAP_FAIL;
        }
        scr = DefaultScreen(dpy);
        root = RootWindow(dpy, scr);
        visual = DefaultVisual(dpy, scr);
        SW = DisplayWidth(dpy, scr);
        SH = DisplayHeight(dpy, scr);
        int depth = DefaultDepth(dpy, scr);

        // Freeze the screen: copy it server-side before anything of ours is mapped.
        XGCValues gv{};
        gv.subwindow_mode = IncludeInferiors;
        gv.graphics_exposures = False;
        gc = XCreateGC(dpy, root, GCSubwindowMode | GCGraphicsExposures, &gv);
        shot = XCreatePixmap(dpy, root, SW, SH, depth);
        XCopyArea(dpy, root, shot, gc, 0, 0, SW, SH, 0, 0);
        list_windows();

        cairo_font_options_t *fo = cairo_font_options_create();
        double dpi = read_xresources(dpy, fo);
        scale = dpi / 96.0;
        pctx = pango_font_map_create_context(pango_cairo_font_map_get_default());
        pango_cairo_context_set_resolution(pctx, dpi);
        pango_cairo_context_set_font_options(pctx, fo);
        cairo_font_options_destroy(fo);
        font = pango_font_description_from_string(cfg.font.c_str());
        if (pango_font_description_get_size(font) <= 0) pango_font_description_set_size(font, 11 * PANGO_SCALE);

        // Dimmed copy with the hint on top: the backdrop outside the selection.
        dim = XCreatePixmap(dpy, root, SW, SH, depth);
        XCopyArea(dpy, shot, dim, gc, 0, 0, SW, SH, 0, 0);
        cairo_surface_t *ds = cairo_xlib_surface_create(dpy, dim, visual, SW, SH);
        cairo_t *cr = cairo_create(ds);
        cairo_set_source_rgba(cr, 0, 0, 0, cfg.dim);
        cairo_paint(cr);
        pointer_pos(dpy, px, py);
        Rect mon = monitor_at(dpy, px, py);
        std::string hint = "Drag to select text · click a window · Esc to cancel";
        Rect hm = pill(cr, hint, 0, 0, true, 0.9);
        pill(cr, hint, mon.x + (mon.w - hm.w) / 2.0, mon.y + std::round(24 * scale), false, 0.9);
        cairo_destroy(cr);
        cairo_surface_destroy(ds);

        buf = XCreatePixmap(dpy, root, SW, SH, depth);
        XCopyArea(dpy, dim, buf, gc, 0, 0, SW, SH, 0, 0);
        buf_surf = cairo_xlib_surface_create(dpy, buf, visual, SW, SH);

        XSetWindowAttributes wa{};
        wa.override_redirect = True;
        wa.background_pixmap = dim;
        wa.event_mask = ExposureMask | KeyPressMask | ButtonPressMask | ButtonReleaseMask | PointerMotionMask |
                        StructureNotifyMask;
        win = XCreateWindow(dpy, root, 0, 0, SW, SH, 0, depth, InputOutput, visual,
                            CWOverrideRedirect | CWBackPixmap | CWEventMask, &wa);
        XClassHint ch{(char *)"qocr-select", (char *)"QOcr"};
        XSetClassHint(dpy, win, &ch);
        XStoreName(dpy, win, "qocr");
        Cursor cur = XCreateFontCursor(dpy, XC_crosshair);
        XDefineCursor(dpy, win, cur);
        XMapRaised(dpy, win);
        for (XEvent ev;;) {  // a grab needs a viewable window
            XNextEvent(dpy, &ev);
            if (ev.type == MapNotify && ev.xmap.window == win) break;
        }
        if (!grab(cur)) {
            out.error = "could not grab the pointer";
            cleanup();
            return CAP_FAIL;
        }
        frame();

        CaptureStatus st = CAP_CANCEL;
        Rect chosen;
        bool done = false;
        while (!done) {
            if (!XPending(dpy)) {
                pollfd fds[2] = {{ConnectionNumber(dpy), POLLIN, 0}, {cancel_fd, POLLIN, 0}};
                poll(fds, cancel_fd >= 0 ? 2 : 1, -1);
                if (cancel_fd >= 0 && fds[1].revents) break;
            }
            bool moved = false;
            while (XPending(dpy) && !done) {
                XEvent ev;
                XNextEvent(dpy, &ev);
                switch (ev.type) {
                case Expose:
                    if (ev.xexpose.count == 0) drawn = {0, 0, SW, SH}, moved = true;
                    break;
                case MotionNotify:
                    px = ev.xmotion.x_root, py = ev.xmotion.y_root, moved = true;
                    break;
                case ButtonPress:
                    if (ev.xbutton.button == Button1) {
                        dragging = true;
                        ax = px = ev.xbutton.x_root, ay = py = ev.xbutton.y_root;
                        moved = true;
                    } else if (ev.xbutton.button == Button3) done = true;
                    break;
                case ButtonRelease:
                    if (ev.xbutton.button != Button1 || !dragging) break;
                    px = ev.xbutton.x_root, py = ev.xbutton.y_root;
                    if (std::abs(px - ax) < 4 && std::abs(py - ay) < 4) {  // a click: the window under it
                        dragging = false;
                        chosen = hover_at(px, py);
                    } else chosen = current();
                    st = CAP_OK, done = true;
                    break;
                case KeyPress: {
                    KeySym ks = XLookupKeysym(&ev.xkey, 0);
                    if (ks == XK_Escape || ks == XK_q) done = true;
                    else if ((ks == XK_Return || ks == XK_KP_Enter || ks == XK_space) && !dragging)
                        chosen = hover_at(px, py), st = CAP_OK, done = true;
                    break;
                }
                }
            }
            if (moved && !done) frame();
        }
        if (st == CAP_OK) {
            chosen = rect_intersect(chosen, {0, 0, SW, SH});
            if (chosen.empty()) st = CAP_CANCEL;
        }
        // Hide the overlay right away; reading the pixels comes from the frozen copy.
        XUnmapWindow(dpy, win);
        XFlush(dpy);
        if (st == CAP_OK) {
            XImage *xi = XGetImage(dpy, shot, chosen.x, chosen.y, chosen.w, chosen.h, AllPlanes, ZPixmap);
            if (xi && !xi->red_mask) {  // images of pixmaps carry no channel masks: use the visual's
                xi->red_mask = visual->red_mask;
                xi->green_mask = visual->green_mask;
                xi->blue_mask = visual->blue_mask;
            }
            if (xi) {
                out.img = ximage_to_surface(xi);
                out.where = chosen;
                XDestroyImage(xi);
            } else {
                out.error = "could not read the screen";
                st = CAP_FAIL;
            }
        }
        XFreeCursor(dpy, cur);
        cleanup();
        return st;
    }

    void cleanup() {
        if (buf_surf) cairo_surface_destroy(buf_surf);
        if (font) pango_font_description_free(font);
        if (pctx) g_object_unref(pctx);
        if (dpy) {
            XUngrabPointer(dpy, CurrentTime);
            XUngrabKeyboard(dpy, CurrentTime);
            if (win) XDestroyWindow(dpy, win);
            if (shot) XFreePixmap(dpy, shot);
            if (dim) XFreePixmap(dpy, dim);
            if (buf) XFreePixmap(dpy, buf);
            if (gc) XFreeGC(dpy, gc);
            XCloseDisplay(dpy);
        }
        buf_surf = nullptr, font = nullptr, pctx = nullptr, dpy = nullptr;
    }
};

}  // namespace

// ---------------------------------------------------------------- Wayland (grim + slurp)

static std::string hex(uint32_t c, double alpha) {
    char s[16];
    snprintf(s, sizeof s, "#%06x%02x", c & 0xffffff, (unsigned)std::lround(std::clamp(alpha, 0.0, 1.0) * 255));
    return s;
}

// Hyprland: the visible windows' rectangles, so a click in slurp picks a whole window.
static std::string hyprland_window_rects() {
    if (!getenv("HYPRLAND_INSTANCE_SIGNATURE") || !have_cmd("hyprctl") || !have_cmd("jq")) return "";
    const char *script =
        "ws=$(hyprctl -j monitors | jq -c '[.[].activeWorkspace.id]') && "
        "hyprctl -j clients | jq -r --argjson ws \"$ws\" "
        "'.[] | select(.mapped and (.hidden | not) and (.workspace.id as $w | $ws | index($w) != null)) "
        "| \"\\(.at[0]),\\(.at[1]) \\(.size[0])x\\(.size[1])\"'";
    std::string out;
    if (run({"sh", "-c", script}, "", &out, 2000) != 0) return "";
    return out;
}

static CaptureStatus capture_wayland(const Config &cfg, Capture &out, int cancel_fd) {
    if (!have_cmd("grim") || !have_cmd("slurp")) {
        out.error = "needs grim and slurp on Wayland";
        return CAP_FAIL;
    }
    std::string geom, err;
    std::vector<std::string> args = {"slurp", "-d", "-b", hex(0, cfg.dim), "-c", hex(cfg.accent, 1),
                                     "-s", "#00000000", "-B", hex(cfg.accent, 0.12), "-w", "2"};
    int rc = run(args, hyprland_window_rects(), &geom, 600000, &err, cancel_fd);
    geom = trim(geom);
    if (rc != 0 || geom.empty()) {
        DBG("slurp: rc=%d %s\n", rc, err.c_str());
        return rc == -1 && !err.empty() ? CAP_FAIL : CAP_CANCEL;
    }
    int x, y, w, h;
    if (sscanf(geom.c_str(), "%d,%d %dx%d", &x, &y, &w, &h) == 4) out.where = {x, y, w, h};
    std::string png;
    rc = run({"grim", "-g", geom, "-t", "png", "-l", "0", "-"}, "", &png, 10000, &err);
    if (rc != 0) {
        out.error = "grim failed: " + trim(err);
        return CAP_FAIL;
    }
    out.img = png_from_memory(png);
    if (!out.img) {
        out.error = "grim returned no image";
        return CAP_FAIL;
    }
    return CAP_OK;
}

CaptureStatus capture_region(const Config &cfg, Capture &out, int cancel_fd) {
    if (wayland()) return capture_wayland(cfg, out, cancel_fd);
    Selector s(cfg);
    return s.run(out, cancel_fd);
}
