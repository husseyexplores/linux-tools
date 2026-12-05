<div align="center">

# qdrop

**Phone ⇄ computer over your Wi-Fi. No cloud, no app.**

Press the hotkey and scan the QR code with the phone's camera. Files, photos and text<br>go straight across your local network, in both directions.

<img src="assets/qdrop.gif" height="440" alt="qdrop: the From phone QR code, then two files shared to the phone; the phone downloads one, then uploads a photo and sends a line of text"> &nbsp; <img src="assets/qdrop-phone.png" height="440" alt="What the phone sees: a page with Download all (.zip), a photo preview, per-file Download buttons and a shared link with Copy and Open link">

<sub>The window on the computer · the page the phone opens. X11 · Wayland via XWayland (Hyprland/Omarchy) · Debian/Ubuntu, Arch, Fedora</sub>

</div>

- **Computer → phone:** drag files or folders onto the window, or Ctrl+V copied files, a screenshot or text. The QR code opens a page where the phone downloads them (one by one, or all as a zip) or copies the text.
- **Phone → computer:** the "From phone" QR code opens an upload page. Pick photos or files (several at once) or type text. Files land in `~/Downloads/qdrop/` with a desktop notification, and text goes straight to the clipboard.

A small web server runs only while the window is open, on your Wi-Fi address only, behind random one-time links. Nothing leaves your local network.

```sh
cd qdrop && ./install.sh --hotkey '<Super><Shift>d'   # --hotkey: XFCE, GNOME (others: step 3)
```

## Build and install

