<div align="center">

# qnote

**A scratchpad that's one hotkey away.**

Phone numbers, commands, a Wi-Fi password: press the hotkey, type, press Esc. Every keystroke is saved.<br>Ctrl+Enter copies the line you're on and hides, so a saved command is back in your terminal in a second.

<img src="assets/qnote.gif" width="600" alt="qnote: adding a line to a note, opening a new note tab, finding 'ssh' across all notes, then Ctrl+Enter to copy that line">

<sub>X11 (XFCE, KDE, GNOME, i3…) · Wayland via XWayland (Hyprland/Omarchy) · Debian/Ubuntu, Arch, Fedora</sub>

</div>

- **Tabs:** several notes side by side. Ctrl+F searches all of them.
- **One key back out:** Ctrl+Enter copies the current line (or the selection) and hides the window.
- **Saved as you type:** atomic writes, synced to disk within a second. Deleted notes are kept in a file, and Ctrl+Shift+T brings them back.
- **Instant, even with big notes:** it waits hidden in the background, and only the paragraphs on screen are laid out.
- Colors, size and every shortcut are configurable; it follows the Omarchy theme.

```sh
cd qnote && ./install.sh --hotkey '<Super>n'   # --hotkey: XFCE, GNOME (others: step 3)
```

## Build and install

### 1. Install the build dependencies
```sh
# Debian / Ubuntu
sudo apt install build-essential pkg-config libx11-dev libxext-dev libxrandr-dev libcairo2-dev libpango1.0-dev libfontconfig-dev

# Arch / Manjaro / EndeavourOS
sudo pacman -S --needed base-devel pkgconf libx11 libxext libxrandr cairo pango fontconfig

# Fedora
sudo dnf install gcc-c++ make pkgconf libX11-devel libXext-devel libXrandr-devel cairo-devel pango-devel fontconfig-devel
```

### 2. Build and install
The easy way: `install.sh` checks dependencies (and offers to install missing ones), builds, installs to `~/.local/bin`, adds an autostart entry and an app launcher entry, and starts the background process.
```sh
cd qnote
./install.sh                       # build + install + autostart + start now
./install.sh --hotkey '<Super>n'   # same, and bind a hotkey (XFCE or GNOME only)
./install.sh --uninstall           # remove binaries + autostart + launcher entry (keeps your notes)
```

Or by hand:
```sh
cd qnote
make                               # outputs build/qnote and build/qnoted
qnote quit                         # stop the old daemon if one is running (it saves first)
make install                       # PREFIX defaults to ~/.local; e.g. make install PREFIX=/usr/local
qnoted &                           # start it hidden (or log out and back in, see autostart below)
```
`make clean` removes `build/`. `make sanitize` builds `build/san/qnoted` with AddressSanitizer and UBSan for testing. A manual install doesn't copy the config; do it yourself if you want it: `install -Dm644 config ~/.config/qnote/config`. After a rebuild, always run `qnote quit` first. The running daemon keeps the old binary until it restarts.

What gets installed:
| Path | What |
|---|---|
| `~/.local/bin/qnote` | the hotkey command (tiny, libc only) |
| `~/.local/bin/qnoted` | the background process with the window |
| `~/.config/autostart/qnote.desktop` | starts `qnoted` hidden at login (written by `install.sh`) |
| `~/.local/share/applications/qnote.desktop` | app launcher entry (written by `install.sh`) |
| `~/.config/qnote/config` | copied from [`config`](config) by `install.sh`, only if you don't have one yet (an existing file or stow symlink is never touched) |

If you install by hand, create the autostart entry yourself so the first hotkey press after login is instant too. It's optional: without it, the first `qnote` starts the daemon, which shows the window in about 100 ms.
```ini
# ~/.config/autostart/qnote.desktop
[Desktop Entry]
Type=Application
Name=qnote
Exec=/home/YOU/.local/bin/qnoted
NoDisplay=true
```
With a bare WM that doesn't read XDG autostart, add `~/.local/bin/qnoted &` to `~/.xinitrc`, or the WM's startup file, instead.

### 3. Bind a hotkey to `~/.local/bin/qnote`
Use the full path, since hotkey daemons often don't have `~/.local/bin` in PATH.

