#include "ocr.h"

#include "util.h"

#include <algorithm>
#include <cmath>
#include <cstdlib>
#include <cstring>
#include <dlfcn.h>
#include <map>

const char *mode_name(Mode m) {
    switch (m) {
    case MODE_TEXT: return "Text";
    case MODE_LINES: return "Lines";
    case MODE_CODE: return "Code";
    case MODE_QR: return "QR";
    default: return "?";
    }
}

bool parse_mode(const std::string &s, Mode &m) {
    if (s == "text") m = MODE_TEXT;
    else if (s == "lines") m = MODE_LINES;
    else if (s == "code") m = MODE_CODE;
    else return false;
    return true;
}

// ---------------------------------------------------------------- preprocessing

struct Gray {
    int w = 0, h = 0;
    std::vector<uint8_t> px;
    uint8_t at(int x, int y) const { return px[(size_t)y * w + x]; }
};

static Gray to_gray(cairo_surface_t *img) {
    cairo_surface_flush(img);
    Gray g;
    g.w = cairo_image_surface_get_width(img);
    g.h = cairo_image_surface_get_height(img);
    int stride = cairo_image_surface_get_stride(img);
    const unsigned char *d = cairo_image_surface_get_data(img);
    g.px.resize((size_t)g.w * g.h);
    for (int y = 0; y < g.h; y++) {
        auto *row = (const uint32_t *)(d + (size_t)y * stride);
        for (int x = 0; x < g.w; x++) {
            uint32_t p = row[x];
            double a = ((p >> 24) & 0xff) / 255.0;  // premultiplied: composite onto white
            double r = ((p >> 16) & 0xff) + 255 * (1 - a), gg = ((p >> 8) & 0xff) + 255 * (1 - a),
                   b = (p & 0xff) + 255 * (1 - a);
            g.px[(size_t)y * g.w + x] = (uint8_t)std::clamp(0.299 * r + 0.587 * gg + 0.114 * b + 0.5, 0.0, 255.0);
        }
    }
    return g;
}

static uint8_t median(const Gray &g) {
    size_t hist[256] = {0};
    for (uint8_t v : g.px) hist[v]++;
    size_t half = g.px.size() / 2, acc = 0;
    for (int i = 0; i < 256; i++)
        if ((acc += hist[i]) > half) return (uint8_t)i;
    return 255;
}

// Typical text line height in px: runs of rows that contain "ink". Rows and columns that are almost
// all ink (frame borders, separators, scrollbars) are left out, or a window's frame would count as one
// giant line.
static double text_height(const Gray &g, uint8_t bg) {
    auto ink = [&](int x, int y) { return std::abs((int)g.at(x, y) - bg) > 70; };
    std::vector<int> col(g.w, 0);
    for (int y = 0; y < g.h; y++)
        for (int x = 0; x < g.w; x++) col[x] += ink(x, y);
    std::vector<char> line_col(g.w);
    for (int x = 0; x < g.w; x++) line_col[x] = col[x] > g.h * 0.6;
    std::vector<int> runs;
    int run = 0, need = std::max(1, g.w / 400);
    for (int y = 0; y <= g.h; y++) {
        int n = 0, all = 0;
        if (y < g.h)
            for (int x = 0; x < g.w; x++)
                if (!line_col[x] && ink(x, y)) n++, all++;
        bool row_ink = y < g.h && n >= need && all < g.w * 0.6;
        if (row_ink) run++;
        else {
            if (run >= 3) runs.push_back(run);
            run = 0;
        }
    }
    if (runs.empty()) return 0;
    std::sort(runs.begin(), runs.end());
    return runs[runs.size() / 2];
}

