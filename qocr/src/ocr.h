#pragma once
#include "config.h"

#include <cairo.h>
#include <list>
#include <string>
#include <vector>

struct Word {
    std::string text;
    int x, y, w, h;  // in the (upscaled) image tesseract saw; only ratios matter
    float conf;
};

struct Line {
    std::vector<Word> words;
    int block, par;
    int x0, y0, x1, y1;  // bounding box
};

struct OcrResult {
    std::vector<Line> lines;  // in tesseract's reading order
};

enum Mode { MODE_TEXT, MODE_LINES, MODE_CODE, MODE_QR, MODE_COUNT };
const char *mode_name(Mode m);
bool parse_mode(const std::string &s, Mode &m);  // "auto" -> false

// Grayscale, upscale and run tesseract on an image. psm: tesseract --psm.
bool ocr_image(const Config &cfg, cairo_surface_t *img, int psm, OcrResult &out, std::string &err, int cancel_fd = -1);
// Decode QR codes / barcodes (libzbar, loaded at runtime). Returns false if none or no libzbar.
bool qr_scan(cairo_surface_t *img, std::string &text);
bool qr_available();

std::string format_text(const OcrResult &r, Mode m);
Mode guess_mode(const OcrResult &r);  // MODE_CODE or MODE_TEXT
std::vector<std::string> tesseract_langs();

// One captured image and everything read from it. OCR runs lazily per page segmentation mode,
// so switching modes in the preview only re-runs tesseract when it needs different settings.
struct Session {
    const Config &cfg;
    cairo_surface_t *img = nullptr;
    std::string qr_text;  // non-empty: a QR code / barcode was decoded
    std::string error;
    Mode mode = MODE_TEXT;
    std::list<std::pair<int, OcrResult>> by_psm;  // list: pointers stay valid

    explicit Session(const Config &c) : cfg(c) {}
    const OcrResult *result(int psm, int cancel_fd = -1);  // null on failure (see error)
    bool text_for(Mode m, std::string &out, int cancel_fd = -1);
    std::vector<Mode> modes() const;  // what the preview offers (QR only if one was found)
};