XFCE: Settings > Keyboard > Application Shortcuts > Add, command `/home/YOU/.local/bin/qnote`, then press the keys. Or from the command line (or `./install.sh --hotkey '<Super>n'`):
```sh
xfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Super>n' -n -t string -s ~/.local/bin/qnote
```
Other X11 desktops and window managers:
```sh
# sxhkd (~/.config/sxhkd/sxhkdrc), then reload: pkill -USR1 -x sxhkd
super + n
    ~/.local/bin/qnote

# i3 (~/.config/i3/config)
bindsym $mod+n exec --no-startup-id ~/.local/bin/qnote
```
KDE: System Settings > Shortcuts > Add New > Command. GNOME: Settings > Keyboard > Custom Shortcuts.

Omarchy / Hyprland: add the binding to `~/.config/hypr/bindings.lua`, and the border rule to `~/.config/hypr/hyprland.lua` (qnote draws its own border). Then check with `hyprctl reload && hyprctl configerrors`.
```lua
-- bindings.lua
o.bind("SUPER + N", "Notes", os.getenv("HOME") .. "/.local/bin/qnote")

-- hyprland.lua
o.window("QNote", { border_size = 0, no_shadow = true })
```
The autostart entry from `install.sh` starts the daemon at login where the session runs XDG autostart entries (uwsm does). If `pgrep -a qnoted` shows nothing after a fresh login, add `~/.local/bin/qnoted` to your Hyprland startup commands. Without either, the first hotkey press starts it, which is only a little slower.

