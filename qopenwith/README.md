<div align="center">

# qopenwith

**Which app opens this file, and why?**

The default app for every file type and link (PDF, images, video, `https://`, `mailto:`), every app that could open it,<br>and the exact file and line that decided it. Change it with one key, or for a whole category.

<img src="assets/qopenwith.gif" alt="qopenwith: searching .mkv, picking VLC and making it the default for all 27 video types, the video category now all VLC, then the doctor">

<sub>Terminal app · Debian/Ubuntu, Arch, Fedora · any terminal · XFCE, GNOME, KDE, Hyprland/Omarchy</sub>

</div>

- **Why, not just what:** each default shows the `mimeapps.list` line that set it, and what was skipped and why.
- **One key to change it,** or `a` for a whole category (VLC for all video). Every change is backed up; `u` undoes.
- **A doctor** for when "Open with" misbehaves: defaults pointing at apps that are gone, apps whose program is missing, XFCE disagreeing with your browser default. With the fix.
- It replaces hand-editing `mimeapps.list` and `xdg-mime default`.

```sh
./install.sh                  # builds + installs to ~/.local/bin/qopenwith
qopenwith                     # every type, grouped: documents, images, video, audio, archives, web, text, folders
qopenwith report.pdf          # jump to that file's type (also: .mkv, image/png, https://x.org, mailto:)
qopenwith -q .md              # print the default, why, and the other apps, then exit
qopenwith video/mp4 --set mpv # make mpv the default for MP4 (app by desktop ID or name)
qopenwith --doctor            # print what's broken
qopenwith --undo              # put back the previous ~/.config/mimeapps.list
```

## Screen
```
 qopenwith   all  documents  images  video  audio  archives  web  text  folders  other     444 types · XFCE
╭ file types ───────────────────────────────────────╮╭ application/pdf · PDF document ────────────────────╮
│  type                 files   opens with          ││documents  .pdf                                     │
│◆ application/pdf      .pdf    Document Viewer     ││opens with Document Viewer  org.gnome.Evince.desktop│
│◇ image/png            .png    Image Viewer        ││✓ ~/.config/mimeapps.list:34  [Default Applications]│
│· video/x-matroska     .mkv    mpv                 ││✗ ~/.config/mimeapps.list:34  okular.desktop isn't  │
│· text/x-python        .py     Text Editor ↑       ││  installed, skipped                                │
│                                                   ││apps (3)   ⏎ make default  a all of this category   │
│                                                   ││● Document Viewer  org.gnome.Evince.desktop         │
│                                                   ││  LibreOffice Draw libreoffice-draw.desktop         │
╰───────────────────────────────────────────────────╯╰────────────────────────────────────────────────────╯
```
- Left: the types. `◆` you chose it (your `mimeapps.list`), `◇` the distro or admin chose it, `·` nobody did and the first matching app wins (this one can change when you install something). `↑`: it comes from a parent type, like `text/plain` for Python scripts.
- Right: the selected type's extensions, its default and the lines that decided it, what was skipped and why, and every app that opens it. Apps marked `via text/plain` handle the parent type. Broken apps and Flatpak/Snap apps are tagged.
- Yellow `!` lines say when programs disagree: XFCE sending links to another browser, or `xdg-open` (without a desktop) picking another app than your file manager.

## Keys
| Key | Action |
|-----|--------|
| `↑↓` `j k` `PgUp PgDn` `g G` | move |
| `⏎` `→` `Space` | go to the apps for this type; on an app: make it the default |
| `a` | make the selected app the default for every type of this category it opens (mpv for all video) |
| `o` | open this type with any installed app, even one that doesn't list it |
| `x` | drop your own default for this type: the system's choice applies again |
| `Tab` `0`–`9` | category: all, documents, images, video, audio, archives, web, text, folders, other |
| `/` | search: a type (`pdf`), an extension (`.mkv`), an app name (`mpv`) or a description (`spreadsheet`) |
| `u` | undo the last change |
| `D` | doctor (below) |
| `X` | XFCE only: XFCE's Default Applications (its browser and mail settings, see below) |
| `r` | reload from disk |
| `Esc` `←` | back / clear the search |
| `?` | all keys |

A search for `.py` also finds types that no app lists yet, so you can give them one with `o`.

