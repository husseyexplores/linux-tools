<div align="center">

# qnet

**Why is my internet slow, and what is using it?**

A hotkey popup that answers in one look: live throughput, Wi-Fi quality, router / internet / DNS checks,<br>a hint that names the likely culprit, bandwidth per process, and a speed test that measures bufferbloat.

<img src="assets/qnet.gif" width="560" alt="qnet: live download and upload graph, Wi-Fi signal and link, ping to router, internet and DNS, per-process bandwidth, then a speed test (fast-forwarded) with download, upload and latency under load">

<sub>Speed test fast-forwarded. X11 (XFCE, KDE, GNOME, i3…) · Wayland via XWayland (Hyprland/Omarchy) · Debian/Ubuntu, Arch, Fedora</sub>

</div>

- **Throughput** down and up, with a graph of the last minute.
- **The link**: Wi-Fi network, band, signal strength (dBm), bitrate and how many packets get resent, or the wired link speed; the interface, local IPv4/IPv6 address and gateway.
- **Health checks**: ping to your router and to the internet (1.1.1.1), with loss and jitter, and how long a DNS lookup takes.
- **A hint** that names the likely culprit: *Wi-Fi* (weak signal, retries, slow link to the router), *the local network or router*, *the ISP* (router fine, internet not), *DNS*, or *a busy link* (one program using most of it while latency goes up).
- **Bandwidth per process**, busiest first, like nethogs but readable. Right-click a process to end it (asks first).
- **A speed test** on demand: download and upload speed, and how much latency grows while the link is full (bufferbloat). Click Start (or Ctrl+T); Stop and Reset are next to it.

Esc hides it. While hidden it does nothing at all: no sampling, no timers, no open sockets.

```sh
cd qnet && ./install.sh --hotkey '<Super>i'   # --hotkey: XFCE, GNOME (others: step 3)
```

## Build and install