`install.sh` already lists qnote in the Omarchy app launcher (Super+Alt+Space). By hand, add `~/.local/share/applications/qnote.desktop`:
```ini
[Desktop Entry]
Type=Application
Name=qnote
GenericName=Scratchpad
Exec=/home/YOU/.local/bin/qnote show
Icon=accessories-text-editor
Terminal=false
Categories=Utility;TextEditor;
```
For Omarchy theme colors, see [Omarchy theme colors](#omarchy-theme-colors).

### Troubleshooting
- Window doesn't appear: run `qnote quit`, then `QNOTE_DEBUG=1 qnoted --show` in a terminal. X errors, slow edits/redraws and the exit reason are printed there.
- `pkg-config ... not found` during `make`: a dev package from step 1 is missing.
- Check whether it's running: `pgrep -a qnoted`.

## Why it's fast
- `qnoted` stays running in the background with the window hidden. Showing it is a single window-map call, with nothing to load.
- `qnote` (the hotkey command) is a 15 KB C program that only sends "toggle" over a unix socket. It starts `qnoted` if it isn't running.
- Text is laid out per paragraph, and only the paragraphs in view are laid out and drawn. A keystroke re-lays out just the paragraph being edited, so typing stays instant in a 1 MB note too. Frames are drawn into a back buffer that is reused, not allocated per keystroke.
- Undo stores only what changed, not a copy of the note per step.

## Use
| Key | Action |
|---|---|
| Esc, small **×** in the tab at the top right | hide (everything is already saved) |
| Ctrl+Enter | copy the current line (or the selection) to the clipboard and hide |
| Ctrl+C | copy the selection, or the current line if nothing is selected (it flashes) |
| Ctrl+N, Ctrl+T, **+** | new note |
| Ctrl+W, small **×** on a tab, middle-click a tab | delete that note (a copy goes to `~/.local/share/qnote/deleted` unless `keep_deleted = false`; on the only note it just empties it) |
| Ctrl+Shift+T | bring back the last deleted note (up to 50, until qnote restarts) |
| Ctrl+Tab / Ctrl+Shift+Tab, Ctrl+PgDn / Ctrl+PgUp, mouse wheel over the tabs | next / previous note |
| Alt+1 … Alt+8, Alt+9 | go to note 1–8, the last note |
| Ctrl+Shift+PgUp / PgDn | move the note left / right |
| Ctrl+F | find in all notes (with text selected, finds that). Enter / Down next, Shift+Enter / Up previous, Esc closes |
| F3 / Shift+F3, Ctrl+G / Ctrl+Shift+G | next / previous match |
| Ctrl+A / X / V / Z / Shift+Z | select all, cut, paste, undo, redo |
| Ctrl+Backspace / Ctrl+Delete, Ctrl+U / Ctrl+K | delete a word, delete to start/end of the line |
| Ctrl+Up / Ctrl+Down | scroll without moving the cursor |
| Ctrl+Shift+R | reload the config |
| Ctrl+P, the pin left of the × | pin / unpin: pinned (the default) stays up when you click another window, only Esc or × hide it; unpinned hides as soon as it loses focus. The last state is remembered |
| Ctrl+Shift+0 | center the window again |
| Mouse | click to place the cursor, drag to select, double-click selects a word, triple-click the line, middle-click pastes, wheel scrolls |
| Drag the background or the top-right tab | move the window anywhere |
| Right-click | menu: Close, Pinned (a check box), Center, New note, Find, Delete note, Restore deleted note, Empty deleted notes, Reload config, Quit qnote (Up/Down + Enter work too, Esc closes it) |

Enter inserts a newline and Tab a tab character. A tab shows the first line of its note. The text box grows with the text from `min_lines` to `max_lines`, then scrolls. A dragged position is reused every time the window opens, until you center it again or the daemon restarts. It's never saved to disk.

All shortcuts except cursor movement, Backspace/Delete, Enter, Tab and Alt+1…9 can be changed in the config (see below).

## Your notes are never lost
Every edit is written to `~/.local/share/qnote/notes` straight away. The write is atomic (temp file plus rename, so a crash leaves either the old or the new file, never half of one). It is also synced to disk (fsync) at most a second after you type, and again on hide and on exit, so a reboot, crash or power cut loses at most the last second of typing. Syncing is batched, never once per keystroke. The cursor position of each note, the current note and the pin state are saved too.

The file is plain text: a `qnote 1` header, then each note starts with a line holding a form feed and its cursor offset. To edit it by hand, run `qnote quit` first, since the daemon rewrites it on the next keystroke.

Deleting a note appends a copy to `~/.local/share/qnote/deleted` with a timestamp, so even a note deleted by accident and not restored with Ctrl+Shift+T can be dug out again. qnote only ever appends to that file and never reads it.

To delete notes for good, pick **Empty deleted notes** in the right-click menu: it removes that file and also forgets the notes Ctrl+Shift+T could bring back. With `keep_deleted = false` no copy is written in the first place, and a deleted note survives only in memory (for Ctrl+Shift+T) until qnote restarts or you empty deleted notes. Removing a file frees its space but doesn't overwrite it, so disk-recovery tools could still find old data; full-disk encryption is what protects against that.

Limits: 1 MiB per note (a longer paste is cut) and 500 notes.

## Commands
`qnote [toggle|show|hide|new|quit|reload]`. `toggle` is the default: it shows the window, or hides it if it's already focused. `new` shows it with an empty note (it reuses an empty note at the end instead of adding another). `quit` saves and stops the background process.

## Config: `~/.config/qnote/config`
Every option is optional; leave out what you don't change. `#` starts a comment, either on its own line or after a value (`font = Sans 12  # note`).
```ini
# Look
font = Sans 10              # font name + size in points, e.g. "JetBrains Mono 11"
width = 560                 # px at 96 dpi; all sizes scale with Xft.dpi
min_lines = 4               # the text box is at least this tall...
max_lines = 16              # ...and grows with the text up to this, then scrolls
tabs = true                 # row of note tabs above the text box
tab_width = 140             # widest a tab gets (px at 96 dpi)

# Layout (px at 96 dpi)
radius = 0                  # text box and tab corner radius
window_radius = 0           # window corner radius, 0 = square (the notch uses 75% of it)
window_padding = 6          # window edge <-> boxes
row_gap = 6                 # tabs <-> text box <-> find bar
box_padding_x = 12          # inside the text box, left/right
box_padding_y = 9           # inside the text box, top/bottom
border_width = 1            # box border (0 = none)
window_border = 1           # window border (0 = none)

# Colors (#rrggbb)
omarchy_theme = false       # true: use the current Omarchy theme's colors instead of the color_* lines below
color_bg = #1b1d23          # window background
color_field = #262931       # text box, current tab
color_border = #3a3f4b      # borders, hover
color_border_focused = #4a5872  # window border while qnote has keyboard focus
color_text = #e8e8ea        # typed text
color_muted = #8b919c       # placeholder, other tabs, match count
color_accent = #4e5c72      # cursor, focused outline, "copied" flash
color_selection = #2f4f7f   # selected text
color_error = #e0707a       # close button hover, "No match"

# Behavior
pinned = true               # first-run pin state (false = hide when another window gets focus)
close_button = true         # small x in a tab above the top-right corner
pin_button = true           # pin toggle next to it (both off = no tab)
context_menu = true         # right-click menu
copy_line_hides = true      # Ctrl+Enter hides the window after copying
keep_deleted = true         # keep a copy of deleted notes in ~/.local/share/qnote/deleted
```

### Omarchy theme colors
With `omarchy_theme = true`, qnote ignores the `color_*` lines and takes its colors from the current Omarchy theme (`~/.local/state/omarchy/current/theme/colors.toml`):

| qnote | Omarchy theme |
|---|---|
| window background | `background` |
| text box, current tab | `lighter_background` |
| borders (window border when unfocused) | `muted` |
| window border when focused | `accent` |
| text | `foreground` |
| placeholder, other tabs | `foreground` blended 40% into `background` |
| cursor, focus outline | `accent` |
| selection | `selection` |
| close button hover, "No match" | `red` |

If no Omarchy theme is found, the `color_*` lines are used. qnote watches the theme folder, so `omarchy theme set` (or picking a theme from the menu) recolors it right away; no hook needed.

### Shortcuts
Each action takes a comma-separated list of combos. Modifiers are `ctrl`, `shift`, `alt` and `super`. Keys use X11 key names: `a`–`z`, `0`–`9`, `Return`, `Escape`, `Tab`, `Up`, `Down`, `Page_Up`, `F1`–`F12`, `Insert`, `Delete`, `space`, `KP_Enter` and so on. Setting an action replaces its defaults, and `none` disables it. Shortcuts are parsed once when the config loads, so they cost nothing per key press.
```ini
key_hide = Escape                    # closes the find bar first when it's open
key_new_note = ctrl+n, ctrl+t
key_delete_note = ctrl+w
key_restore_note = ctrl+shift+t
key_next_note = ctrl+Tab, ctrl+Page_Down
key_prev_note = ctrl+shift+Tab, ctrl+Page_Up
key_move_note_left = ctrl+shift+Page_Up
key_move_note_right = ctrl+shift+Page_Down
key_find = ctrl+f
key_find_next = F3, ctrl+g
key_find_prev = shift+F3, ctrl+shift+g
key_copy = ctrl+c, ctrl+Insert       # copies the current line if nothing is selected
key_copy_line = ctrl+Return, ctrl+KP_Enter
key_cut = ctrl+x, shift+Delete
key_paste = ctrl+v, shift+Insert
key_undo = ctrl+z
key_redo = ctrl+shift+z, ctrl+y
key_select_all = ctrl+a
key_delete_to_start = ctrl+u         # of the line
key_delete_to_end = ctrl+k
key_reload = ctrl+shift+r
key_center = ctrl+shift+0
key_pin = ctrl+p
key_empty_deleted =                  # unbound by default (same as the menu item)
key_quit =                           # unbound by default (stops the daemon)
```
Shortcuts with Shift match the unshifted key too, so `ctrl+shift+0` works even though Shift+0 types `)`. To see typos in shortcut names, run `qnote quit; QNOTE_DEBUG=1 qnoted --show`.

### Applying changes
Press **Ctrl+Shift+R** in qnote, or run `qnote reload`. Everything applies right away, the font and width included.

## Platforms
Debian/Ubuntu, Arch, Fedora. X11 window managers that follow the standard EWMH hints (XFCE, KDE, GNOME on X11, Cinnamon, MATE, i3, Openbox and others) all handle centering, always-on-top and skip-taskbar. On Wayland it runs through XWayland. Hyprland floats it by itself (the window has a fixed size hint that changes only when the text box grows); drop Hyprland's border around it as shown in [step 3](#3-bind-a-hotkey-to-localbinqnote). sway may need a float rule for the `QNote` window class. With a compositor running (always the case on Wayland), the area around the window outline is transparent; without one, the X Shape extension cuts it out. With focus-follows-mouse, the right-click menu keeps qnote focused even where it extends past the window.

The clipboard is served by the background process, so text copied from qnote stays pasteable after the window hides (until `qnote quit`).

Build dependencies: X11, Xext, Xrandr, cairo, pango, fontconfig (dev packages). `install.sh` installs them if they're missing.