static Gray scale_bilinear(const Gray &s, double f) {
    Gray d;
    d.w = std::max(1, (int)std::lround(s.w * f));
    d.h = std::max(1, (int)std::lround(s.h * f));
    d.px.resize((size_t)d.w * d.h);
    for (int y = 0; y < d.h; y++) {
        double sy = std::clamp((y + 0.5) / f - 0.5, 0.0, s.h - 1.0);
        int y0 = (int)sy, y1 = std::min(y0 + 1, s.h - 1);
        double fy = sy - y0;
        for (int x = 0; x < d.w; x++) {
            double sx = std::clamp((x + 0.5) / f - 0.5, 0.0, s.w - 1.0);
            int x0 = (int)sx, x1 = std::min(x0 + 1, s.w - 1);
            double fx = sx - x0;
            double top = s.at(x0, y0) * (1 - fx) + s.at(x1, y0) * fx;
            double bot = s.at(x0, y1) * (1 - fx) + s.at(x1, y1) * fx;
            d.px[(size_t)y * d.w + x] = (uint8_t)(top * (1 - fy) + bot * fy + 0.5);
        }
    }
    return d;
}

// Dark text on a light background, big enough for tesseract (it likes ~30-40 px lines), with a margin.
static std::string preprocess(const Config &cfg, cairo_surface_t *img, double &factor) {
    Gray g = to_gray(img);
    uint8_t bg = median(g);
    if (bg < 128) {
        for (auto &v : g.px) v = 255 - v;
        bg = 255 - bg;
    }
    double th = text_height(g, bg);
    factor = cfg.upscale > 0 ? cfg.upscale : th > 0 ? std::clamp(36.0 / th, 1.0, 4.0) : 2.0;
    double maxf = std::sqrt(40e6 / std::max(1.0, (double)g.w * g.h));  // keep it under ~40 MP
    factor = std::max(1.0, std::min(factor, maxf));
    if (factor > 1.05) g = scale_bilinear(g, factor);
    else factor = 1;
    DBG("image %dx%d, text height %.0f px, upscale %.2f, %s background\n", (int)(g.w / factor),
        (int)(g.h / factor), th, factor, bg >= 128 ? "light" : "dark");
    int pad = (int)std::lround(12 * std::max(1.0, factor));
    int W = g.w + 2 * pad, H = g.h + 2 * pad;
    std::string pgm = "P5\n" + std::to_string(W) + " " + std::to_string(H) + "\n255\n";
    size_t off = pgm.size();
    pgm.resize(off + (size_t)W * H, (char)bg);
    for (int y = 0; y < g.h; y++) memcpy(&pgm[off + (size_t)(y + pad) * W + pad], &g.px[(size_t)y * g.w], g.w);
    return pgm;
}

// ---------------------------------------------------------------- tesseract

static bool has_alnum(const std::string &s) {
    for (unsigned char c : s)
        if (isalnum(c) || c >= 0x80) return true;
    return false;
}

static void parse_tsv(const std::string &tsv, OcrResult &out) {
    std::map<std::tuple<int, int, int>, size_t> index;  // (block, par, line) -> lines[]
    size_t pos = tsv.find('\n');                         // skip the header
    while (pos != std::string::npos && pos < tsv.size()) {
        size_t nl = tsv.find('\n', pos + 1);
        std::string row = tsv.substr(pos + 1, (nl == std::string::npos ? tsv.size() : nl) - pos - 1);
        pos = nl;
        std::vector<std::string> col;
        size_t p = 0;
        for (int i = 0; i < 11; i++) {
            size_t t = row.find('\t', p);
            if (t == std::string::npos) break;
            col.push_back(row.substr(p, t - p));
            p = t + 1;
        }
        if (col.size() < 11 || col[0] != "5") continue;  // words only
        std::string text = row.substr(p);
        while (!text.empty() && (text.back() == '\r' || text.back() == ' ')) text.pop_back();
        if (trim(text).empty()) continue;
        Word w{text, atoi(col[6].c_str()), atoi(col[7].c_str()), atoi(col[8].c_str()), atoi(col[9].c_str()),
               (float)atof(col[10].c_str())};
        if (w.conf < 15 && !has_alnum(w.text)) continue;  // specks and icon edges read as "|", "—", ...
        auto key = std::make_tuple(atoi(col[2].c_str()), atoi(col[3].c_str()), atoi(col[4].c_str()));
        auto it = index.find(key);
        if (it == index.end()) {
            it = index.emplace(key, out.lines.size()).first;
            Line l;
            l.block = std::get<0>(key), l.par = std::get<1>(key);
            l.x0 = w.x, l.y0 = w.y, l.x1 = w.x + w.w, l.y1 = w.y + w.h;
            out.lines.push_back(l);
        }
        Line &l = out.lines[it->second];
        l.x0 = std::min(l.x0, w.x), l.y0 = std::min(l.y0, w.y);
        l.x1 = std::max(l.x1, w.x + w.w), l.y1 = std::max(l.y1, w.y + w.h);
        l.words.push_back(w);
    }
}

