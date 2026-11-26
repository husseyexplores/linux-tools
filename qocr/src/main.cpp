// qocr: press a hotkey, drag over any text on screen, and it's on your clipboard.
// One-shot: select region -> QR code? -> tesseract -> clipboard -> optional preview to edit.
#include "capture.h"
#include "config.h"
#include "ocr.h"
#include "popup.h"
#include "util.h"

#include <cerrno>
#include <csignal>
#include <cstdlib>
#include <cstring>
#include <stddef.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static const char *VERSION = "1.0";

static void usage() {
    puts("usage: qocr [options]\n"
         "  Select a region of the screen; its text is copied to the clipboard.\n"
         "  Running qocr again while it is open cancels it (so one hotkey toggles).\n"
         "\n"
         "  -m, --mode MODE   auto | text | lines | code   (default from the config: auto)\n"
         "  -l, --lang LANGS  tesseract languages, e.g. eng+deu (see --langs)\n"
         "  -f, --file PNG    read a PNG file instead of the screen (- = stdin)\n"
         "  -p, --print       also print the text to stdout\n"
         "  -n, --no-preview  just copy, no preview window\n"
         "      --preview     show the preview even if the config turns it off\n"
         "      --no-copy     don't touch the clipboard (with --print: output only)\n"
         "      --no-qr       don't look for QR codes\n"
         "      --langs       list installed tesseract languages\n"
         "  -h, --help, --version\n"
         "\n"
         "Config: ~/.config/qocr/config   Debug output: QOCR_DEBUG=1 qocr");
}

// One instance per user, via an abstract unix socket. A second `qocr` tells the first to stop.
static int claim_instance() {
    int fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (fd < 0) return -1;
    sockaddr_un a{};
    a.sun_family = AF_UNIX;
    int n = snprintf(a.sun_path + 1, sizeof a.sun_path - 1, "qocr-%u", (unsigned)getuid());
    socklen_t len = (socklen_t)(offsetof(sockaddr_un, sun_path) + 1 + n);
    if (bind(fd, (sockaddr *)&a, len) == 0) return fd;
    if (errno == EADDRINUSE) {
        sendto(fd, "cancel", 6, 0, (sockaddr *)&a, len);
        close(fd);
        exit(0);
    }
    close(fd);
    return -1;
}

static std::string first_line(const std::string &t, size_t max) {
    std::string s = t.substr(0, t.find('\n'));
    if (u8_len(s) > max) {
        size_t i = 0;
        for (size_t k = 0; k < max; k++) i = u8_next(s, i);
        s = s.substr(0, i) + "…";
    }
    if (t.find('\n') != std::string::npos) {
        size_t lines = 1;
        for (char c : t) lines += c == '\n';
        s += " (+" + std::to_string(lines - 1) + (lines == 2 ? " line)" : " lines)");
    }
    return s;
}