### 1. Install the build dependencies
```sh
# Debian / Ubuntu
sudo apt install build-essential pkg-config libcairo2-dev libpango1.0-dev libnotify-bin cargo

# Arch / Manjaro / EndeavourOS / Omarchy
sudo pacman -S --needed base-devel pkgconf cairo pango libnotify rust

# Fedora
sudo dnf install gcc pkgconf cairo-devel pango-devel libnotify cargo
```
Rust can also come from [rustup](https://rustup.rs). `install.sh` installs whatever is missing (it asks first). Nothing else is needed: no libX11, no libqrencode, no Python. qdrop talks to X with [x11rb](https://github.com/psychon/x11rb) and makes the QR code itself. `notify-send` (libnotify) is optional; without it qdrop just doesn't notify.

### 2. Build and install
The easy way: `install.sh` checks dependencies, builds, installs to `~/.local/bin`, adds an autostart entry and an app launcher entry, and starts the background process.
```sh
cd qdrop
./install.sh                              # build + install + autostart + start now
./install.sh --hotkey '<Super><Shift>d'   # same, and bind a hotkey (XFCE or GNOME only)
./install.sh --ufw                        # same, and allow qdrop's ports in ufw (Omarchy; asks for sudo)
./install.sh --uninstall                  # remove binaries + autostart + launcher entry (keeps received files and config)
```

Or by hand:
```sh
cd qdrop
cargo build --release              # outputs target/release/qdrop and target/release/qdropd
qdrop quit                         # stop the old daemon if one is running
install -m755 target/release/qdrop target/release/qdropd ~/.local/bin/
qdropd &                           # start it hidden (or log out and back in, see autostart below)
```
`cargo test` runs the unit tests (HTTP parser, filename sanitizing, zip writer checked with `unzip -t`, config). A manual install doesn't copy the config; do it yourself if you want it: `install -Dm644 config ~/.config/qdrop/config`. After a rebuild, always run `qdrop quit` first. The running daemon keeps the old binary until it restarts.

What gets installed:
| Path | What |
|---|---|
| `~/.local/bin/qdrop` | the hotkey command (tiny, links only libc) |
| `~/.local/bin/qdropd` | the background process with the window and, while it's open, the server |
| `~/.config/autostart/qdrop.desktop` | starts `qdropd` hidden at login (written by `install.sh`) |
| `~/.local/share/applications/qdrop.desktop` | app launcher entry (written by `install.sh`) |
| `~/.config/qdrop/config` | copied from [`config`](config) by `install.sh`, only if you don't have one yet (an existing file or stow symlink is never touched) |

If you install by hand, create the autostart entry yourself so the first hotkey press after login is instant too. It's optional: without it, the first `qdrop` starts the daemon, which shows the window in about 40 ms.
```ini
# ~/.config/autostart/qdrop.desktop
[Desktop Entry]
Type=Application
Name=qdrop
Exec=/home/YOU/.local/bin/qdropd
NoDisplay=true
```
With a bare WM that doesn't read XDG autostart, add `~/.local/bin/qdropd &` to `~/.xinitrc`, or the WM's startup file, instead.

### 3. Bind a hotkey to `~/.local/bin/qdrop`
Use the full path, since hotkey daemons often don't have `~/.local/bin` in PATH.

XFCE: Settings > Keyboard > Application Shortcuts > Add, command `/home/YOU/.local/bin/qdrop`, then press the keys. Or from the command line (or `./install.sh --hotkey '<Super><Shift>d'`):
```sh
xfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Super><Shift>d' -n -t string -s ~/.local/bin/qdrop
```
Other X11 desktops and window managers:
```sh
# sxhkd (~/.config/sxhkd/sxhkdrc), then reload: pkill -USR1 -x sxhkd
super + shift + d
    ~/.local/bin/qdrop

# i3 (~/.config/i3/config)
bindsym $mod+Shift+d exec --no-startup-id ~/.local/bin/qdrop
```
KDE: System Settings > Shortcuts > Add New > Command. GNOME: Settings > Keyboard > Custom Shortcuts.

Omarchy / Hyprland: add the binding to `~/.config/hypr/bindings.lua`, and the border rule to `~/.config/hypr/hyprland.lua` (qdrop draws its own border). Then check with `hyprctl reload && hyprctl configerrors`.
```lua
-- bindings.lua
o.bind("SUPER + SHIFT + D", "Phone drop", os.getenv("HOME") .. "/.local/bin/qdrop")

-- hyprland.lua
o.window("QDrop", { border_size = 0, no_shadow = true })
```
**Omarchy's firewall.** Omarchy turns on ufw with incoming connections denied, so until qdrop's port is allowed the phone just sees "can't connect". qdrop shows a yellow hint in the window when ufw is on and no phone has connected yet. Allow the port range once (or run `./install.sh --ufw`, which does this):
```sh
sudo ufw allow from 192.168.0.0/16 to any port 28317:28326 proto tcp comment qdrop
```
If your Wi-Fi hands out `10.x.x.x` or `172.16–31.x.x` addresses, use `10.0.0.0/8` or `172.16.0.0/12` instead. The range covers the fallback ports qdrop tries when 28317 is taken. (28317 is below the range Linux picks outgoing ports from, 32768 and up, and away from LocalSend's 53317, so the two never collide.) With `port = 0` (any free port) there is no fixed port to allow, so keep a fixed port when a firewall is on.

**Drag and drop on Hyprland.** qdrop runs through XWayland. Dragging from a native Wayland app (Nautilus on Omarchy) into an XWayland window works on recent Hyprland versions but has been unreliable on some. If a drop doesn't register, copy the files in the file manager (Ctrl+C) and press Ctrl+V in qdrop. The clipboard bridge between Wayland and X11 is reliable. `qdrop FILE...` from a terminal works too.

The autostart entry from `install.sh` starts the daemon at login where the session runs XDG autostart entries (uwsm does). If `pgrep -a qdropd` shows nothing after a fresh login, add `~/.local/bin/qdropd` to your Hyprland startup commands. Without either, the first hotkey press starts it, which is only a little slower.

`install.sh` already lists qdrop in the Omarchy app launcher (Super+Alt+Space). For Omarchy theme colors, see [Omarchy theme colors](#omarchy-theme-colors).

### Troubleshooting
- **The phone can't open the page:**
  - Is the phone on the same Wi-Fi? Guest networks and "AP isolation" block devices from reaching each other.
  - Is a firewall on? See the ufw notes above. `sudo ufw status` shows the rules.
  - With several networks (Wi-Fi plus Ethernet, or a VPN), press Ctrl+N to switch which address qdrop uses. The address in use is shown under the QR code.
- **The phone scanner doesn't offer to open the link:** set `qr_uppercase = false`. Some scanners only recognize lower-case `http://` links.
- **Window doesn't appear:** run `qdrop quit`, then `QDROP_DEBUG=1 qdropd --show` in a terminal. X errors, requests that were refused and the exit reason are printed there.
- **Check whether it's running:** `pgrep -a qdropd`.

## Use
Press the hotkey. With nothing shared yet, qdrop opens on **From phone**: scan that QR code to send something to the computer. Drop or paste something and it switches to **To phone**: scan that QR code to get it on the phone. Tab switches between the two.

| Key | Action |
|---|---|
| Esc, small **×** in the tab at the top right | hide (this stops the server) |
| Tab | switch between "To phone" and "From phone" |
| Drag files or folders onto the window | share them |
| Ctrl+V, Shift+Insert | share what's on the clipboard: copied files, an image (a screenshot), or text |
| Middle-click | the same with the primary selection |
| Delete, Backspace, small **×** on a row | stop sharing the newest item / that item |
| Ctrl+Delete, **Clear** | stop sharing everything |
| Ctrl+C, click the QR code or the link | copy the link (to open it on a laptop, or to send it) |
| Ctrl+O, click "Saving to …" | open the save folder |
| Ctrl+Shift+O, **Change** | change the save folder (type a path, Tab completes folder names, Enter saves it to the config). Greyed out while an upload is running or paused, so a batch never ends up split over two folders |
| Click a received file / text | open the file / copy the text again |
| Ctrl+N | switch to the next network interface |
| Ctrl+Shift+R | reload the config |
| Ctrl+P, the pin left of the × | pin / unpin. Pinned (the default) stays up when you click another window. Unpinned hides when it loses focus, but never during a transfer or a drag |
| Ctrl+Shift+0 | center the window again |
| Drag the background or the top-right tab | move the window anywhere |
| Right-click | menu: Close, Pinned, Center, Paste, Copy link, Clear shared items, Open save folder, Change save folder…, Switch network, Reload config, Quit qdrop (Up/Down + Enter work too, Esc closes it) |

On the phone:
- **To phone page:**
  - One card per item: a Download button and a preview for photos.
  - "Download all (.zip)" when there are several files or a folder.
  - Text with a Copy button, plus "Open link" when the text is a link.
- **From phone page:**
  - "Choose photos or files" picks several at once. They upload one after another, each with its own progress bar.
  - **Uploads resume.** If the connection breaks (Wi-Fi drops, the phone switches networks, the screen locks), the page keeps retrying and continues from the last byte the computer has, instead of starting over. The window shows the file as "paused · N%" meanwhile. After 3 minutes without getting through, the file gets a **Resume** button. A resume works as long as qdrop stays open: hiding it (or the idle timeout) deletes unfinished uploads.
  - A text box sends text to the computer's clipboard.

The window shows each transfer with its progress and speed, a ✓ next to items the phone has downloaded, and what arrived from the phone. Several files arriving together give one notification ("12 files received") with an Open folder button.

qdrop hides itself after `idle_timeout` (5 minutes) without a transfer, which also stops the server. Items you shared stay in the list until you remove them or qdrop restarts, but every time the window opens the links are new. A QR code photographed earlier is useless.

### Folders and "download all"
A dropped folder is offered as a zip. So is "Download all" when several files are shared. The zip is uncompressed ("stored"), so it's built while it is sent, with no temp file, and the phone shows real progress. Zip64 kicks in for files over 4 GB. qdrop computes the files' checksums in the background right after you share them (at disk speed); the window shows "Preparing zip… N%" for big folders. Inside a folder, symlinks and special files are skipped (the page says how many), and nothing outside the folder can be reached. If a file changes after it was shared, its download stops rather than sending something that doesn't match.

### iPhone and Android notes
- **Android (Chrome):** downloads go to Downloads. It may ask once to allow several downloads from the page.
- **iPhone (Safari):**
  - Downloads go to Files › Downloads. To save a photo to Photos, long-press its preview on the page.
  - When uploading, iOS converts HEIC photos to JPEG unless you pick "Original" in the photo picker's options.
- **Screen lock:** phones pause browser uploads when the screen locks. The upload continues when you unlock it, but it's quicker to keep the screen on during a long one.
- **No folder uploads from the phone:** phone browsers can only pick files.

## Security
qdrop's whole job is to open a door into your computer for a few minutes, so it is built to keep that door small.

- **Two separate links**, each with a random 128-bit token (from the kernel's `getrandom`, compared in constant time):
  - The "To phone" link can only read what you shared.
  - The "From phone" link can only upload into the save folder.
  - Nothing else on the computer is reachable, and new tokens are made every time the window opens.
- **The server runs only while the window is open.** Hiding qdrop (Esc, ×, idle timeout, `close_after_transfer`) stops it and cuts open connections.
- **Bound to one address:** the Wi-Fi/LAN IPv4 address, never `0.0.0.0`. Connections from outside that interface's subnet are refused, and requests must name that exact address as their Host (blocks DNS-rebinding tricks).
- **Tripwire:** after 20 requests with a wrong token, the server stops. Guessing a 128-bit token is hopeless anyway; this catches scanners.
- **A deliberately small HTTP parser:**
  - GET, HEAD and PUT only, 8 KB of headers at most.
  - No chunked bodies, a `Content-Length` is required, and anything malformed gets an error and a closed connection.
  - Read and write timeouts, and at most 16 connections at once.
  - qdrop is written in Rust with `unsafe` code forbidden (`#![forbid(unsafe_code)]`), so the parser and everything else get memory safety from the compiler.
- **Uploads can't escape the save folder or overwrite anything:**
  - The filename from the phone is cut to its last component. Control characters, path separators, bidi overrides (which can disguise `evil.exe` as `exe.jpg`) and leading dots (no hidden files, no `..`) are removed, and names are capped at 200 bytes.
  - A file is written to a private `.qdrop-….part` file (`O_EXCL|O_NOFOLLOW`) and renamed into place with `RENAME_NOREPLACE` only once it is complete and synced. An existing `photo.jpg` makes the new one `photo (2).jpg`.
  - An interrupted upload's part file is kept only while qdrop is open, so the phone can resume it. Only the page that started it can continue it: each file gets its own random 128-bit upload id, and the computer checks the name, the size and the exact byte offset. At most 64 unfinished uploads are kept (the oldest goes first). Hiding qdrop deletes them, and leftovers from a crash are removed at the next start.
  - Free space is checked before writing (with 64 MB to spare), and `max_upload` caps each file.
- **Downloads serve only what you shared.** A shared file is opened when you share it and sent from that open handle, so changing what the path points to afterwards changes nothing. Files are sent as attachments, and types a browser would render as a page (HTML, SVG, XML) are sent as plain bytes.
- **Phone pages are locked down:** a strict Content-Security-Policy (one inline script, allowed by a per-response nonce, no external anything), `Referrer-Policy: no-referrer` (the token never leaks to a link you open), `nosniff`, no framing, no caching, and all file names and text HTML-escaped.
- **Only you control the daemon.** The `qdrop` command talks to `qdropd` over an abstract unix socket, and the daemon checks that the sender is the same user (`SO_PEERCRED`).
- **No HTTPS, on purpose.** A self-signed certificate would put a full-page security warning on every phone, every time. Without HTTPS, someone on the same Wi-Fi could watch, or in theory tamper with, a transfer while qdrop is open. On your home WPA2/WPA3 network that means someone who already has your Wi-Fi password and is actively attacking. qdrop shows the network name under the QR code and a red warning on an open (passwordless) Wi-Fi, where anyone nearby can read the traffic. Don't send secrets over café Wi-Fi.
- **Text from the phone goes to your clipboard** (`copy_received_text`). Only someone holding the upload link can send it, but look before pasting received text into a terminal.

## Why it's fast
- `qdropd` stays running in the background with the window hidden. Showing it maps the window and starts a listening socket: about 20 ms.
- `qdrop` (the hotkey command) only sends "toggle" over a unix socket and links nothing but libc. It starts `qdropd` if it isn't running.
- Downloads use `sendfile()`, straight from the page cache to the socket, with no copies through qdrop. Uploads are written in 256 KB chunks. Either way the Wi-Fi is the limit.
- The zip is streamed, never written to disk, and its checksums are computed while you're still picking up the phone.
- The QR code is made once per link and kept. During a transfer the window redraws a few times a second, not once per network packet.

## Command line
`qdrop` is the command for the hotkey and for scripts. It sends one command to the background process (`qdropd`) and exits right away, starting `qdropd` first if it isn't running.

### Show and hide the window
```bash
qdrop            # toggle: show the window, or hide it if it is focused (bind this to the hotkey)
qdrop toggle     # the same
qdrop show       # show it (if it's already up, just bring it to the front)
qdrop hide       # hide it: stops the server, so the links stop working
```

### Share files and folders (computer → phone)
Paths can be relative or absolute. qdrop opens the window on **To phone**, so the next step is scanning the QR code.
```bash
qdrop photo.jpg                      # one file
qdrop *.pdf                          # several files: the phone also gets "Download all (.zip)"
qdrop ~/Music/album                  # a folder: sent as a zip
qdrop report.pdf ~/Pictures/trip     # files and folders mixed
qdrop -- show                        # a file named like a command ("show", "quit") or starting with "-"
```
Running it again adds to what is already shared. A path that doesn't exist is an error (exit status 1), and nothing is shared.

### Share text (computer → phone)
The phone gets the text with a Copy button, and an "Open link" button when the text is a link.
```bash
qdrop --text "https://example.com/some/long/link"
qdrop --text call me back at 4        # several words are joined with spaces
pwgen 24 1 | qdrop --text             # what a command prints (stdin)
qdrop --text - < notes.txt            # a text file's contents ("-" means stdin)
xclip -o -selection clipboard | qdrop --text   # the clipboard (or just press Ctrl+V in the window)
```
Text is cut at `max_text` (1 MB by default). Empty text is an error.

### Control the background process
```bash
qdrop reload     # re-read ~/.config/qdrop/config (same as Ctrl+Shift+R)
qdrop quit       # stop qdropd (the next `qdrop` starts it again)
qdrop --help
```

### Receive from the phone
Nothing to type: run `qdrop`. It opens on **From phone** when nothing is shared (Tab switches to it otherwise). Files land in `save_dir` (`~/Downloads/qdrop`). Text from the phone goes to the clipboard.

### From a file manager
- **Thunar:** Edit › Configure custom actions › +, Command `~/.local/bin/qdrop %F`, then tick every file type on the Appearance Conditions tab. Right-click › your action.
- **Nautilus:** save `#!/bin/sh` + `exec ~/.local/bin/qdrop "$@"` as `~/.local/share/nautilus/scripts/Send to phone`, `chmod +x` it, then right-click › Scripts.
- **Dolphin, Nemo and others:** "Open with" › Other application › `~/.local/bin/qdrop`.

### `qdropd`
```bash
qdropd                       # the background process (started by `qdrop` and by the autostart entry)
qdropd --show                # start it with the window shown
QDROP_DEBUG=1 qdropd --show  # print debug output: interfaces, requests, refusals
qdropd --headless photo.jpg "text:hello"   # only the server, no window: prints the two links and every event
```
`--headless` takes the same files and folders as `qdrop`, plus `text:...` items. It's for testing with `curl` and for scripts, and stops on Ctrl+C or after the tripwire. It uses the config's `port`, `interface`, `save_dir` and limits.

### With curl
Use the two links `qdropd --headless` prints: `send` is "To phone", `recv` is "From phone".
```bash
SEND=http://192.168.1.16:28317/SENDTOKEN…   # your own links
RECV=http://192.168.1.16:28317/RECVTOKEN…

curl -O "$SEND/f/1/photo.jpg"                                    # shared item 1 (items count up from 1)
curl -OJ "$SEND$(curl -s "$SEND" | grep -o '/zip/[^"]*' | head -1)"   # "Download all" as a zip
curl -T notes.txt "$RECV/t"                                      # send text to the clipboard
curl -T big.mp4 "$RECV/u?name=big.mp4"                           # upload a file in one go (no resume)
```
A resumable upload, the way the phone page does it. The id is any 32 hex characters you pick:
```bash
id=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n'); size=$(stat -c %s big.mp4)
curl -T big.mp4 "$RECV/u/$id?name=big.mp4&size=$size&offset=0"   # …the connection breaks off

curl -s "$RECV/u/$id"                                             # {"offset":4000000,"size":9000000}
off=$(curl -s "$RECV/u/$id" | sed 's/.*"offset":\([0-9]*\).*/\1/')
tail -c +$((off + 1)) big.mp4 | curl -T - -H "Content-Length: $((size - off))" -H 'Transfer-Encoding:' \
  "$RECV/u/$id?name=big.mp4&size=$size&offset=$off"               # sends only the rest
```
`-H 'Transfer-Encoding:'` stops curl from sending stdin chunked, which qdrop refuses. A wrong offset gets `409` with the right one in the reply.

## Config: `~/.config/qdrop/config`
Every option is optional; leave out what you don't change. `#` starts a comment, either on its own line or after a value (`port = 28317  # note`).
```ini
# Network
port = 28317                # the next nine are tried when it's taken; 0 = any free port (no fixed port to allow in a firewall)
interface = auto            # interface name (wlan0) or IPv4 address; auto = the one with the default route
idle_timeout = 300          # seconds without a transfer before qdrop hides and stops the server (0 = never)
close_after_transfer = false  # hide a moment after a download/upload finishes
qr_uppercase = true         # upper-case URL in the QR code: a smaller code (false if a scanner won't open it)

# Receiving
save_dir = ~/Downloads/qdrop  # also changeable in the window (Change / Ctrl+Shift+O), which rewrites this line
max_upload = 8G             # largest file the phone may send (K, M, G, T)
max_text = 1M               # largest text sent from the phone or pasted to share
copy_received_text = true   # text from the phone goes to the clipboard
notify = true               # desktop notification when something arrives

# Look
font = Sans 10              # font name + size in points
width = 380                 # px at 96 dpi; all sizes scale with Xft.dpi
qr_size = 240               # px at 96 dpi
max_rows = 6                # list rows before "+ N more"

# Layout (px at 96 dpi)
radius = 0                  # list box and tab corner radius
window_radius = 0           # window corner radius, 0 = square (the notch uses 75% of it)
window_padding = 6          # window edge <-> boxes
row_gap = 6                 # space between rows
box_padding_x = 12          # inside the list box, left/right
box_padding_y = 9
border_width = 1            # box border (0 = none)
window_border = 1           # window border (0 = none)

# Colors (#rrggbb)
omarchy_theme = false       # true: use the current Omarchy theme's colors instead of the color_* lines below
color_bg = #1b1d23          # window background
color_field = #262931       # list box, current tab, menu
color_border = #3a3f4b      # borders
color_border_focused = #4a5872  # window border while qdrop has keyboard focus
color_text = #e8e8ea        # text
color_muted = #8b919c       # sizes, URL, hints
color_accent = #4e5c72      # progress bars, focused field, drop highlight
color_selection = #2f4f7f   # hovered menu item, drop zone while dragging
color_error = #e0707a       # errors, close button hover
color_warning = #e5c07b     # the firewall hint
color_ok = #8fbf7f          # "downloaded" checks, confirmations

# Behavior
pinned = true               # first state of the pin (false = hide when another window gets focus)
close_button = true         # small x in a tab above the top-right corner
pin_button = true           # pin toggle next to it (both off = no tab)
context_menu = true         # right-click menu
```

### Omarchy theme colors
With `omarchy_theme = true`, qdrop ignores the `color_*` lines and takes its colors from the current Omarchy theme (`~/.local/state/omarchy/current/theme/colors.toml`):

| qdrop | Omarchy theme |
|---|---|
| window background | `background` |
| list box, current tab | `lighter_background` |
| borders (window border when unfocused) | `muted` |
| window border when focused | `accent` |
| text | `foreground` |
| sizes, URL, hints | `foreground` blended 40% into `background` |
| progress, focus | `accent` |
| hover, drop zone | `selection` |
| errors | `red` |
| warnings | `yellow` |
| downloaded checks | `green` |

If no Omarchy theme is found, the `color_*` lines are used. qdrop watches the theme folder, so `omarchy theme set` (or picking a theme from the menu) recolors it right away; no hook needed. The QR code always stays black on white, which is what phone cameras need.

### Shortcuts
Each action takes a comma-separated list of combos. Modifiers are `ctrl`, `shift`, `alt` and `super`. Keys use X11 key names: `a`–`z`, `0`–`9`, `Return`, `Escape`, `Tab`, `Delete`, `BackSpace`, `Insert`, `F1`–`F12`, `space` and so on. Setting an action replaces its defaults, and `none` disables it.
```ini
key_hide = Escape
key_switch = Tab, shift+Tab
key_paste = ctrl+v, shift+Insert
key_copy_link = ctrl+c
key_remove_last = Delete, BackSpace
key_clear = ctrl+Delete
key_open_folder = ctrl+o
key_change_folder = ctrl+shift+o
key_next_network = ctrl+n
key_reload = ctrl+shift+r
key_center = ctrl+shift+0
key_pin = ctrl+p
key_quit =                           # unbound by default (stops the daemon)
```
Shortcuts match the unshifted key, so `ctrl+shift+0` works even though Shift+0 types `)`. To see typos in shortcut names, run `qdrop quit; QDROP_DEBUG=1 qdropd --show`.

### Applying changes
Press **Ctrl+Shift+R** in qdrop, or run `qdrop reload`. Everything applies right away. A changed `port` or `interface` restarts the server with new links.

## Platforms
Debian/Ubuntu, Arch, Fedora. X11 window managers that follow the standard EWMH hints (XFCE, KDE, GNOME on X11, Cinnamon, MATE, i3, Openbox and others) all handle centering, always-on-top and skip-taskbar. On Wayland it runs through XWayland. Hyprland floats it by itself (the window has a fixed size hint); drop Hyprland's border around it as shown in [step 3](#3-bind-a-hotkey-to-localbinqdrop). sway may need a float rule for the `QDrop` window class. With a compositor running (always the case on Wayland), the area around the window outline is transparent; without one, the X Shape extension cuts it out. The right-click menu opens inside the window, so focus-follows-mouse compositors don't steal focus from it.

Drag and drop uses XDND (version 5), so it works from any X11 file manager (Thunar, Nemo, Caja, Dolphin, PCManFM) and from XWayland apps. The wifi name comes from NetworkManager (`nmcli`) or iwd (`iwctl`, Omarchy). Without either, the interface name is shown. IPv4 only.

Build dependencies: Rust, cairo, pango (dev packages). `install.sh` installs them if they're missing.

## Later
Ideas for after v1:
- trusted phones (pair once, and a bookmark on the phone works whenever qdrop is open)
- clipboard sync
- HTTPS with a pinned certificate
- IPv6
- a native Wayland window for drag and drop on Hyprland