bool ocr_image(const Config &cfg, cairo_surface_t *img, int psm, OcrResult &out, std::string &err, int cancel_fd) {
    out = {};
    if (!have_cmd("tesseract")) {
        err = "tesseract is not installed";
        return false;
    }
    double factor;
    double t0 = now_ms();
    std::string pgm = preprocess(cfg, img, factor);
    double t1 = now_ms();
    std::string tsv, stderr_text;
    std::vector<std::string> args = {"tesseract", "stdin", "stdout", "-l", cfg.lang, "--psm", std::to_string(psm),
                                     "--dpi", "300", "tsv"};
    int rc = run(args, pgm, &tsv, cfg.timeout_ms, &stderr_text, cancel_fd);
    DBG("preprocess %.0f ms, tesseract %.0f ms (psm %d, %s)\n", t1 - t0, now_ms() - t1, psm, cfg.lang.c_str());
    if (rc == -2) {
        err = "cancelled";
        return false;
    }
    if (rc != 0) {
        err = trim(stderr_text);
        if (err.find("Failed loading language") != std::string::npos || err.find("Error opening data file") != std::string::npos)
            err = "tesseract language data missing for \"" + cfg.lang + "\"";
        else if (rc == -1) err = "tesseract timed out";
        else if (err.empty()) err = "tesseract failed";
        return false;
    }
    parse_tsv(tsv, out);
    return true;
}

std::vector<std::string> tesseract_langs() {
    std::string o;
    std::vector<std::string> v;
    if (run({"tesseract", "--list-langs"}, "", &o, 3000) != 0) return v;
    size_t pos = o.find('\n');
    while (pos != std::string::npos) {
        size_t nl = o.find('\n', pos + 1);
        std::string l = trim(o.substr(pos + 1, (nl == std::string::npos ? o.size() : nl) - pos - 1));
        if (!l.empty() && l != "osd") v.push_back(l);
        pos = nl;
    }
    return v;
}

// ---------------------------------------------------------------- formatting

static std::string replace_all(std::string s, const char *from, const char *to) {
    size_t n = strlen(from), m = strlen(to), p = 0;
    while ((p = s.find(from, p)) != std::string::npos) s.replace(p, n, to), p += m;
    return s;
}

static std::string fix_ligatures(std::string s) {
    s = replace_all(s, "ﬀ", "ff");
    s = replace_all(s, "ﬁ", "fi");
    s = replace_all(s, "ﬂ", "fl");
    s = replace_all(s, "ﬃ", "ffi");
    s = replace_all(s, "ﬄ", "ffl");
    return s;
}

// Code is ASCII: OCR "typographic" punctuation back to what you'd type.
static std::string asciify(std::string s) {
    s = replace_all(s, "‘", "'");
    s = replace_all(s, "’", "'");
    s = replace_all(s, "“", "\"");
    s = replace_all(s, "”", "\"");
    s = replace_all(s, "–", "-");
    s = replace_all(s, "—", "--");
    s = replace_all(s, "…", "...");
    s = replace_all(s, " ", " ");
    return s;
}

static std::string join_words(const Line &l) {
    std::string s;
    for (auto &w : l.words) {
        if (!s.empty()) s += ' ';
        s += w.text;
    }
    return s;
}

static double median_of(std::vector<double> v, double fallback) {
    if (v.empty()) return fallback;
    std::sort(v.begin(), v.end());
    return v[v.size() / 2];
}

static double line_height(const OcrResult &r) {
    std::vector<double> h;
    for (auto &l : r.lines) h.push_back(l.y1 - l.y0);
    return median_of(h, 20);
}