int main(int argc, char **argv) {
    signal(SIGPIPE, SIG_IGN);
    Config cfg = load_config();
    std::string file, mode_arg;
    bool print = false, copy = true, force_preview = false, no_preview = false;
    for (int i = 1; i < argc; i++) {
        std::string a = argv[i];
        auto val = [&]() -> std::string {
            if (i + 1 >= argc) {
                fprintf(stderr, "qocr: %s needs a value\n", a.c_str());
                exit(2);
            }
            return argv[++i];
        };
        if (a == "-h" || a == "--help") return usage(), 0;
        else if (a == "--version") return puts(VERSION), 0;
        else if (a == "-m" || a == "--mode") mode_arg = val();
        else if (a == "-l" || a == "--lang") cfg.lang = val();
        else if (a == "-f" || a == "--file") file = val();
        else if (a == "-p" || a == "--print") print = true;
        else if (a == "-n" || a == "--no-preview") no_preview = true;
        else if (a == "--preview") force_preview = true;
        else if (a == "--no-copy") copy = false;
        else if (a == "--no-qr") cfg.qr = false;
        else if (a == "--langs") {
            if (!have_cmd("tesseract")) return fprintf(stderr, "qocr: tesseract is not installed\n"), 1;
            for (auto &l : tesseract_langs()) puts(l.c_str());
            return 0;
        } else {
            fprintf(stderr, "qocr: unknown option %s\n", a.c_str());
            usage();
            return 2;
        }
    }
    if (!mode_arg.empty()) cfg.mode = mode_arg;
    Mode fixed = MODE_TEXT;
    bool auto_mode = !parse_mode(cfg.mode, fixed);
    if (auto_mode && cfg.mode != "auto") fprintf(stderr, "qocr: unknown mode \"%s\", using auto\n", cfg.mode.c_str());
    if (no_preview) cfg.preview = false;
    if (force_preview) cfg.preview = true;
    bool from_file = !file.empty();
    if (from_file && !force_preview) cfg.preview = false;  // a file is for scripts unless asked
    bool can_show = getenv("DISPLAY") && *getenv("DISPLAY");
    if (!have_cmd("tesseract")) {
        fprintf(stderr, "qocr: tesseract is not installed\n");
        if (cfg.notify && !from_file) notify("qocr", "tesseract is not installed");
        return 1;
    }

    int inst = from_file ? -1 : claim_instance();
    while (true) {
        Capture cap;
        CaptureStatus st = from_file ? capture_file(file, cap) : capture_region(cfg, cap, inst);
        if (st == CAP_CANCEL) return 0;
        if (st == CAP_FAIL) {
            fprintf(stderr, "qocr: %s\n", cap.error.c_str());
            if (cfg.notify && !from_file) notify("qocr", cap.error);
            return 1;
        }
        Session s(cfg);
        s.img = cap.img;
        std::string text;
        bool ok = false;
        if (cfg.qr && qr_scan(cap.img, s.qr_text)) {
            DBG("QR code: %s\n", s.qr_text.c_str());
            s.mode = MODE_QR;
            text = s.qr_text;
            ok = true;
        } else if (auto_mode) {
            const OcrResult *r = s.result(cfg.psm, inst);
            if (r) {
                s.mode = guess_mode(*r);
                ok = s.text_for(s.mode, text, inst);
            }
        } else {
            s.mode = fixed;
            ok = s.text_for(fixed, text, inst);
        }
        if (!ok && s.error == "cancelled") return 0;
        if (!ok) {
            fprintf(stderr, "qocr: %s\n", s.error.c_str());
            if (cfg.notify && !from_file) notify("qocr", s.error);
            cairo_surface_destroy(cap.img);
            return 1;
        }
        if (trim(text).empty()) {
            if (cfg.notify && !from_file) notify("No text found", "Nothing readable in the selected area");
            if (from_file) fprintf(stderr, "qocr: no text found\n");
            cairo_surface_destroy(cap.img);
            return 1;
        }
        if (print) printf("%s\n", text.c_str()), fflush(stdout);
        bool show = cfg.preview && can_show;
        if (copy && (cfg.copy_immediately || !show)) {
            if (!clipboard_set(text)) {
                fprintf(stderr, "qocr: could not copy (install xclip, xsel or wl-clipboard)\n");
                if (cfg.notify && !from_file) notify("qocr", "Could not copy: install xclip or wl-clipboard");
            } else if (!show && cfg.notify && !from_file)
                notify(s.mode == MODE_QR ? "Copied QR code" : "Copied text", first_line(text, 80));
        }
        if (!show) {
            cairo_surface_destroy(cap.img);
            return 0;
        }
        PopupResult pr = show_preview(cfg, s, text, cap.where, inst);
        cairo_surface_destroy(cap.img);
        if (pr == POP_FAILED) {
            fprintf(stderr, "qocr: cannot open the preview window\n");
            return 0;  // the text is already copied
        }
        if (pr != POP_RETAKE || from_file) return 0;
    }
}
