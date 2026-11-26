#pragma once
#include "config.h"
#include "x11.h"

#include <cairo.h>
#include <string>

enum CaptureStatus { CAP_OK, CAP_CANCEL, CAP_FAIL };

struct Capture {
    cairo_surface_t *img = nullptr;  // ARGB32, device pixels
    Rect where;                      // selected area in screen coordinates (empty if unknown)
    std::string error;
};

// Let the user pick a region and grab its pixels. X11: own overlay on a frozen screenshot.
// Wayland: slurp + grim. cancel_fd becoming readable (a second hotkey press) cancels.
CaptureStatus capture_region(const Config &cfg, Capture &out, int cancel_fd);
// Load a PNG file ("-" = stdin).
CaptureStatus capture_file(const std::string &path, Capture &out);