static bool is_lower_start(const std::string &s) { return !s.empty() && islower((unsigned char)s[0]); }

// Prose: lines that run (nearly) to the paragraph's right edge were wrapped, so they're joined
// ("exam-" + "ple" -> "example"); short lines keep their line break; gaps become blank lines.
static std::string format_prose(const OcrResult &r) {
    std::string out;
    double lh = line_height(r);
    size_t i = 0;
    const Line *prev_last = nullptr;
    while (i < r.lines.size()) {
        size_t j = i;
        int right = 0, left = r.lines[i].x0;
        while (j < r.lines.size() && r.lines[j].block == r.lines[i].block && r.lines[j].par == r.lines[i].par) {
            right = std::max(right, r.lines[j].x1);
            left = std::min(left, r.lines[j].x0);
            j++;
        }
        if (prev_last) out += (r.lines[i].y0 - prev_last->y1 > 0.8 * lh) ? "\n\n" : "\n";
        double full = left + 0.8 * (right - left);
        for (size_t k = i; k < j; k++) {
            std::string t = join_words(r.lines[k]);
            out += t;
            if (k + 1 == j) break;
            const Line &nx = r.lines[k + 1];
            // Wrapped: the line is (nearly) full, the next one follows closely, and it doesn't look
            // like a list ("Display" / "Keyboard": a capital after a line without end punctuation).
            std::string next0 = nx.words.empty() ? "" : nx.words[0].text;
            char last = t.empty() ? 0 : t.back();
            bool list_like = !next0.empty() && isupper((unsigned char)next0[0]) && !strchr(".!?:;,", last);
            bool wrapped = r.lines[k].x1 >= full && nx.y0 - r.lines[k].y1 < 0.8 * lh && !list_like;
            if (!wrapped) {
                out += '\n';
                continue;
            }
            std::string next = join_words(nx);
            size_t n = out.size();
            if (n >= 2 && out[n - 1] == '-' && isalpha((unsigned char)out[n - 2]) && is_lower_start(next))
                out.pop_back();  // hyphenated word split over two lines
            else out += ' ';
        }
        prev_last = &r.lines[j - 1];
        i = j;
    }
    return out;
}

