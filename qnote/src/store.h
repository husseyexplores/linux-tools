// Config and the notes file on disk.
#pragma once
#include <cstddef>
#include <cstdint>
#include <string>
#include <utility>
#include <vector>

// Hard limits, so a huge paste or a hand-edited file can't make the editor crawl.
static const size_t MAX_NOTE_BYTES = 1 << 20;  // per note (larger pastes are cut)
static const size_t MAX_NOTES = 500;

struct Config {
    std::string font = "Sans 10";
    int width = 560;                 // logical px at 96 dpi
    int min_lines = 4;               // the text box is at least this tall...
    int max_lines = 16;              // ...and grows with the text up to this many lines, then scrolls
    bool tabs = true;                // row of note tabs above the text box
    double tab_width = 140;          // widest a tab gets (px at 96 dpi); titles are cut with "…"
    bool pinned = true;              // start pinned (stays up when focus moves away); first run only,
                                     // after that the pin button's last state is kept in the notes file
    bool close_button = true;        // small x at the top right that hides the window
    bool pin_button = true;          // pin toggle left of it
    bool context_menu = true;        // right-click on the background
    bool keep_deleted = true;        // deleting a note also appends a copy to the "deleted" file
    bool copy_line_hides = true;     // key_copy_line (Ctrl+Enter) hides the window after copying
    bool omarchy_theme = false;      // take colors from the current Omarchy theme instead of color_*
    // Layout, in px at 96 dpi (scaled with Xft.dpi)
    double radius = 0;               // text box and tab corner radius
    double window_radius = 0;        // window corner radius
    double window_padding = 6;       // window edge <-> boxes
    double row_gap = 6;              // tabs <-> text box <-> find bar
    double box_padding_x = 12;       // inside the text box, left/right
    double box_padding_y = 9;        // inside the text box, top/bottom
    double border_width = 1;         // box border (0 = none)
    double window_border = 1;        // window border (0 = none)
    // Shortcuts: action -> "ctrl+shift+r, F5" (raw text, parsed by the UI). "none" unbinds.
    std::vector<std::pair<std::string, std::string>> keys;
    uint32_t bg = 0x1b1d23, field = 0x262931, border = 0x3a3f4b, fg = 0xe8e8ea, dim = 0x8b919c,
             accent = 0x4e5c72, sel = 0x2f4f7f, error = 0xe0707a;
    uint32_t border_focused = 0x4a5872;  // window border while the window has keyboard focus
};

struct SavedNote {
    std::string text;
    size_t cursor = 0;
};

struct SavedNotes {
    std::vector<SavedNote> notes;
    size_t current = 0;
    int pinned = -1;  // -1 = not in the file
};

std::string config_path();
const std::string &notes_path();    // ~/.local/share/qnote/notes
const std::string &deleted_path();  // ~/.local/share/qnote/deleted (append-only copy of deleted notes)
std::string omarchy_current_dir();  // holds the current Omarchy theme ("theme/colors.toml")
Config load_config();
bool load_notes(SavedNotes &s);
// Serializes into `buf` (reused between calls, so steady-state saves don't allocate), then writes
// it atomically: temp file + rename. sync: fdatasync the file and fsync the folder (on hide/exit).
struct NoteRef {
    const std::string *text;
    size_t cursor;
};
bool save_notes(const NoteRef *notes, size_t n, size_t current, bool pinned, std::string &buf, bool sync);
void append_deleted(const std::string &text);
bool have_deleted();   // the "deleted" file exists and isn't empty
void clear_deleted();  // remove the "deleted" file
