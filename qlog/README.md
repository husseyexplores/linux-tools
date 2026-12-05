<div align="center">

# qlog

**The systemd journal, readable.**

Services, the kernel and desktop apps all log to the journal. qlog shows it live and in color,<br>and narrows it with one key: a unit, errors only, a boot, a time range, a search. It replaces `journalctl` and its flags.

<img src="assets/qlog.gif" alt="qlog: the journal following live in color, then errors only, a search for 'timed out' with matches highlighted, and only the matching lines">

<sub>Terminal app · Debian/Ubuntu, Arch, Fedora · any terminal</sub>

</div>

- **Live and colored:** errors red, warnings yellow, each program its own color, a marker at every reboot.
- **One key per filter:** `u` unit, `e` errors, `b` boot, `t` time range, `/` search, `f` only matches, `c` clear.
- **Fast on huge journals:** first screen in well under a tenth of a second on a 3.8 GB journal, a few MB of memory.
- **Freeze to read:** scrolling up stops the stream and counts what came in meanwhile; `G` follows again.

```sh
./install.sh            # builds + installs to ~/.local/bin/qlog
qlog                    # everything, newest at the bottom, following live
qlog nginx              # one unit (nginx.service); user units work too
qlog -p err -b          # errors from this boot
qlog -b -1 -S 22:00     # the previous boot, from 22:00 on
qlog -g timeout -n 50   # print the last 50 lines containing "timeout" and exit
```

## Screen
```
 qlog  boot 0  nginx.service  err+  /timeout                           ● LIVE
 Nov 26 09:14:02 nginx[812]: upstream timed out (110) while reading…
 ───────────────── boot 0 · 440fa952 · Nov 14 00:00 ─────────────────
 Nov 26 09:14:05 nginx[812]: …
 ● nginx.service  active (running) · since 2h 3min ago · pid 812 · mem 14M
 Nov 26 09:14:05  Jul 20 19:01 ━━━━━━━━━━━━━━━━━●━━ now        ? keys
```
- Top: the active filters and the live state. `● LIVE` follows new lines. `❚❚ FROZEN · 37 new` means you're reading and 37 lines came in since.
- Lines: errors red, critical ones inverted, warnings yellow, notices bold, debug dim. Each program gets its own color. A line marks each reboot.
- With a unit filter, a bar shows the unit's state, live from systemd.
- Bottom: where the selected line sits in the whole journal's time span.

## Keys
| Key | Action |
|-----|--------|
| `↑↓` `j k` `PgUp PgDn` `^u ^d` | move |
| `g` / `G` | oldest entry / newest entry, and follow live again |
| `Space` | freeze / resume the live view (moving up freezes too) |
| `u` / `U` | pick a unit (type to narrow, the selected line's unit comes first) / all units |
| `e` | errors only (err and worse) |
| `p` | cycle priority: notice+, warning+, err+, crit+, all |
| `b` / `B` | pick a boot / all boots |
| `t` | time range: `-1h`, `today`, `yesterday..today`, `10:00..11:30`, `2026-11-25 14:00` |
| `K` | kernel messages only |
| `/` `n` `N` | search (case-insensitive unless it has capitals), next match older / newer |
| `f` | show only lines matching the search |
| `c` | clear all filters |
| `Enter` | all fields of the entry (`y` there copies them all) |
| `y` | copy the line to the clipboard |
| `S` | open the unit in [qsvc](../qsvc/) to start, stop or restart it (only if qsvc is installed) |
| `w` | wrap long lines |
| `?` | all keys |

Changing a filter keeps you at the same moment in time, or at the live end if you were following.

## Command line
Same names as journalctl: `UNIT`, `--user` / `--system`, `-p/--priority`, `-b/--boot [N|ID]`, `-S/--since`, `-U/--until`, `-k/--kernel`, `-g/--grep`. `-n N` prints the last N lines like `journalctl -n N` and exits, so qlog also works in pipes.

## Permissions
qlog only reads. To see system services' logs you need to be in the `systemd-journal` (or `adm`) group:
```sh
sudo usermod -aG systemd-journal $USER   # then log out and back in
```
Without it, qlog shows your own logs (your user services, desktop apps) and a one-line hint at the top (`x` hides it). It never asks for a password and never runs as root by itself; `sudo qlog` works if you want it once.

## Hotkey
qlog is a terminal app. To pop it up like the other q-tools, bind a key that opens it in a terminal.

XFCE:
```sh
xfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Super><Alt>l' -n -t string -s 'x-terminal-emulator -e qlog'
```

Omarchy / Hyprland: add the binding to `~/.config/hypr/bindings.lua` and the floating rule to `~/.config/hypr/hyprland.lua`, then check with `hyprctl reload && hyprctl configerrors`. qlog uses the terminal's colors, so it follows the Omarchy theme.
```lua
-- bindings.lua
o.bind("SUPER + ALT + L", "Logs", "alacritty --class qlog -e " .. os.getenv("HOME") .. "/.local/bin/qlog")

-- hyprland.lua: a centered floating window
o.window("qlog", { float = true, size = "80% 80%", center = true })
```
With a classic `hyprland.conf` instead: `windowrule = float, size 80% 80%, center, class:^(qlog)$`.

## Why it's fast
- It reads the journal files directly with libsystemd's sd-journal, the same library journalctl uses, and never runs `journalctl`. The first screen is up in well under a tenth of a second on a 3.8 GB journal.
- Nothing is loaded in full. qlog holds a window of at most 5,000 entries around what you're looking at, and loads more by cursor as you scroll. Its own memory stays around 2–6 MB whatever the journal's size. (`ps` shows more: the journal files are memory-mapped, and those pages are the kernel's shared, reclaimable file cache.)
- Unit, priority, boot, kernel and time filters use the journal's own indexes, so they're instant even over millions of entries.
- Text search (`/`, `f`, `-g`) has no index to use, so it reads each entry's message. It runs in small slices with progress in the header and `Esc` stops it. It's about as fast as `journalctl -g` (about 1 minute for 7 million entries here). Filter by unit, boot or time first and it only reads those.
- No polling while idle: new entries come from the journal's change notifications, checked every 100 ms.
- Written in Rust with `#![forbid(unsafe_code)]`. The C library is reached through the `systemd` crate's safe wrapper.

## Notes
- Times shown are when the program logged the line, like journalctl's default output. Order and time filters use journald's own receive time.
- Colors are the terminal's 16 ANSI colors. `NO_COLOR` / `--no-color` for monochrome.
- Mouse capture is off, so terminal text selection works for copying.
- Building needs no `libsystemd-dev`: `install.sh` links against the system's `libsystemd.so.0` through a symlink in `target/syslib`.