// Code: one OCR line per line, top to bottom, with indentation and spacing rebuilt from the word
// positions on a character grid (tesseract itself drops leading whitespace).
static std::string format_code(const OcrResult &r) {
    if (r.lines.empty()) return "";
    std::vector<const Line *> ls;
    for (auto &l : r.lines) ls.push_back(&l);
    std::stable_sort(ls.begin(), ls.end(), [](const Line *a, const Line *b) {
        int ca = (a->y0 + a->y1) / 2, cb = (b->y0 + b->y1) / 2;
        if (std::abs(ca - cb) > std::min(a->y1 - a->y0, b->y1 - b->y0) / 2) return ca < cb;
        return a->x0 < b->x0;
    });
    // Pieces of one row that tesseract read as separate lines (code + a far-right comment) become one.
    std::vector<Line> rows;
    for (auto *l : ls) {
        if (!rows.empty()) {
            Line &p = rows.back();
            int cp = (p.y0 + p.y1) / 2, cl = (l->y0 + l->y1) / 2;
            if (std::abs(cp - cl) <= std::min(p.y1 - p.y0, l->y1 - l->y0) / 2) {
                p.words.insert(p.words.end(), l->words.begin(), l->words.end());
                std::stable_sort(p.words.begin(), p.words.end(), [](const Word &a, const Word &b) { return a.x < b.x; });
                p.x0 = std::min(p.x0, l->x0), p.y0 = std::min(p.y0, l->y0);
                p.x1 = std::max(p.x1, l->x1), p.y1 = std::max(p.y1, l->y1);
                continue;
            }
        }
        rows.push_back(*l);
    }
    ls.clear();
    for (auto &l : rows) ls.push_back(&l);
    std::vector<double> cw;
    for (auto *l : ls)
        for (auto &w : l->words) {
            size_t n = u8_len(w.text);
            if (n >= 3) cw.push_back((double)w.w / n);
        }
    // Character cell width: ink width per letter underestimates it (side bearings), so refine it to
    // the width that puts the most word starts on a common grid.
    double est = median_of(cw, line_height(r) * 0.5) * 1.08;
    int left0 = INT32_MAX;
    for (auto *l : ls) left0 = std::min(left0, l->x0);
    double ch = est, best = 1e300;
    for (double c = est * 0.85; c <= est * 1.25; c += est * 0.005) {
        double err = 0;
        for (auto *l : ls)
            for (auto &w : l->words) {
                double f = (w.x - left0) / c;
                err += (f - std::round(f)) * (f - std::round(f));
            }
        err *= c;  // bigger cells fit any grid more easily; don't let them win by default
        if (err < best) best = err, ch = c;
    }
    DBG("code grid: cell %.1f px (estimate %.1f)\n", ch, est);
    std::vector<double> pitch;
    for (size_t i = 1; i < ls.size(); i++) {
        double d = ls[i]->y0 - ls[i - 1]->y0;
        if (d > 0) pitch.push_back(d);
    }
    // The smallest common step between lines; blank lines show up as multiples of it.
    std::sort(pitch.begin(), pitch.end());
    double lp = pitch.empty() ? line_height(r) * 1.4 : pitch[pitch.size() / 4];
    int min_left = INT32_MAX;
    for (auto *l : ls) min_left = std::min(min_left, l->x0);

    std::string out;
    for (size_t i = 0; i < ls.size(); i++) {
        if (i > 0) {
            out += '\n';
            int blanks = (int)std::lround((ls[i]->y0 - ls[i - 1]->y0) / lp) - 1;
            for (int b = 0; b < std::clamp(blanks, 0, 2); b++) out += '\n';
        }
        std::string line;
        long col = 0;
        for (auto &w : ls[i]->words) {
            long want = std::lround((w.x - min_left) / ch);
            long at = line.empty() ? want : std::max(col + 1, want);
            line.append((size_t)std::max(0L, at - col), ' ');
            line += w.text;
            col = at + (long)u8_len(w.text);
        }
        out += line;
    }
    return asciify(out);
}

std::string format_text(const OcrResult &r, Mode m) {
    std::string s;
    if (m == MODE_CODE) s = format_code(r);
    else if (m == MODE_LINES) {
        for (auto &l : r.lines) {
            if (!s.empty()) s += '\n';
            s += join_words(l);
        }
    } else s = format_prose(r);
    return fix_ligatures(s);
}

Mode guess_mode(const OcrResult &r) {
    size_t sym = 0, total = 0, code_ends = 0;
    for (auto &l : r.lines) {
        std::string t = join_words(l);
        for (unsigned char c : t) {
            if (c == ' ') continue;
            total++;
            if (strchr("{}[]<>;=_/\\|$#*&`~^", c)) sym++;
        }
        if (!t.empty() && strchr("{};:)", t.back())) code_ends++;
    }
    int indented = 0, min_left = INT32_MAX;
    for (auto &l : r.lines) min_left = std::min(min_left, l.x0);
    double lh = line_height(r);
    for (auto &l : r.lines) indented += l.x0 - min_left > lh;
    size_t n = r.lines.size();
    bool code = (total > 0 && sym * 100 > total * 7) ||
                (n >= 3 && indented * 5 >= (int)n && indented < (int)n && code_ends * 3 >= n);
    DBG("auto mode: %zu/%zu symbols, %d/%zu indented, %zu code-like line ends -> %s\n", sym, total, indented, n,
        code_ends, code ? "code" : "text");
    return code ? MODE_CODE : MODE_TEXT;
}

// ---------------------------------------------------------------- QR codes (libzbar via dlopen)

namespace {
struct Zbar {
    void *h = nullptr;
    void *(*scanner_create)();
    void (*scanner_destroy)(void *);
    int (*scanner_set_config)(void *, int, int, int);
    void *(*image_create)();
    void (*image_destroy)(void *);
    void (*image_set_format)(void *, unsigned long);
    void (*image_set_size)(void *, unsigned, unsigned);
    void (*image_set_data)(void *, const void *, unsigned long, void (*)(void *));
    int (*scan_image)(void *, void *);
    const void *(*first_symbol)(const void *);
    const void *(*symbol_next)(const void *);
    const char *(*symbol_get_data)(const void *);
    unsigned (*symbol_get_data_length)(const void *);

