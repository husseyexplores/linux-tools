#pragma once
#include <cstdint>
#include <string>
#include <utility>
#include <vector>

struct Config {
    // OCR
    std::string lang = "eng";        // tesseract languages, e.g. "eng+deu"
    std::string mode = "auto";       // auto | text | lines | code
    int psm = 3;                     // tesseract page segmentation mode for text/lines
    int code_psm = 6;                // ... and for code (6 = one uniform block keeps indentation lines intact)
    bool qr = true;                  // decode QR codes / barcodes first (needs libzbar)
    double upscale = 0;              // 0 = automatic (aim for ~300 dpi), else a fixed factor 1-4
    int timeout_ms = 15000;          // give up on tesseract after this long
    // Output
    bool preview = true;             // show the result in a small editable window
    bool copy_immediately = false;   // copy as soon as OCR is done, before the preview (always on without one)
    bool notify = true;              // desktop notification when there is no preview, or on failure
    // Look
    std::string font = "Sans 10";
    std::string code_font = "Monospace 10";
    int width = 560;                 // preview minimum width, px at 96 dpi
    int max_width = 900;             // preview maximum width, px at 96 dpi
    int max_lines = 18;              // preview grows up to this many lines, then scrolls
    double radius = 0;               // text box corner radius
    double window_radius = 0;        // window corner radius
    double window_padding = 6;
    double box_padding_x = 12;
    double box_padding_y = 9;
    double border_width = 1;
    double window_border = 1;
    double dim = 0.45;               // how dark the screen gets while selecting (0-1)
    bool omarchy_theme = false;      // take colors from the current Omarchy theme instead of color_*
    // Preview behavior
    bool pinned = true;              // first run only: stay open when another window gets focus;
                                     // after that the pin button's last state is remembered
    bool close_button = true;        // small x in a tab above the top-right corner
    bool pin_button = true;          // pin toggle next to it (both off = no tab)
    bool context_menu = true;        // right-click menu on the background
    bool resize_grip = true;         // drag the bottom-right corner to resize (the size is remembered)
    // Shortcuts: action -> "ctrl+shift+r, F5" (raw text, parsed by the UI). "none" unbinds.
    std::vector<std::pair<std::string, std::string>> keys;
    uint32_t bg = 0x1b1d23, field = 0x262931, border = 0x3a3f4b, fg = 0xe8e8ea, muted = 0x8b919c,
             accent = 0x4e5c72, sel = 0x2f4f7f, error = 0xe0707a;
    uint32_t border_focused = 0x4a5872;  // window border while the popup has keyboard focus
};

std::string config_path();
std::string omarchy_current_dir();  // holds the current Omarchy theme ("theme/colors.toml")
Config load_config();

// Preview size set by dragging its corner, in px at 96 dpi; remembered across runs.
bool load_size(double &w, double &h);
void save_size(double w, double h);
void clear_size();

// Pin state set with the pin button; remembered across runs. Returns `def` if never set.
bool load_pinned(bool def);
void save_pinned(bool pinned);