## Why it's the default
qopenwith follows the [XDG MIME Applications spec](https://specifications.freedesktop.org/mime-apps-spec/latest/) the way GLib does it (Thunar, Nautilus, `gio`, `exo-open`, most GTK and Qt apps). For each type, then each parent type:
1. `[Default Applications]` in every `mimeapps.list`, in this order: `~/.config/<desktop>-mimeapps.list`, `~/.config/mimeapps.list`, the same two in `/etc/xdg` (`XDG_CONFIG_DIRS`), then `applications/` in `~/.local/share` and each `XDG_DATA_DIRS` entry (`/usr/share/applications/mimeapps.list`, where distros like Omarchy, Ubuntu and Fedora ship theirs). `<desktop>` comes from `XDG_CURRENT_DESKTOP` (`xfce`, `gnome`, `kde`, `hyprland`, `ubuntu`…). The first entry whose app is installed and can start wins.
2. Otherwise the first association: `[Added Associations]`, then the `mimeinfo.cache` of each applications folder (built from the apps' `MimeType=`), minus apps that a higher-precedence file lists in `[Removed Associations]`.

The details panel shows each step that mattered, with file and line. `xdg-mime query default` (what `xdg-open` runs when there's no desktop environment) works differently: it reads only exact `[Default Applications]` lines, then `mimeinfo.cache`, and skips parent types. When its answer differs, qopenwith says so. Setting a default with qopenwith writes an explicit entry, which both read the same way.

## Changing defaults
- qopenwith writes only to `~/.config/mimeapps.list` (`$XDG_CONFIG_HOME`). It never needs root.
- It changes only the lines for the type you changed: comments, order, blank lines and other sections stay as you wrote them. Like GLib it also lists the app first in `[Added Associations]` and takes it out of `[Removed Associations]`. A symlinked `mimeapps.list` (dotfiles) is written through the link.
- If `~/.config/<desktop>-mimeapps.list` (say `hyprland-mimeapps.list`) sets that type too, it would still win; qopenwith asks whether to change it there as well.
- Every change is backed up first to `~/.local/state/qopenwith/backups/` (the last 30 per file). `u` undoes changes of this session step by step; `qopenwith --undo` restores the previous backup, and again for the one before.
- After a change it checks what now wins, and says so if something else still does.
- On KDE it rebuilds the service cache (`kbuildsycoca6`), so Plasma sees the change right away.

## Doctor
`D` lists what makes "Open with" misbehave, worst first. `⏎` applies the fix (asks first; `u` undoes it).
| Finding | Fix |
|---------|-----|
| Your `mimeapps.list` names an app that's gone (uninstalled, renamed, or its program is missing): those types silently fall through to something else | remove that app from your file |
| An app entry whose program is gone (`Exec` points nowhere) | yours: move it to the backup folder; the system's: shows which package owns it (`dpkg -S` / `pacman -Qo` / `rpm -qf`) |
| A type set twice in one file: `xdg-mime` reads the first line, GLib the last | keep the last |
| Your default is also in your `[Removed Associations]`, so menus hide it | clean it up |
| `~/.local/share/applications/mimeinfo.cache` missing or out of date: GTK programs only learn about your own `.desktop` files from it | rebuild it |
| Flatpak or Snap apps installed, but their folder isn't in `XDG_DATA_DIRS` (until you log in again) | — |
| XFCE: its preferred Web Browser / Mail Reader differs from your `https` / `mailto` default | open XFCE's Default Applications |
| Notes: system files naming removed apps (harmless), the same app installed twice, your `.desktop` copies overriding system ones, `<desktop>-mimeapps.list` overrides, the deprecated `~/.local/share/applications/mimeapps.list` | — |

## Desktops
- **XFCE**: `xdg-open` runs `exo-open`, which follows `mimeapps.list` for files and folders, but sends `http(s)://` links to the Web Browser and `mailto:` to the Mail Reader set in XFCE's Default Applications (`~/.config/xfce4/helpers.rc`). qopenwith shows when those differ, and `X` opens that dialog (`xfce4-mime-settings`). Its list of file types writes the same `mimeapps.list` qopenwith edits.
- **GNOME** (and Cinnamon, MATE, Budgie): GLib reads exactly what qopenwith shows, including `gnome-mimeapps.list`. Settings → Default Apps writes the same file.
- **KDE Plasma**: reads `kde-mimeapps.list` and `mimeapps.list`; qopenwith rebuilds Plasma's cache after a change.
- **Hyprland, sway, i3, Omarchy** (no desktop environment): `xdg-open` uses `xdg-mime`, so its answer is the one to watch; the "xdg-open here" note shows when it differs. Omarchy is detected; its defaults are ordinary `mimeapps.list` entries and show with the file and line that set them.
- **Flatpak and Snap**: apps from `/var/lib/flatpak/exports/share/applications`, `~/.local/share/flatpak/exports/share/applications` and `/var/lib/snapd/desktop/applications` are listed and tagged, even when the session hasn't picked them up yet.

## Hotkey
qopenwith is a terminal app. To pop it up like the other q-tools, bind a key that opens it in a terminal.

XFCE:
```sh
xfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Super><Alt>o' -n -t string -s 'x-terminal-emulator -e qopenwith'
```

Omarchy / Hyprland: add to `~/.config/hypr/bindings.lua`, then check with `hyprctl reload && hyprctl configerrors`. qopenwith takes the terminal's colors, so it follows the Omarchy theme.
```lua
o.bind("SUPER + ALT + O", "Default apps", "alacritty --class qopenwith -e " .. os.getenv("HOME") .. "/.local/bin/qopenwith")
```
To float it, add a window rule for the `qopenwith` class in `~/.config/hypr/hyprland.lua`.

## Why it's fast
- It reads the files itself: every `.desktop` entry, every `mimeapps.list`, the `mimeinfo.cache` files and the shared-mime-info database (`globs2`, `aliases`, `subclasses`). No `xdg-mime` or `gio` per entry. A system with 450 types and 120 apps is on screen in under 0.1 s.
- The only program it may run is `xdg-mime query filetype` (or `file`), once, for a file whose name doesn't tell its type.
- Written in Rust with `#![forbid(unsafe_code)]`. One 2 MB binary that needs only libc.

## Notes
- Needs shared-mime-info (`/usr/share/mime`), which every desktop install has.
- Colors are the terminal's 16 ANSI colors, so the terminal theme applies. `NO_COLOR` / `--no-color` for monochrome.
- Checked against `gio mime` and `xdg-mime query default` for every type, on XFCE and on test setups for GNOME (`ubuntu:GNOME`) and Hyprland: same answers.