    bool load() {
        if (h) return true;
        h = dlopen("libzbar.so.0", RTLD_NOW | RTLD_LOCAL);
        if (!h) return false;
        bool ok = true;
        auto sym = [&](auto &fn, const char *name) {
            *(void **)&fn = dlsym(h, name);
            ok &= fn != nullptr;
        };
        sym(scanner_create, "zbar_image_scanner_create");
        sym(scanner_destroy, "zbar_image_scanner_destroy");
        sym(scanner_set_config, "zbar_image_scanner_set_config");
        sym(image_create, "zbar_image_create");
        sym(image_destroy, "zbar_image_destroy");
        sym(image_set_format, "zbar_image_set_format");
        sym(image_set_size, "zbar_image_set_size");
        sym(image_set_data, "zbar_image_set_data");
        sym(scan_image, "zbar_scan_image");
        sym(first_symbol, "zbar_image_first_symbol");
        sym(symbol_next, "zbar_symbol_next");
        sym(symbol_get_data, "zbar_symbol_get_data");
        sym(symbol_get_data_length, "zbar_symbol_get_data_length");
        if (!ok) {
            dlclose(h);
            h = nullptr;
        }
        return ok;
    }
} zbar;
}  // namespace

bool qr_available() { return zbar.load(); }

bool qr_scan(cairo_surface_t *img, std::string &text) {
    if (!zbar.load()) return false;
    Gray g = to_gray(img);
    void *sc = zbar.scanner_create();
    enum { ZBAR_NONE = 0, ZBAR_EAN13 = 13, ZBAR_QRCODE = 64, ZBAR_CODE128 = 128, ZBAR_CFG_ENABLE = 0 };
    // Only QR, EAN-13 and Code 128: the 1D codes zbar also knows find "barcodes" in plain text.
    zbar.scanner_set_config(sc, ZBAR_NONE, ZBAR_CFG_ENABLE, 0);
    for (int s : {ZBAR_QRCODE, ZBAR_EAN13, ZBAR_CODE128}) zbar.scanner_set_config(sc, s, ZBAR_CFG_ENABLE, 1);
    void *im = zbar.image_create();
    zbar.image_set_format(im, 'Y' | ('8' << 8) | ('0' << 16) | ((unsigned long)'0' << 24));  // fourcc Y800
    zbar.image_set_size(im, (unsigned)g.w, (unsigned)g.h);
    zbar.image_set_data(im, g.px.data(), g.px.size(), nullptr);
    int n = zbar.scan_image(sc, im);
    text.clear();
    if (n > 0)
        for (const void *s = zbar.first_symbol(im); s; s = zbar.symbol_next(s)) {
            if (!text.empty()) text += '\n';
            text.append(zbar.symbol_get_data(s), zbar.symbol_get_data_length(s));
        }
    zbar.image_destroy(im);
    zbar.scanner_destroy(sc);
    return !text.empty();
}

// ---------------------------------------------------------------- session

const OcrResult *Session::result(int psm, int cancel_fd) {
    for (auto &p : by_psm)
        if (p.first == psm) return &p.second;
    OcrResult r;
    if (!ocr_image(cfg, img, psm, r, error, cancel_fd)) return nullptr;
    by_psm.emplace_back(psm, std::move(r));
    return &by_psm.back().second;
}

bool Session::text_for(Mode m, std::string &out, int cancel_fd) {
    if (m == MODE_QR) {
        out = qr_text;
        return !qr_text.empty();
    }
    const OcrResult *r = result(m == MODE_CODE ? cfg.code_psm : cfg.psm, cancel_fd);
    if (!r) return false;
    out = format_text(*r, m);
    return true;
}

std::vector<Mode> Session::modes() const {
    std::vector<Mode> v = {MODE_TEXT, MODE_LINES, MODE_CODE};
    if (!qr_text.empty()) v.push_back(MODE_QR);
    return v;
}
