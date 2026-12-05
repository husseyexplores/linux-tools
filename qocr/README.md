<div align="center">

# qocr

**Copy text from anywhere on the screen.**

Press the hotkey, drag over the text, check it, press Enter: it's on your clipboard.<br>Error dialogs, videos, screenshots, scanned PDFs, code. OCR runs locally with [Tesseract](https://github.com/tesseract-ocr/tesseract), so nothing leaves your machine.

<img src="assets/qocr.gif" width="600" alt="qocr: dragging over a screenshot of Python code; the preview shows the code with its indentation, and Enter copies it">

<sub>X11 (XFCE, KDE, GNOME, i3…) · Wayland: Hyprland/Omarchy, sway, river · Debian/Ubuntu, Arch, Fedora</sub>

</div>

- **Keeps code intact:** Code mode rebuilds indentation from where each word sits on screen. Text mode rejoins wrapped paragraphs, Lines keeps every line. The right mode is picked for you.
- **Check before you copy:** a small preview, styled like [qcalc](../qcalc/), where you can fix a character or switch modes. Or set `preview = false` and the text goes straight to the clipboard.
- **QR codes and barcodes** are decoded too.
- Click instead of dragging to grab a whole window.

```sh
cd qocr && ./install.sh --hotkey '<Super><Shift>t'   # --hotkey: XFCE, GNOME (others: step 3)
```

## Build and install

### 1. Install the dependencies
```sh
# Debian / Ubuntu (X11)
sudo apt install build-essential pkg-config libx11-dev libxext-dev libxrandr-dev libcairo2-dev libpango1.0-dev \
                 tesseract-ocr tesseract-ocr-eng xclip zbar-tools libnotify-bin

# Arch / Manjaro / EndeavourOS / Omarchy (Hyprland)
sudo pacman -S --needed base-devel pkgconf libx11 libxext libxrandr cairo pango tesseract tesseract-data-eng \
                        zbar libnotify wl-clipboard grim slurp jq

# Fedora (X11)
sudo dnf install gcc-c++ make pkgconf libX11-devel libXext-devel libXrandr-devel cairo-devel pango-devel \
                 tesseract tesseract-langpack-eng xclip zbar libnotify
```
On Wayland, install `wl-clipboard grim slurp` (plus `jq` on Hyprland) instead of `xclip`. `zbar` (QR codes) and `libnotify` (notifications) are optional.

More languages: `tesseract-ocr-deu` (Debian), `tesseract-data-deu` (Arch), `tesseract-langpack-deu` (Fedora), and so on. Then set `lang = eng+deu` in the config.

### 2. Build and install
The easy way: `install.sh` checks dependencies (and offers to install missing ones), builds, installs to `~/.local/bin`, copies the default config, and adds an app launcher entry.
```sh
cd qocr
./install.sh                                # build + install
./install.sh --hotkey '<Super><Shift>t'     # same, and bind a hotkey (XFCE or GNOME only)
./install.sh --uninstall                    # remove the binary + launcher entry (keeps your config)
```

Or by hand:
```sh
cd qocr
make                               # outputs build/qocr
make install                       # PREFIX defaults to ~/.local; e.g. make install PREFIX=/usr/local
install -Dm644 config ~/.config/qocr/config   # optional
```
`make clean` removes `build/`.

What gets installed:
| Path | What |
|---|---|
| `~/.local/bin/qocr` | the program (no background process) |
| `~/.local/share/applications/qocr.desktop` | app launcher entry (written by `install.sh`) |
| `~/.config/qocr/config` | copied from [`config`](config) by `install.sh`, only if you don't have one yet (an existing file or stow symlink is never touched) |

### 3. Bind a hotkey to `~/.local/bin/qocr`
Use the full path, since hotkey daemons often don't have `~/.local/bin` in PATH.
```sh
# sxhkd (~/.config/sxhkd/sxhkdrc), then reload: pkill -USR1 -x sxhkd
super + shift + t
    ~/.local/bin/qocr

# i3 (~/.config/i3/config)
bindsym $mod+Shift+t exec --no-startup-id ~/.local/bin/qocr

# XFCE from the command line
xfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Super><Shift>t' -n -t string -s ~/.local/bin/qocr
```
KDE: System Settings > Shortcuts > Add New > Command. GNOME: Settings > Keyboard > Custom Shortcuts.

