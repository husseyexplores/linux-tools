<div align="center">

# qsvc

**systemd services, without the typing.**

Every system and user unit with its state, a live journal one Enter away,<br>and start / stop / restart / enable / disable on one key. It replaces `systemctl` + `journalctl -u`.

<img src="assets/qsvc.gif" alt="qsvc: the unit list, a search for 'web', the live journal of webapp.service, then r restarts it and the journal shows it stop and start again">

<sub>Terminal app · Debian/Ubuntu, Arch, Fedora · any terminal</sub>

</div>

- **All units in one list,** system and user, failed ones first in red, with memory, CPU, tasks and restarts of the selected one.
- **Act and watch:** restart a service from its journal and see it come back up.
- **No polling:** systemd's own change signals drive the list; idle, qsvc uses no CPU.
- **Polkit like `systemctl`:** your desktop asks for the password when a system unit needs it.

```sh
./install.sh            # builds + installs to ~/.local/bin/qsvc
qsvc                    # all units, system and user
qsvc nginx              # open nginx.service's live journal right away
qsvc --user             # only user units   (--system: only system units)
```

## Views
| View | What |
|------|------|
| Units | System and user units in one list (`Tab` or `1` `2` `3`: all / system / user). Shows state, unit file state (enabled, static, masked…) and description; failed units sort first, in red. Units that aren't loaded but have a unit file are listed too. The bottom panel shows the selected unit's PID, memory, CPU, tasks, restarts, how long it's been in its state, its unit file, and timer next/last runs. |
| Journal | `Enter` on a unit. It follows new lines live; scrolling up pauses (the header counts new lines), and `G` follows again. `/` filters messages, `p` sets the minimum priority, `b` limits to this boot, `w` toggles wrapping. Errors are red, warnings yellow. |

## Keys
| Key | Action |
|-----|--------|
| `s` `S` | start / stop |
| `r` `l` | restart / reload |
| `e` `d` | enable / disable |
| `m` `u` | mask / unmask (mask stops the unit from ever starting, even as a dependency) |
| `E` | edit: `systemctl edit`, a drop-in override in `$EDITOR` |
| `L` | open the unit in [qlog](../qlog/): its full history, boots, time ranges, search (only if qlog is installed) |
| `D` | daemon-reload |
| `t` `T` | unit type: service, timer, socket, target, path, mount, all |
| `f` `a` | failed only / active only |
| `/` | search names and descriptions (in the journal: filter messages) |
| `?` | all keys |

Actions work in both views. In the journal view they apply to the open unit, so you can restart a service and watch it come up. Stop, disable and mask ask first. The result shows in the bottom line once systemd finishes the job ("restart done", or "restart failed, see the journal").

## Permissions
System units go through polkit, the same way `systemctl` works without sudo:
- In a desktop session, the desktop's polkit agent asks for your password.
- Over SSH or on a plain console, qsvc steps aside and `pkttyagent` asks in the terminal.
- If polkit refuses, qsvc offers to re-run itself with `sudo`. As root, only system units are shown.

`E` runs `sudo systemctl edit` for system units. User units never need a password.

To read system services' logs without root, be in the `systemd-journal` (or `adm`) group: `sudo usermod -aG systemd-journal $USER`, then log in again. Otherwise the journal view shows journalctl's hint and only your own entries.

## Hotkey
qsvc is a terminal app. To pop it up like the other q-tools, bind a key that opens it in a terminal.

XFCE:
```sh
xfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Super><Alt>s' -n -t string -s 'x-terminal-emulator -e qsvc'
```

Omarchy / Hyprland: add to `~/.config/hypr/bindings.lua`, then check with `hyprctl reload && hyprctl configerrors`. qsvc takes the terminal's colors, so it follows the Omarchy theme.
```lua
o.bind("SUPER + ALT + S", "Services", "alacritty --class qsvc -e " .. os.getenv("HOME") .. "/.local/bin/qsvc")
```
To float it, add a window rule for the `qsvc` class in `~/.config/hypr/hyprland.lua`.

## Why it's fast
- It talks to systemd directly over D-Bus (zbus), never through `systemctl`. The units are on screen a few ms after start. Unit file states (enabled/disabled) come in a moment later, because systemd takes up to a second to scan its unit directories.
- No polling: systemd signals every change, and a burst (a restart emits dozens) becomes one list refresh. While nothing changes, qsvc uses no CPU. Only the details of the selected running unit refresh, every 2 s.
- The journal streams from one `journalctl --follow --output=json` process, parsed on a background thread. Only the visible lines are drawn, and each open journal keeps at most 50,000 lines in memory.
- Written in Rust with `#![forbid(unsafe_code)]`. About 8 MB resident.

## Notes
- Colors are the terminal's 16 ANSI colors, so the terminal theme applies. `NO_COLOR` / `--no-color` for monochrome.
- Mouse capture is off, so terminal text selection works for copying log lines. In most terminals the wheel still scrolls (it sends arrow keys).
- Template units (`foo@.service`) are listed through their instances (`foo@bar.service`).
