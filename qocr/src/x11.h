// X11 + cairo bits shared by the region selector and the preview window.
#pragma once
#include <X11/Xlib.h>
#include <cairo.h>
#include <cstdint>

struct Rect {
    int x = 0, y = 0, w = 0, h = 0;
    bool contains(int px, int py) const { return px >= x && py >= y && px < x + w && py < y + h; }
    bool empty() const { return w <= 0 || h <= 0; }
};
Rect rect_union(const Rect &a, const Rect &b);
Rect rect_intersect(const Rect &a, const Rect &b);

// Xft.dpi and font rendering settings from the X resources (what XFCE/GNOME settings set).
double read_xresources(Display *dpy, cairo_font_options_t *fo);
// The monitor containing (x, y); falls back to the primary one, then the whole screen.
Rect monitor_at(Display *dpy, int x, int y);
void pointer_pos(Display *dpy, int &x, int &y);

void set_color(cairo_t *cr, uint32_t c, double a = 1);
void rounded(cairo_t *cr, double x, double y, double w, double h, double r);
