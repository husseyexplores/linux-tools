<div align="center">

# qshare

**Samba file sharing, without hand-editing smb.conf.**

Share folders, manage Samba users, see who's connected, and let a doctor say in plain words what's broken, with a one-key fix.<br>Find other machines' shares and mount them now or at boot. In the terminal, in a window, or from scripts.

<img src="assets/qshare.gif" alt="qshare in the terminal: the shares with folder state and who can open them, toggling guests on a share shows the exact smb.conf diff and commands first, then the doctor and the network mounts">

<sub>Terminal: <code>qshare</code></sub>

<img src="assets/qshare-gtk.gif" alt="qshare-gtk window: the Shares tab with share details, then the Doctor tab explaining why guests can't write to a folder">

<sub>Window: <code>qshare-gtk</code> (GTK 4, takes your desktop's theme)</sub>

<sub>Debian/Ubuntu, Arch/Omarchy, Fedora · X11 and Wayland</sub>

</div>

- **Shares:** every share in `smb.conf`, whether its folder is there and reachable, who can open it, and how to reach it (`\\host\share`, `smb://host/share`).
- **Doctor:** walks the whole chain (installed, config, service, firewall, folder permissions, SELinux, passwords) and explains what's wrong.
- **Safe edits:** `smb.conf` and `fstab` change line by line, with a diff and the exact commands shown first, checked by `testparm`, backed up.
- **Network and mounts:** finds SMB servers (Windows, macOS, NAS), lists their shares, mounts them now or at boot.
- **Scriptable:** `qshare --add ~/Videos --guest`, `--list`, `--doctor`, `--scan`, `--mounts`.

It replaces hand-editing `smb.conf` and `fstab`, and `smbpasswd`, `pdbedit`, `smbstatus`, `smbclient -L` and `mount.cifs`.

```sh
./install.sh                       # asks: terminal app, window, or both; installs to ~/.local/bin (window's helper: sudo, once)
./install.sh --tui                 # or --gui / --both / -y: no questions (QSHARE_INSTALL=tui|gui|both for pipelines)
qshare                             # the terminal app: shares view
qshare-gtk                         # the window (menu: File Sharing)
qshare doctor                      # start in a view: shares users status doctor network mounts
qshare --doctor                    # print what the doctor finds
qshare --list                      # print the shares: name, folder, rw/ro, who, folder state
qshare --add ~/Videos --guest      # share a folder (also --name, --writable, --users a,b, --comment, --hidden)
qshare --set Videos --read-only    # change a share (same options; --name renames, --path moves it)
qshare --remove Videos             # stop sharing (the folder stays)
qshare --scan                      # find SMB servers on the network
qshare --mounts                    # SMB mounts and fstab entries, and whether they answer
qshare --conf ./smb.conf           # work on a copy instead of /etc/samba/smb.conf (also --fstab)
```

## Views
| View | What |
|------|------|
| 1 Shares | Every share in `smb.conf`, hand-written ones included: folder, read-only or writable, guests or which users, and whether the folder is there and reachable (`✓`, `✗` missing or on a drive that isn't mounted, `!` someone can't get in). The side panel shows all its options from the file; the ones qshare doesn't edit are kept as they are (blue), and how to reach it (`\\host\share`, `smb://host/share`). |
| 2 Users | Samba's users (`pdbedit`), enabled, disabled or without a Unix account, and which shares each can open. `⏎` ticks shares on and off for a user (it edits `valid users`). |
| 3 Status | The services (`smbd`/`nmbd` on Debian and Ubuntu, `smb`/`nmb` on Fedora and Arch, `wsdd`/`wsdd2`/`wsdd-server`), the connected clients with IP, user, shares and protocol, and the open files with their locks (`smbstatus`). Refreshes every 3 s. |
| 4 Doctor | What's broken, worst first, why, and the fix (below). |
| 5 Network | SMB servers on the network, found with WS-Discovery (Windows 10/11, wsdd), NetBIOS (`nmblookup`) and mDNS (`avahi-browse`, macOS and NAS boxes), plus the ones you already mount and any you add by name or IP. `⏎` lists a server's shares (as guest, or `c` log in), `⏎` on a share mounts it. |
| 6 Mounts | SMB mounts and `fstab` entries: mounted, waiting for first use (automount) or not, and whether they answer. Unmount, lazy or forced unmount for a server that's gone, save one for boot, edit or remove an entry. |

## Keys
| Key | Action |
|-----|--------|
| `Tab` `1`–`6` | views |
| `↑↓` `j k` `PgUp PgDn` `g G` | move |
| `a` `⏎`/`e` `x` | shares: add / edit / remove · users: add / shares / remove |
| `w` `p` `h` | shares: toggle writable / guests / hidden |
| `E` `t` | edit `smb.conf` in `$EDITOR` (`sudo -e`) / testparm's reading of it |
| `p` `e` `d` | users: set password / enable / disable |
| `s` `S` `R` `e` `d` | status: start / stop / restart / enable / disable the selected service |
| `k` | status: disconnect the selected client |
| `⏎` | doctor: fix |
| `c` `a` `m` `s` | network: log in / add a server / mount a share by name / scan again |
| `m` `u` `l` `f` | mounts: mount / unmount / lazy unmount / force unmount |
| `b` `x` | mounts: mount at boot or edit the entry / remove it from fstab |
| `r` | reload from disk / check again |
| `?` `q` | all keys / quit |

In forms: `↑↓` moves between fields, `Space` toggles, `Tab` completes a folder, `⏎` saves, `Esc` cancels.

## Doctor
| Finding | Fix |
|---------|-----|
| Samba isn't installed (says what to install on this distro; Network and Mounts keep working without it) | install it |
| No `smb.conf` (Arch and Omarchy ship none, so `smbd` won't start) | write a small, safe default |
| `testparm` errors (unknown options are usually typos) and warnings | open it in your editor |
| The Samba service isn't running, or won't start at boot | `systemctl enable --now` |
| `wsdd` missing or stopped: Windows 10/11 won't list this machine under Network | install / start it |
| No polkit agent running (bare Hyprland): says how to start one | — |
| ufw, firewalld, nftables or iptables block 445/139 (and wsdd's 3702/5357). ufw and raw rules need root to read: qshare asks first | ufw / firewalld: open the ports. Hand-written nftables/iptables rules: shows the rule to add |
| A share folder is missing, is on a drive that isn't mounted, or a user (or the guest account) lacks `x` on a parent folder, or `r`/`w` on the folder itself (home folders are often 700). It walks every parent | create it / `chmod o+x` or `setfacl -m u:NAME:x` on the folder that blocks |
| SELinux (Fedora): the folder isn't labeled `samba_share_t`, or `samba_enable_home_dirs` is off for `[homes]` | `semanage fcontext` + `restorecon` / `setsebool -P` |
| AppArmor confines `smbd` (Ubuntu, openSUSE) | — (where to look) |
| A user in `valid users` has no Unix account, no Samba password, or is disabled | add them / set the password / enable |
| SMB1 allowed (`server min protocol = NT1`) or modern protocols shut out | remove the line |
| `hosts allow` shuts out your own network | add it |
| Guest shares without `map to guest = bad user` (Windows and macOS clients get refused) | set it |
| `cifs-utils` or `smbclient` missing | install it |
| A mount that doesn't answer (stuck, or its server is gone) | lazy unmount |

## Safety
- `smb.conf` is edited line by line: comments, blank lines, order, spelling (`writeable`, `Guest OK`), indentation, `\` continuations and every option qshare doesn't know stay exactly as written. Only the lines of the options you changed are touched; new options go after the share's last option. Removing a share removes its own lines, and comments right above it that name it.
- Before anything is written, the new file goes through `testparm`; if it brings a new error, nothing is written. If the file changed on disk since qshare read it, qshare reloads it and asks you to try again.
- Every change shows a diff of the file and the exact commands before it runs.
- The old file is kept next to it as `smb.conf.qshare-<date>-<time>` (same for `fstab`).
- Removing a share never touches its folder. Removing a Samba user keeps their Unix account and files.

## Permissions
qshare runs as you. Only the steps that need root get it, each in the way that fits:
- **Services** (start, stop, restart, enable, disable) go to systemd over D-Bus, through polkit, the way `systemctl` works without sudo. In a desktop session the desktop's polkit agent asks for your password; over SSH or on a plain console qshare steps aside and `pkttyagent` asks in the terminal. If polkit refuses, qshare offers to run the same `systemctl` command with sudo.
- **Files** (`/etc/samba/smb.conf`, `/etc/fstab`): the new file is prepared in your private runtime folder, you see the diff, and on `y` one `sudo sh -c` does everything: backs up the old file, installs the new one (mode 644, owned by root), checks it (`testparm` / `findmnt --verify`), puts the backup back if the check finds new errors, then reloads Samba or systemd. qshare first tries `sudo -n`: while sudo remembers you, nothing is asked; otherwise the screen switches to the terminal for sudo's own password prompt, and back.
- **Samba passwords**: `smbpasswd` asks for them itself, in the terminal. qshare never reads, pipes or stores them.
- **Mounting**: the password for a share goes into a credentials file of yours (`~/.config/qshare/credentials/<host>-<user>`, mode 600, folder 700), written only when you confirm; leave it empty and `mount` asks in the terminal instead. Only `mount`/`umount` and the `fstab` write need root.
- **Reading** Samba's users and the connections needs root (`pdbedit`, `smbstatus`): read right away while sudo remembers you, else on `⏎`.
- Without sudo, `pkexec` takes its place. Running `sudo qshare` works but is a last resort (offered when polkit refuses): mounts then belong to root and `~` means `/root`, so the header warns.

## The window (qshare-gtk)
The same six views in a plain GTK 4 window: Shares, Users, Status, Doctor, Network, Mounts. No libadwaita, so it takes your desktop's own theme (XFCE, Hyprland/Omarchy, GNOME, KDE), light or dark, on Wayland and X11.
- **Shares**: Add… / Edit… with the desktop's folder chooser, Remove…, and Edit smb.conf… (the whole file, checked with testparm before it's saved). Double-click a share to edit it.
- **Users**: Load users, Add… (creates a Unix user that can't log in, if needed), Password…, Enable, Disable, Remove…, Shares… (tick which shares a user can open).
- **Status**: start, stop, restart, enable or disable `smbd`/`nmbd`/`wsdd`, Load connections, Disconnect….
- **Doctor**: the same checks as the terminal, plus: the root helper is missing, or no polkit agent is running (bare Hyprland), with how to start one. Fix… shows what it will do.
- **Network**: servers found by WS-Discovery, NetBIOS and mDNS; List shares, Log in…, Mount… (double-click a share).
- **Mounts**: Mount, Unmount…, Lazy and Force unmount…, At boot / Edit…, Remove from fstab….

Every change opens a window with the diff of the file and every step, before anything runs.

How the window gets root:
- **Services** go through polkit, like the terminal: your desktop's polkit agent asks for the password. Without an agent (possible on bare Hyprland) the doctor says how to start one (`hyprpolkitagent`), and the terminal app keeps working.
- **Everything else** goes to `qshare-helper` through `pkexec`, one request per change, so one password (polkit remembers it for a few minutes). The helper is the only part that runs as root. It accepts only a fixed list of operations (core's `plan::Op`) and checks every value first: it installs only `/etc/samba/smb.conf` and `/etc/fstab` (backed up, validated with testparm / `findmnt --verify`, put back on new errors, then reloaded), mounts only `//host/share` with known options, your own uid/gid and a mode-600 credentials file of yours, touches only Samba's and automount units, installs only Samba's packages, and never runs a shell. Anything else is refused before any change. `qshare-helper --check < request.json` shows what it would accept.
- **Samba passwords** are typed in the window and handed to `smbpasswd -s` on stdin by the helper; never logged or stored.
- `install.sh` (with the window chosen) installs the helper to `/usr/local/libexec/qshare/` and its polkit rule `org.qshare.helper` to `/usr/share/polkit-1/actions/`, with sudo, only when they're missing or changed (`QSHARE_NO_HELPER=1` skips that step). Running it again is safe: it installs what's missing, updates what changed, says "Up to date" for the rest, and keeps a part you didn't pick this time (and says how to remove it). Without GTK 4.10+ development files it says what to install; asked interactively, it offers the terminal app alone. The window warns when the helper is missing. Run qshare-gtk as yourself, not with sudo.

Uninstall:
```sh
rm ~/.local/bin/qshare ~/.local/bin/qshare-gtk ~/.local/share/applications/org.qshare.Qshare.desktop
sudo rm -r /usr/local/libexec/qshare /usr/share/polkit-1/actions/org.qshare.helper.policy
```

## Mounting other machines' shares
- **Mount now**: `sudo mount -t cifs //host/share ~/mnt/host/share -o credentials=…,uid=…,gid=…,vers=…` (or `username=…`, and mount asks for the password). The files belong to you. The SMB version comes from asking the server which dialects it speaks.
- **At boot** writes one `fstab` line and shows it first:
  ```
  //nas/Media  /home/you/mnt/nas/Media  cifs  credentials=/home/you/.config/qshare/credentials/nas-you,uid=1000,gid=1000,vers=3.1.1,nofail,_netdev,x-systemd.automount  0  0
  ```
  The password goes to `~/.config/qshare/credentials/<host>-<user>` (mode 600). `x-systemd.automount` mounts it on first use and `nofail` keeps a missing server from stalling the boot. The new `fstab` is checked with `findmnt --verify` before and after it's installed (rolled back on new errors), then `systemctl daemon-reload` and the automount unit is started. Editing an entry keeps its other options; removing it deletes its saved password too.
- If your home folder is encrypted and only unlocked at login, mounts at boot can't read a password stored in it: edit the entry's `credentials=` to a file under `/etc/samba/credentials/` (root, mode 600).
- `l` (lazy) detaches a stuck mount now and finishes when nothing uses it; `f` (force) is for a server that's gone for good.

## Dependencies
Samba is only needed for sharing; cifs-utils only for mounting. Missing pieces are named in the app with this distro's install command, and the rest keeps working.

| | Debian / Ubuntu | Arch / Omarchy | Fedora |
|---|---|---|---|
| Sharing | `samba` | `samba` | `samba` |
| Windows sees this machine | `wsdd` | `wsdd` | `wsdd` |
| Listing other machines' shares | `smbclient` | `samba` | `samba-client` |
| Mounting | `cifs-utils` | `cifs-utils` | `cifs-utils` |
| Finding macOS / NAS servers (optional) | `avahi-utils` | `avahi` | `avahi-tools` |
| Service actions without a desktop agent | `polkitd` (`pkttyagent`) | `polkit` | `polkit` |
| Building the window (GTK 4.10 or newer) | `libgtk-4-dev` | `gtk4` | `gtk4-devel` |

## Hotkey
qshare is a terminal app. To pop it up like the other q-tools, bind a key that opens it in a terminal.

XFCE:
```sh
xfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Super><Alt>f' -n -t string -s 'x-terminal-emulator -e qshare'
```

Omarchy / Hyprland: add to `~/.config/hypr/bindings.lua`, then check with `hyprctl reload && hyprctl configerrors`. qshare takes the terminal's colors, so it follows the Omarchy theme.
```lua
o.bind("SUPER + ALT + F", "File sharing", "alacritty --class qshare -e " .. os.getenv("HOME") .. "/.local/bin/qshare")
```
To float it, add a window rule for the `qshare` class in `~/.config/hypr/hyprland.lua`.

## Why it's fast
- It reads `smb.conf`, `fstab`, `/proc/self/mountinfo`, `/etc/passwd` and `/etc/group` itself: no `testparm` or `smbclient` per share. The shares view is on screen in about 25 ms.
- Service states come from one `systemctl show` for all units. The doctor's slower checks (testparm, firewall) run only when you open it.
- Discovery runs in the background: WS-Discovery is spoken directly (a multicast probe, then one HTTP request per machine for its name), NetBIOS and mDNS in parallel. Servers appear as they answer, within about 3 s.
- A mount that hangs is checked on a separate thread with a timeout, so a dead server can't freeze qshare.
- Written in Rust with `#![forbid(unsafe_code)]`. One small binary that needs only libc.

## Layout
- `core/` (`qshare-core`): all the logic, no UI: the `smb.conf` and `fstab` editors, shares and users, the doctor and its fixes, discovery and share listing, mounts, distro detection. Root steps are described as data (`plan::Op`: install a file, set a Samba password, mount, …) with the diff to show; each frontend carries them out its own way.
- `tui/` (`qshare`): the terminal app. Root steps run as one `sudo sh -c` in the real terminal.
- `gtk/` (`qshare-gtk`): the window. Root steps go to the helper through pkexec.
- `helper/` (`qshare-helper`): the window's root helper, and its polkit rule.

## Notes
- Colors are the terminal's 16 ANSI colors, so the terminal theme applies. `NO_COLOR` / `--no-color` for monochrome.
- Folder permissions are checked from the permission bits; an ACL may allow more than they show (the doctor says so).
- Reading Samba's users and the connections needs root (`pdbedit`, `smbstatus`). When sudo can run without a password (it remembers you for a few minutes), qshare reads them right away; otherwise `⏎` loads them.
- `--conf` and `--fstab` point qshare at copies: handy to try things. Changes to a file you own are written directly, with the same backup and `testparm` check.
