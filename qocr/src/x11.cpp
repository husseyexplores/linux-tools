#include "x11.h"

#include <X11/Xresource.h>
#include <X11/extensions/Xrandr.h>
#include <algorithm>
#include <cmath>
#include <cstdlib>
#include <string>

Rect rect_union(const Rect &a, const Rect &b) {
    if (a.empty()) return b;
    if (b.empty()) return a;
    int x0 = std::min(a.x, b.x), y0 = std::min(a.y, b.y);
    int x1 = std::max(a.x + a.w, b.x + b.w), y1 = std::max(a.y + a.h, b.y + b.h);
    return {x0, y0, x1 - x0, y1 - y0};
}

Rect rect_intersect(const Rect &a, const Rect &b) {
    int x0 = std::max(a.x, b.x), y0 = std::max(a.y, b.y);
    int x1 = std::min(a.x + a.w, b.x + b.w), y1 = std::min(a.y + a.h, b.y + b.h);
    if (x1 <= x0 || y1 <= y0) return {};
    return {x0, y0, x1 - x0, y1 - y0};
}

double read_xresources(Display *dpy, cairo_font_options_t *fo) {
    double dpi = 96;
    char *rm = XResourceManagerString(dpy);
    if (!rm) return dpi;
    XrmInitialize();
    XrmDatabase db = XrmGetStringDatabase(rm);
    if (!db) return dpi;
    char *type;
    XrmValue v;
    if (XrmGetResource(db, "Xft.dpi", "Xft.Dpi", &type, &v) && v.addr) {
        double d = atof(v.addr);
        if (d > 30 && d < 1000) dpi = d;
    }
    if (fo) {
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
    }
    XrmDestroyDatabase(db);
    return dpi;
}

void pointer_pos(Display *dpy, int &x, int &y) {
    Window root = DefaultRootWindow(dpy), rr, cr;
    int wx, wy;
    unsigned mask;
    x = DisplayWidth(dpy, DefaultScreen(dpy)) / 2;
    y = DisplayHeight(dpy, DefaultScreen(dpy)) / 2;
    XQueryPointer(dpy, root, &rr, &cr, &x, &y, &wx, &wy, &mask);
}

Rect monitor_at(Display *dpy, int x, int y) {
    int scr = DefaultScreen(dpy);
    Rect out{0, 0, DisplayWidth(dpy, scr), DisplayHeight(dpy, scr)};
    int n = 0;
    XRRMonitorInfo *mons = XRRGetMonitors(dpy, DefaultRootWindow(dpy), True, &n);
    if (!mons) return out;
    int pick = -1, primary = -1;
    for (int i = 0; i < n; i++) {
        Rect m{mons[i].x, mons[i].y, mons[i].width, mons[i].height};
        if (pick < 0 && m.contains(x, y)) pick = i;
        if (primary < 0 && mons[i].primary) primary = i;
    }
    if (pick < 0) pick = primary >= 0 ? primary : (n > 0 ? 0 : -1);
    if (pick >= 0) out = {mons[pick].x, mons[pick].y, mons[pick].width, mons[pick].height};
    XRRFreeMonitors(mons);
    return out;
}

void set_color(cairo_t *cr, uint32_t c, double a) {
    cairo_set_source_rgba(cr, ((c >> 16) & 0xff) / 255.0, ((c >> 8) & 0xff) / 255.0, (c & 0xff) / 255.0, a);
}

void rounded(cairo_t *cr, double x, double y, double w, double h, double r) {
    r = std::max(0.0, std::min(r, std::min(w, h) / 2));
    if (r < 0.5) {
        cairo_rectangle(cr, x, y, w, h);
        return;
    }
    cairo_new_sub_path(cr);
    cairo_arc(cr, x + w - r, y + r, r, -M_PI / 2, 0);
    cairo_arc(cr, x + w - r, y + h - r, r, 0, M_PI / 2);
    cairo_arc(cr, x + r, y + h - r, r, M_PI / 2, M_PI);
    cairo_arc(cr, x + r, y + r, r, M_PI, 1.5 * M_PI);
    cairo_close_path(cr);
}