Omarchy / Hyprland: add the binding to `~/.config/hypr/bindings.lua`, and the border rule for the preview to `~/.config/hypr/hyprland.lua` (qocr draws its own border). Then check with `hyprctl reload && hyprctl configerrors`.
```lua
-- bindings.lua
o.bind("SUPER + SHIFT + T", "Copy text from screen", os.getenv("HOME") .. "/.local/bin/qocr")

-- hyprland.lua
o.window("QOcr", { border_size = 0, no_shadow = true })
```
`install.sh` already lists qocr in the Omarchy app launcher (Super+Alt+Space). If you installed by hand, add `~/.local/share/applications/qocr.desktop`:
```ini
[Desktop Entry]
Type=Application
Name=qocr
GenericName=Copy Text from Screen
Exec=/home/YOU/.local/bin/qocr
Icon=edit-select-all
Terminal=false
Categories=Utility;
```
For Omarchy theme colors, see [Omarchy theme colors](#omarchy-theme-colors).

### Troubleshooting
- Nothing happens, or an error: run `QOCR_DEBUG=1 qocr` in a terminal. It prints each step: image size, upscaling, tesseract time, the mode it picked.
- `tesseract language data missing`: install the language pack for each language in `lang` (step 1). `qocr --langs` lists the installed ones.
- Text isn't copied: install `xclip` (X11) or `wl-clipboard` (Wayland).
- `pkg-config ... not found` during `make`: a dev package from step 1 is missing.
- Wayland without wlroots (GNOME, KDE): `grim` can't take screenshots there. Use an X11 session, or take a screenshot with your desktop's tool and run `qocr --file shot.png`.

## Use
Press the hotkey. The screen freezes and dims:

| Do | What happens |
|---|---|
| Drag | select an area |
| Click, or Enter/Space | take the window under the pointer (dashed outline). On the desktop: the whole monitor |
| Esc, right-click, or the hotkey again | cancel |

Then the preview opens. Nothing is copied until you say so:

| Key | Action |
|---|---|
| Enter | copy the text (with your edits) and close |
| Esc, the hotkey again, small **×** in the tab at the top right | close without copying |
| Shift+Enter | new line |
| Ctrl+T / Ctrl+Shift+T, Alt+Right / Alt+Left, click a chip | switch mode: **Text**, **Lines**, **Code** (and **QR** when a code was found) |
| Ctrl+R | select another area |
| Ctrl+C | copy the selection, or everything if nothing is selected (the window stays open) |
| Ctrl+A / X / V / Z / Shift+Z | select all, cut, paste, undo, redo (undo also brings back the text from before a mode switch) |
| Arrows, Home/End, Page Up/Down (with Shift to select, Ctrl for words / start/end) | move the cursor |
| Mouse | click to place the cursor, drag to select, double-click selects a word, triple-click a line, wheel scrolls |
| Drag the background | move the window |
| Ctrl+P, the pin left of the × | pin / unpin: pinned (the default) stays open when you click another window; unpinned closes as soon as it loses focus. The last state is remembered |
| Ctrl+Shift+0 | center the window again |
| Drag the bottom-right corner | resize. The size is kept for the next time too, until **Reset size** in the right-click menu |
| Right-click | menu: Copy, Copy and close, Text / Lines / Code (/ QR code), Select another area, Pinned, Center, Reset size, Close (Up/Down + Enter work too, Esc closes it) |
| **Reset size** (right-click menu) | fit the window to the text of the mode you're in, and forget a dragged size |

The preview is sized to the text when it opens and keeps that size when you switch modes; longer text scrolls. With `copy_immediately = true` the text is also copied as soon as it's read (and again when you switch modes), so Esc keeps it on the clipboard.

### Modes
- **Text**: lines that wrapped on screen are joined back into paragraphs, and words hyphenated across lines are rejoined. Short lines, like menu items or a list, keep their line breaks.
- **Lines**: every line on screen becomes one line, as is.
- **Code**: indentation and spacing are rebuilt from where each word sits on screen. Tesseract drops leading spaces, so qocr works them out from a character grid. Curly quotes and dashes become `'` `"` `-`, and the preview uses a monospace font.
- **QR**: the decoded QR code (or EAN-13 / Code 128 barcode).
- `mode = auto` (the default) picks Code when the text looks like code (symbols such as `{}` `;` `=`, or indented lines ending in `:` `{` `;`), and Text otherwise. A QR code always wins.

### Without the preview
`preview = false` in the config, or `qocr -n`: the text goes straight to the clipboard and a notification shows the first line.

## Commands
```
qocr                      select an area (running it again while open cancels: one hotkey toggles)
qocr -m code              force a mode: auto | text | lines | code
qocr -l eng+deu           languages for this run
qocr -n                   no preview, just copy
qocr -p                   also print the text to stdout
qocr -f shot.png -p       read a PNG instead of the screen (- = stdin); no preview unless --preview
qocr --no-copy, --no-qr, --preview, --langs, --help
```
For example, `grim -g "$(slurp)" - | qocr -f - -p --no-copy` prints the text of a Wayland screenshot.

## Why it's fast
- On X11, qocr copies the screen into a server-side pixmap and shows that, so selecting is instant and the frozen frame is exactly what gets read. Only the selected pixels are ever fetched.
- The image is converted to grayscale, inverted if the background is dark, and scaled so text lines are about 36 px tall. Tesseract is most accurate at that size, and it makes small screen text (or HiDPI text) read reliably. It then goes to `tesseract` over a pipe, with no temp files.
- Reading a selection usually takes 0.2–0.6 s. Code mode runs Tesseract a second time with a page layout that keeps lines intact (`code_psm`).
- There's no background process: nothing runs until you press the hotkey.

## Config: `~/.config/qocr/config`
Every option is optional; leave out what you don't change. `#` starts a comment, either on its own line or after a value. qocr reads the file each time it starts.
```ini
# OCR
lang = eng                  # tesseract languages, e.g. eng+deu (qocr --langs)
mode = auto                 # auto | text | lines | code
psm = 3                     # tesseract page segmentation for text/lines (3 = automatic)
code_psm = 6                # ... and for code (6 = one block of text)
qr = true                   # decode QR codes / barcodes first (needs libzbar)
upscale = 0                 # 0 = automatic, or a fixed factor 1-4
timeout_ms = 15000

# Output
preview = true              # show the preview window
copy_immediately = false    # true: copy as soon as it's read, before Enter (always on without a preview)
notify = true               # notification without preview, or when nothing was found

# Look
font = Sans 10
code_font = Monospace 10
width = 560                 # preview min width (px at 96 dpi; all sizes scale with Xft.dpi)
max_width = 900             # preview max width
max_lines = 18              # then it scrolls
dim = 0.45                  # how dark the screen gets while selecting

# Layout (px at 96 dpi)
radius = 0                  # text box corner radius (also the mode chips)
window_radius = 0           # window corner radius, 0 = square
window_padding = 6
box_padding_x = 12
box_padding_y = 9
border_width = 1            # text box border (0 = none)
window_border = 1           # window border (0 = none)

# Colors (#rrggbb)
omarchy_theme = false       # true: use the current Omarchy theme's colors instead of the color_* lines below
color_bg = #1b1d23          # window background
color_field = #262931       # text box background
color_border = #3a3f4b      # borders
color_border_focused = #4a5872  # window border while the popup has keyboard focus
color_text = #e8e8ea        # text
color_muted = #8b919c       # hints, inactive mode chips
color_accent = #4e5c72      # cursor, focus outline, selection frame, "Copied" flash
color_selection = #2f4f7f   # selected text
color_error = #e0707a       # error messages

# Behavior
pinned = true               # first-run pin state (false = close when another window gets focus)
close_button = true         # small x in a tab above the top-right corner
pin_button = true           # pin toggle next to it (both off = no tab)
context_menu = true         # right-click menu
resize_grip = true          # drag the bottom-right corner to resize (remembered until "Reset size")
```
A resized preview's size is stored in `~/.local/state/qocr/size` (in px at 96 dpi). Without it, the preview fits the text. The pin state is stored in `~/.local/state/qocr/pinned` (`1` or `0`).

### Omarchy theme colors
With `omarchy_theme = true`, qocr ignores the `color_*` lines and takes its colors from the current Omarchy theme (`~/.local/state/omarchy/current/theme/colors.toml`). The same colors are used for the selection frame and dimming in `slurp`.

| qocr | Omarchy theme |
|---|---|
| window background | `background` |
| text box | `lighter_background` |
| borders (window border when unfocused) | `muted` |
| window border when focused | `accent` |
| text | `foreground` |
| hints | `foreground` blended 40% into `background` |
| cursor, focus outline, selection frame | `accent` |
| selection | `selection` |
| errors | `red` |

If no Omarchy theme is found, the `color_*` lines are used. qocr reads the theme each time it starts, so a theme change applies on the next hotkey press.

### Shortcuts
Each action takes a comma-separated list of combos. Modifiers are `ctrl`, `shift`, `alt` and `super`. Keys use X11 key names: `a`–`z`, `0`–`9`, `Return`, `Escape`, `Tab`, `Up`, `Down`, `F1`–`F12`, `Insert`, `Delete`, `space`, `KP_Enter` and so on. Setting an action replaces its defaults, and `none` disables it.
```ini
key_close = Escape
key_copy_close = Return, KP_Enter
key_newline = shift+Return, shift+KP_Enter
key_copy = ctrl+c, ctrl+Insert       # copies everything if nothing is selected
key_cut = ctrl+x, shift+Delete
key_paste = ctrl+v, shift+Insert
key_undo = ctrl+z
key_redo = ctrl+shift+z, ctrl+y
key_select_all = ctrl+a
key_next_mode = ctrl+t, alt+Right
key_prev_mode = ctrl+shift+t, alt+Left
key_retake = ctrl+r
key_center = ctrl+shift+0
key_pin = ctrl+p
key_reset_size =                     # unbound by default
```
Cursor keys, Home/End, Page Up/Down and Backspace/Delete (with their Ctrl/Shift variants) are fixed. To see typos in shortcut names, run `QOCR_DEBUG=1 qocr`.

## Platforms
Debian/Ubuntu, Arch, Fedora.
- **X11** (XFCE, KDE, GNOME on X11, Cinnamon, MATE, i3, Openbox and others): qocr draws its own selection overlay on a frozen copy of the screen, with crosshair, size label and window picking, and copies with `xclip` or `xsel`. The preview follows the standard EWMH hints for always-on-top, skip-taskbar and focus. With a compositor, a rounded window has transparent corners; without one, the X Shape extension cuts them out.
- **Wayland, wlroots-based** (Hyprland/Omarchy, sway, river): the selection uses `slurp` and the screenshot `grim`. On Hyprland, `slurp` also offers the visible windows, so a click picks a whole window (needs `jq`). The text is copied with `wl-copy`. The preview runs through XWayland; Hyprland floats it by itself because the window has a fixed size. Drop Hyprland's border around it as shown in [step 3](#3-bind-a-hotkey-to-localbinqocr). sway may need a float rule for the `QOcr` window class. Without XWayland there's no preview, just the notification.
- With focus-follows-mouse (Hyprland), the window grows transparently under the right-click menu while it's open, so moving onto the menu doesn't focus the window behind it, the same as qcalc.
- Pressing the hotkey while qocr is open cancels it. Only one instance runs at a time, per user.

Build dependencies: X11, Xext, Xrandr, cairo, pango (dev packages). Runtime: `tesseract` with language data, and `xclip`/`xsel` or `wl-clipboard`. Optional: `grim` + `slurp` (+ `jq`) on Wayland, `libzbar` for QR codes, `notify-send` for notifications. `install.sh` installs them if they're missing.