### 1. Install the build dependencies
```sh
# Debian / Ubuntu
sudo apt install build-essential pkg-config libx11-dev libxext-dev libxrandr-dev libcairo2-dev libpango1.0-dev libfontconfig-dev libcap2-bin

# Arch / Manjaro / EndeavourOS
sudo pacman -S --needed base-devel pkgconf libx11 libxext libxrandr cairo pango fontconfig libcap

# Fedora
sudo dnf install gcc-c++ make pkgconf libX11-devel libXext-devel libXrandr-devel cairo-devel pango-devel fontconfig-devel libcap
```
`libcap2-bin` / `libcap` only provide the `setcap` command for [the optional privilege](#privileges-what-qnet-needs-and-why).

### 2. Build and install
The easy way: `install.sh` checks dependencies (and offers to install missing ones), builds, installs to `~/.local/bin`, asks whether to give the capture helper its one capability (with sudo), adds an autostart entry and an app launcher entry, and starts the background process.
```sh
cd qnet
./install.sh                       # build + install + autostart + start now
./install.sh --hotkey '<Super>i'   # same, and bind a hotkey (XFCE or GNOME only)
./install.sh --no-setcap           # never ask for sudo; the process list covers TCP only
./install.sh --uninstall           # remove binaries + autostart + launcher entry (keeps your config)
```

Or by hand:
```sh
cd qnet
make                               # outputs build/qnet, build/qnetd and build/qnet-cap
qnet quit                          # stop the old daemon if one is running
make install                       # PREFIX defaults to ~/.local; e.g. make install PREFIX=/usr/local
sudo setcap cap_net_raw=ep ~/.local/bin/qnet-cap   # optional, see "Privileges" below
qnetd &                            # start it hidden (or log out and back in, see autostart below)
```
`make clean` removes `build/`. `make sanitize` builds `build/san/` with AddressSanitizer and UBSan (see [Testing](#testing)). A manual install doesn't copy the config; do it yourself if you want it: `install -Dm644 config ~/.config/qnet/config`. After a rebuild, always run `qnet quit` first. The running daemon keeps the old binary until it restarts.

`make install` replaces `qnet-cap` only when its source changed (a hash in `~/.local/lib/qnet/qnet-cap.src` records what's installed), because replacing the file drops its capability. A compiler update alone doesn't count. When it did change, `install.sh` asks to set it again.

What gets installed:
| Path | What |
|---|---|
| `~/.local/bin/qnet` | the hotkey command (tiny, libc only) |
| `~/.local/bin/qnetd` | the background process with the window, runs without privileges |
| `~/.local/bin/qnet-cap` | the packet-counting helper (mode 0700, optionally `cap_net_raw`) |
| `~/.config/autostart/qnet.desktop` | starts `qnetd` hidden at login (written by `install.sh`) |
| `~/.local/share/applications/qnet.desktop` | app launcher entry (written by `install.sh`) |
| `~/.config/qnet/config` | copied from [`config`](config) by `install.sh`, only if you don't have one yet (an existing file or stow symlink is never touched) |
| `~/.local/state/qnet/state` | the pin button's last state and the speed test server you picked |
| `~/.local/lib/qnet/qnet-cap.src` | which `qnet-cap` source is installed (so updates keep its capability when it didn't change) |

If you install by hand, create the autostart entry yourself so the first hotkey press after login is instant too. It's optional: without it, the first `qnet` starts the daemon, which shows the window in about 100 ms.
```ini
# ~/.config/autostart/qnet.desktop
[Desktop Entry]
Type=Application
Name=qnet
Exec=/home/YOU/.local/bin/qnetd
NoDisplay=true
```
With a bare WM that doesn't read XDG autostart, add `~/.local/bin/qnetd &` to `~/.xinitrc`, or the WM's startup file, instead.

### 3. Bind a hotkey to `~/.local/bin/qnet`
Use the full path, since hotkey daemons often don't have `~/.local/bin` in PATH.

XFCE: Settings > Keyboard > Application Shortcuts > Add, command `/home/YOU/.local/bin/qnet`, then press the keys. Or from the command line (or `./install.sh --hotkey '<Super>i'`):
```sh
xfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Super>i' -n -t string -s ~/.local/bin/qnet
```
Other X11 desktops and window managers:
```sh
# sxhkd (~/.config/sxhkd/sxhkdrc), then reload: pkill -USR1 -x sxhkd
super + i
    ~/.local/bin/qnet

# i3 (~/.config/i3/config)
bindsym $mod+i exec --no-startup-id ~/.local/bin/qnet
```
KDE: System Settings > Shortcuts > Add New > Command. GNOME: Settings > Keyboard > Custom Shortcuts.

Omarchy / Hyprland: add the binding to `~/.config/hypr/bindings.lua`, and the border rule to `~/.config/hypr/hyprland.lua` (qnet draws its own border). Pick a key Omarchy doesn't use yet. Then check with `hyprctl reload && hyprctl configerrors`.
```lua
-- bindings.lua
o.bind("SUPER + I", "Network", os.getenv("HOME") .. "/.local/bin/qnet")

-- hyprland.lua
o.window("QNet", { border_size = 0, no_shadow = true })
```
The autostart entry from `install.sh` starts the daemon at login where the session runs XDG autostart entries (uwsm does). If `pgrep -a qnetd` shows nothing after a fresh login, add `~/.local/bin/qnetd` to your Hyprland startup commands. Without either, the first hotkey press starts it, which is only a little slower.

`install.sh` already lists qnet in the Omarchy app launcher (Super+Alt+Space). By hand, add `~/.local/share/applications/qnet.desktop`:
```ini
[Desktop Entry]
Type=Application
Name=qnet
GenericName=Network Monitor
Exec=/home/YOU/.local/bin/qnet show
Icon=network-wireless
Terminal=false
Categories=Utility;Network;Monitor;
```
For Omarchy theme colors, see [Omarchy theme colors](#omarchy-theme-colors).

### Troubleshooting
- Window doesn't appear: run `qnet quit`, then `QNET_DEBUG=1 qnetd --show` in a terminal. X errors, slow samples/redraws and the exit reason are printed there.
- What does qnet see, without a window (also over ssh): `qnetd --report` samples for 3 seconds and prints everything, including the diagnosis (`qnetd --report 10` for longer).
- The footer says **TCP only**: the helper has no capability (see below), or it's missing next to `qnetd`.
- Router and Internet say **ping not allowed**: your system disables unprivileged ping sockets. `sysctl net.ipv4.ping_group_range` must include your group (systemd sets `0 2147483647` by default; some distributions don't).
- Router says **no ping reply** while the internet answers: many routers ignore ping. That's not a problem, and qnet doesn't count it as one.
- `pkg-config ... not found` during `make`: a dev package from step 1 is missing.

## Privileges: what qnet needs and why
Everything except one part runs as you, without any privilege: the window, throughput, Wi-Fi details (nl80211), routes and addresses, ping (unprivileged ping sockets), DNS, and mapping sockets to processes (your own processes' `/proc/<pid>/fd`).

**Per-process bandwidth** is the hard part. Linux keeps no per-process byte counters. qnet has two ways to get them:

1. **Without privileges (TCP only).** The kernel's socket diagnostics (`sock_diag`, what `ss -ti` uses) report how many bytes each TCP connection has sent and received. qnet reads these counters, which are exact and cheap. UDP has no such counters, so UDP traffic shows up as **other (UDP, system)**: that includes QUIC (HTTP/3, used by Chrome, Brave, Firefox and YouTube), video calls, games and VPN tunnels. On a typical desktop that's often most of the traffic.
2. **With `cap_net_raw` on `qnet-cap` (all traffic).** This is what nethogs and bandwhich do: count captured packets per connection. They usually run entirely as root. qnet keeps the privilege in a small C helper (about 340 lines) instead:
   - The helper opens one packet socket. A filter in the kernel lets through only the **first 128 bytes of each packet (the IP and TCP/UDP headers, never the data)**, only IPv4/IPv6, only packets to or from this machine, and never loopback. The filter is locked (`SO_LOCK_FILTER`), so it can't be removed afterwards.
   - It then **drops every capability** (and sets `no_new_privs`) before reading a single packet.
   - It adds up bytes per connection (addresses, ports, protocol) and writes only those totals to `qnetd`, once per sample. `qnetd` itself never gets a packet socket.
   - Packets arrive in a memory-mapped ring (`TPACKET_V3`) that the kernel fills in blocks, so a busy link costs a few wakeups per second, not one per packet.
   - It runs only while the window is open, and exits when you hide the window.
   - The file is mode 0700, so only you can run it. File capabilities are removed whenever the file is modified.

   `install.sh` asks before running `sudo setcap cap_net_raw=ep ~/.local/bin/qnet-cap`. Without it, qnet falls back to (1) by itself and says so in the footer. File capabilities don't work on filesystems mounted `nosuid`; then qnet also falls back to (1).

   **What `sudo setcap cap_net_raw=ep ~/.local/bin/qnet-cap` does.** Linux splits root's powers into separate *capabilities*. `setcap` attaches exactly one of them to one file, stored in the file's extended attributes (`security.capability`):
   - `cap_net_raw` is the power to open raw/packet sockets, i.e. to see network packets (what `ping` and `tcpdump` use).
   - `=ep`: **e**ffective (active as soon as the program starts) and **p**ermitted (allowed to have it).
   - Only `qnet-cap` gets it, not `qnet` or `qnetd`. `sudo` is needed once, to change the file's attributes.

   What it doesn't do: the helper does **not** run as root. It still runs as you, with no other power: it can't read other files, change settings or signal other users' processes. And it holds even this one only until its packet socket is open (see above).

   The capability is stored on the file, so you set it once: it survives reboots and restarts. Changing or replacing the file removes it (the kernel clears it on any write), so nobody can swap in another program and keep the privilege. `install.sh` replaces `qnet-cap` only when its source changed, and then asks again. After a manual `make install`, if the footer says "TCP only", run the setcap line again.
   ```sh
   sudo setcap cap_net_raw=ep ~/.local/bin/qnet-cap   # enable all-traffic mode
   getcap ~/.local/bin/qnet-cap                       # check: prints "cap_net_raw=ep" when set
   sudo setcap -r ~/.local/bin/qnet-cap               # revert: back to TCP only
   ```
   Reverting needs nothing else: the next time the window opens, qnet uses TCP-only mode. `./install.sh --uninstall` removes the file, and the capability with it. (`getcap` is in `/usr/sbin`, which may not be on your PATH.)

Either way, processes of **other users** (root daemons, `systemd-resolved`) appear under the user's name, since qnet can't look into their fds without being root. "other traffic" is what no socket accounts for: the kernel's own traffic (WireGuard, NFS), forwarded traffic (VMs, containers) and connections that closed before qnet could look.

**Ending a process** sends `SIGTERM` (a polite quit) to the program: for a browser, its main process rather than each helper process. You can only end your own processes, and qnet asks first unless `confirm_kill = false`. Before it sends the signal, qnet checks again that the pid still belongs to that program.

## Why it's fast
- `qnetd` stays running in the background with the window hidden. Showing it is a single window-map call, with nothing to load. Hidden, it waits in `poll()` and uses no CPU at all; everything it opened for sampling is closed. It uses ~3 MB of its own memory (the rest is shared libraries).
- `qnet` (the hotkey command) is a 15 KB C program that only sends "toggle" over a unix socket. It starts `qnetd` if it isn't running.
- While open, qnet uses about 1% of one core (measured on a busy laptop, one sample per second):
  - Throughput is one read of `/proc/net/dev`.
  - Asking the kernel about every TCP socket walks its whole socket table, which takes a few milliseconds. So qnet does that every third sample (to find new connections); in between it asks only about the connections that moved data recently, one hash lookup each.
  - Finding which process owns a new connection means reading `/proc/<pid>/fd` links (tens of milliseconds over all processes). qnet looks at the processes already using the network first, stops as soon as it has found the owner, and scans everything only rarely.
  - With the capture helper, the socket table is read again only when a packet belongs to a connection qnet hasn't seen yet.
  - Round-trip times use the kernel's receive timestamps, so a busy moment in qnet never shows up as latency.
  - Text layouts are kept between frames. A new ping result doesn't redraw by itself; the next sample shows it.
- The first numbers appear half a second after the window opens; pings start in a quick burst so the health checks fill in within a second.

## Use
| Key | Action |
|---|---|
| Esc, small **×** in the tab at the top right | hide (sampling stops) |
| Up / Down, PgUp / PgDn, Home / End, click | select a process |
| Delete | end the selected process (asks: Enter or y ends it, Esc or n cancels) |
| Ctrl+C | copy the local IP address |
| Ctrl+6 | copy the IPv6 address |
| Ctrl+G | copy the gateway (router) address |
| Ctrl+Shift+C | copy a report of everything qnet shows (handy for a support chat or a bug report) |
| Ctrl+T, the Start / Stop button | start or stop the speed test. Reset (next to it after a test) clears the result |
| Ctrl+B | rates in bits/s (Mb/s, like ISP plans) or bytes/s (MB/s), until qnet restarts |
| Ctrl+Shift+R | reload the config |
| Ctrl+P, the pin left of the × | pin / unpin: pinned (the default) stays up when you click another window, only Esc or × hide it; unpinned hides as soon as it loses focus. The last state is remembered |
| Ctrl+Shift+0 | center the window again |
| Mouse wheel over the list | scroll it |
| Drag the background or the top-right tab | move the window anywhere |
| Right-click | menu: Close, Pinned, Center, Copy local IP / IPv6 address / gateway / report, End *process*…, Start/Stop speed test, Clear speed test, Rates in bits/s, Reload config, Quit qnet (Up/Down + Enter work too, Esc closes it). Right-clicking a process selects it first |

What the window shows, top to bottom:
- **↓ / ↑**: the default-route interface's throughput, and its graph over `history` samples (scaled to the peak shown on the right).
- **The link**, with a dot for the Wi-Fi signal: green from −74 dBm up, yellow −75 to −81, red −82 and below. "resent" is the share of sent Wi-Fi frames that needed a retry (interference or distance); above 25% it's flagged.
- **Router · Internet · DNS**: the last round trip, loss over the last 20 probes, and jitter (shown from 5 ms). The dots: router yellow above 30 ms average, 20 ms jitter or 10% loss; internet yellow above 150 ms, 40 ms jitter or 5% loss; red at 50% loss. DNS yellow above 300 ms or one failed lookup, red after two failures in a row.
- **The hint**, from the checks above in this order: no connection, the router doesn't answer, weak Wi-Fi signal, many Wi-Fi retries, slow link to the router, the internet doesn't answer or is slow (or "Link busy" if one program uses most of a busy link while latency is up), DNS fails or is slow, else "Looks healthy".
- **Speed test**: see [Speed test](#speed-test).
- **Processes**: smoothed rates, busiest first. Programs with several processes are one row (`×3`); the bar under a name is its share of the traffic. A program shows for a few seconds after it goes quiet.

## Speed test
Click **Start** (or press Ctrl+T). qnet downloads for 8 seconds, then uploads for 8 seconds, each over 4 parallel HTTPS transfers, and shows the speed live with a progress bar. **Stop** ends it early and keeps what was measured; **Again** runs it once more; **Reset** clears the result. The result stays until qnet quits, also while the window is hidden. Hiding the window stops a test that is running.

- **Speed**: what the interface carried, read from its byte counters like the rest of qnet. The first 1.5 s of each direction are left out, while TCP is still speeding up. Other traffic at the same time counts too, as with any speed test.
- **Latency under load**: during the test, the internet ping runs 4 times a second. The result shows the idle round trip and the median while the link was full, e.g. `ping 5 ms → 38 ms loaded`. That growth is *bufferbloat*: queues in the router or modem filling up, which makes calls and games lag whenever something downloads. It turns yellow from 60 ms added, red from 200 ms.
- **Servers**: click the server name in the box (`Speed test · Auto (nearest server) ▾`) to pick one. The choice is remembered. The list:
  - **Cloudflare**, the endpoints speed.cloudflare.com uses: a data center in most big cities, so usually the nearest. It rate-limits a connection that runs many tests (HTTP 429, for about an hour).
  - **Public LibreSpeed servers** in Europe and the US, run by hosting companies and universities for any client (librespeed.org).
  - **Your own** (`speed_test_down_url` / `speed_test_up_url` in the config), shown as "Custom".
- **Auto** (the default) first measures the TCP handshake to every server (about a second, "Finding the nearest server…") and tests against the nearest. If a server refuses or rate-limits, qnet moves on to the next nearest by itself; the copied report lists the servers it skipped and why. With a server picked by hand there's no fallback: its error is shown ("rate-limited (too many tests from this connection, try later)").
- Nothing is contacted until you start a test.
- **Data**: about the test length times your speed, in each direction (8 s at 100 Mb/s is ~100 MB down). Mind metered connections.
- **How**: the transfers run as `curl` processes (so qnet carries no TLS code of its own). They're the `curl ×4` row in the process list while the test runs, and they're killed when it ends. Each curl makes request after request over one connection, so a fast link isn't slowed by connection setup. Uploads are 4 MB requests (some servers refuse bigger ones) of zeros from a sparse in-memory file, which takes no memory. Needs `curl`, which is installed almost everywhere.
- After the test the health checks start over, so the probes sent while the link was full don't make it look slow.

`qnetd --speed-test` runs it without a window and prints the result after the report.

## Commands
`qnet [toggle|show|hide|quit|reload]`. `toggle` is the default: it shows the window, or hides it if it's already focused. `quit` stops the background process.

`qnetd --report [seconds]` prints a report without a window (see Troubleshooting); `qnetd --speed-test` adds a speed test to it.

## Config: `~/.config/qnet/config`
Every option is optional; leave out what you don't change. `#` starts a comment, either on its own line or after a value (`rows = 10  # note`).
```ini
# Look
font = Sans 10              # font name + size in points
width = 520                 # px at 96 dpi; all sizes scale with Xft.dpi
rows = 8                    # process rows in the list

# Sampling (only while the window is open)
interval = 1000             # ms between samples
history = 60                # samples in the graph
units = bytes               # bytes (MB/s) or bits (Mb/s)

# Health checks
ping_host = 1.1.1.1         # "internet" check: an IPv4 address that answers ping
dns_name = example.com      # name looked up for the DNS check
dns_server = auto           # auto = your system's resolver (systemd-resolved's upstream)

# Speed test (only when you start it)
speed_test = true           # show the speed test box
speed_test_seconds = 8      # per direction (3-60)
speed_test_streams = 4      # parallel transfers (1-16)
speed_test_server = auto     # or (part of) a server's name; picking one in qnet wins
speed_test_down_url =        # your own server ("Custom"): big download URL,
speed_test_up_url =          # POST upload URL,
speed_test_ping_url =        # and optionally a small URL for the nearness check

# Layout (px at 96 dpi)
radius = 0                  # box corner radius
window_radius = 0           # window corner radius, 0 = square (the notch uses 75% of it)
window_padding = 6          # window edge <-> boxes
row_gap = 6                 # between the boxes
box_padding_x = 12          # inside the boxes, left/right
box_padding_y = 9           # inside the boxes, top/bottom
border_width = 1            # box border (0 = none)
window_border = 1           # window border (0 = none)

# Colors (#rrggbb)
omarchy_theme = false       # true: use the current Omarchy theme's colors instead of the color_* lines below
color_bg = #1b1d23          # window background
color_field = #262931       # boxes
color_border = #3a3f4b      # borders, hover
color_border_focused = #4a5872  # window border while qnet has keyboard focus
color_text = #e8e8ea        # text
color_muted = #8b919c       # labels, quiet rows
color_accent = #6f9fd8      # process bars, pin button, menu check boxes
color_download = #6f9fd8    # download rate and graph
color_upload = #c58fd8      # upload rate and graph line
color_selection = #2f4f7f   # selected process
color_good = #7fc08a        # status dots
color_warn = #e0b45e
color_error = #e0707a

# Behavior
pinned = true               # first-run pin state (false = hide when another window gets focus)
close_button = true         # small x in a tab above the top-right corner
pin_button = true           # pin toggle next to it (both off = no tab)
context_menu = true         # right-click menu
confirm_kill = true         # ask before ending a process
```

### Omarchy theme colors
With `omarchy_theme = true`, qnet ignores the `color_*` lines and takes its colors from the current Omarchy theme (`~/.local/state/omarchy/current/theme/colors.toml`):

| qnet | Omarchy theme |
|---|---|
| window background | `background` |
| boxes | `lighter_background` |
| borders (window border when unfocused) | `muted` |
| window border when focused | `accent` |
| text | `foreground` |
| labels, quiet rows | `foreground` blended 40% into `background` |
| process bars, pin | `accent` |
| download | `blue` (or `accent`) |
| upload | `magenta` (or `color5`) |
| selected process | `selection` |
| status dots | `green`, `yellow`, `red` (or `color2`, `color3`, `color1`) |

If no Omarchy theme is found, the `color_*` lines are used. qnet watches the theme folder, so `omarchy theme set` (or picking a theme from the menu) recolors it right away; no hook needed.

### Shortcuts
Each action takes a comma-separated list of combos. Modifiers are `ctrl`, `shift`, `alt` and `super`. Keys use X11 key names: `a`–`z`, `0`–`9`, `Return`, `Escape`, `Delete`, `F1`–`F12`, `space` and so on. Setting an action replaces its defaults, and `none` (or nothing) disables it. Shortcuts are parsed once when the config loads, so they cost nothing per key press.
```ini
key_hide = Escape                    # cancels the "End process?" question first
key_copy_ip = ctrl+c
key_copy_ipv6 = ctrl+6
key_copy_gateway = ctrl+g
key_copy_report = ctrl+shift+c
key_end_process = Delete
key_units = ctrl+b
key_reload = ctrl+shift+r
key_center = ctrl+shift+0
key_pin = ctrl+p
key_speed_test = ctrl+t                # start / stop
key_speed_test_reset =               # unbound by default (the Reset button)
key_quit =                           # unbound by default (stops the daemon)
```
Shortcuts with Shift match the unshifted key too, so `ctrl+shift+0` works even though Shift+0 types `)`. To see typos in shortcut names, run `qnet quit; QNET_DEBUG=1 qnetd --show`.

### Applying changes
Press **Ctrl+Shift+R** in qnet, or run `qnet reload`. Everything applies right away, including the font, width, checks and sampling interval.

## Testing
`make sanitize` builds `build/san/qnetd`, `build/san/qnet` and `build/san/qnet-cap` with AddressSanitizer, UBSan and bounds-checked C++ containers. qnet was run that way, and under valgrind, through the window (menu, ending a process, copies, reload, repeated show/hide, the speed test: start, stop, again, reset, hiding mid-test), the headless report and speed test, and the capture helper. The helper was tested in a user and network namespace (`unshare -rn` with a veth pair), where it gets `cap_net_raw` without sudo. `lsan.supp` and `valgrind.supp` hold the only suppressions: memory that cairo's X backend and pango keep until exit, a fixed amount.
```sh
LSAN_OPTIONS=suppressions=$PWD/lsan.supp QNET_CAP=$PWD/build/san/qnet-cap build/san/qnetd --show
```

## Platforms
Debian/Ubuntu, Arch, Fedora; Linux 4.19 or newer. X11 window managers that follow the standard EWMH hints (XFCE, KDE, GNOME on X11, Cinnamon, MATE, i3, Openbox and others) all handle centering, always-on-top and skip-taskbar. On Wayland it runs through XWayland. Hyprland floats it by itself (the window has a fixed size); drop Hyprland's border around it as shown in [step 3](#3-bind-a-hotkey-to-localbinqnet). sway may need a float rule for the `QNet` window class. With a compositor running (always the case on Wayland), the area around the window outline is transparent; without one, the X Shape extension cuts it out. With focus-follows-mouse, the right-click menu keeps qnet focused even where it extends past the window.

The clipboard is served by the background process, so a copied address stays pasteable after the window hides (until `qnet quit`).

Build dependencies: X11, Xext, Xrandr, cairo, pango, fontconfig (dev packages). `install.sh` installs them if they're missing.
