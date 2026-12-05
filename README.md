<p align="center"><img src="assets/banner.svg" alt="linux-tools: small, fast tools for the Linux desktop and terminal"></p>

<p align="center">
Ten small tools, each doing one job well. Five pop up on a hotkey and vanish with Esc, five live in your terminal.<br>
Written in C, C++ and Rust: no Electron, no cloud, no accounts. Each one installs on its own with <code>./install.sh</code>.
</p>

## On a hotkey

<table>
<tr>
<td width="50%" valign="top">
<a href="qcalc/"><img src="qcalc/assets/qcalc.gif" alt="qcalc demo"></a>
<h3><a href="qcalc/">qcalc</a></h3>
A calculator one hotkey away. Answers as you type: units, currencies, dates, number bases, variables.
</td>
<td width="50%" valign="top">
<a href="qnote/"><img src="qnote/assets/qnote.gif" alt="qnote demo"></a>
<h3><a href="qnote/">qnote</a></h3>
A scratchpad one hotkey away. Tabs, find across notes, saved on every keystroke. Ctrl+Enter copies a line and hides.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<a href="qocr/"><img src="qocr/assets/qocr.gif" alt="qocr demo"></a>
<h3><a href="qocr/">qocr</a></h3>
Copy text from anywhere on the screen: drag over it, check it, Enter. Keeps code indentation, reads QR codes. Runs locally.
</td>
<td width="50%" valign="top">
<a href="qdrop/"><img src="qdrop/assets/qdrop.gif" alt="qdrop demo"></a>
<h3><a href="qdrop/">qdrop</a></h3>
Files and text between phone and computer over your Wi-Fi. Scan a QR code with the camera. No cloud, no app.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<a href="qnet/"><img src="qnet/assets/qnet.gif" alt="qnet demo"></a>
<h3><a href="qnet/">qnet</a></h3>
Why is my internet slow? Wi-Fi quality, router / internet / DNS checks, bandwidth per process, a speed test with bufferbloat.
</td>
<td width="50%" valign="top">
<a href="qshare/"><img src="qshare/assets/qshare-gtk.gif" alt="qshare-gtk demo"></a>
<h3><a href="qshare/">qshare-gtk</a></h3>
Samba sharing in a window: shares, users, connections, a doctor that explains what's broken. (Also a terminal app, below.)
</td>
</tr>
</table>

## In the terminal

<table>
<tr>
<td width="50%" valign="top">
<a href="qdsk/"><img src="qdsk/assets/qdsk.gif" alt="qdsk demo"></a>
<h3><a href="qdsk/">qdsk</a></h3>
Where did my disk space go? A fast disk-usage explorer, every <code>node_modules</code> and <code>target/</code>, and a cleaner for safe caches only.
</td>
<td width="50%" valign="top">
<a href="qlog/"><img src="qlog/assets/qlog.gif" alt="qlog demo"></a>
<h3><a href="qlog/">qlog</a></h3>
The systemd journal, live and colored. One key for a unit, errors only, a boot, a time range or a search.
</td>
</tr>
<tr>
<td width="50%" valign="top">
<a href="qsvc/"><img src="qsvc/assets/qsvc.gif" alt="qsvc demo"></a>
<h3><a href="qsvc/">qsvc</a></h3>
systemd services without the typing: every unit, its live journal, start / stop / restart / enable on one key.
</td>
<td width="50%" valign="top">
<a href="qopenwith/"><img src="qopenwith/assets/qopenwith.gif" alt="qopenwith demo"></a>
<h3><a href="qopenwith/">qopenwith</a></h3>
Which app opens this file, and why? Every file type's default, the line that decided it, one key to change it.
</td>
</tr>
<tr>
<td colspan="2" valign="top" align="center">
<a href="qshare/"><img src="qshare/assets/qshare.gif" width="600" alt="qshare demo"></a>
<h3><a href="qshare/">qshare</a></h3>
Samba without hand-editing <code>smb.conf</code>: share folders, see who's connected, fix what's broken, mount other machines' shares.<br>Every change shows its diff first. Also scriptable: <code>qshare --add ~/Videos --guest</code>.
</td>
</tr>
</table>

## What they have in common

- **Instant.** qcalc, qnote, qdrop and qnet wait hidden in the background, so the hotkey only shows a window that's already there. The terminal apps read files and system interfaces directly instead of running helper commands, so their first screen is up in a fraction of a second.
- **Private.** No accounts, no telemetry. qocr's OCR runs locally, qdrop never leaves your local network, and qnet's speed test runs only when you start it.
- **Careful with root.** Each tool runs as you. When a step needs root, you see what will run first; qshare also shows the file's diff and keeps a backup.
- **Your input is safe.** qcalc and qnote save after every keystroke, atomically. qopenwith and qshare back up every file they change.
- **Fits your desktop.** XFCE, GNOME, KDE, i3, Hyprland/Omarchy; Debian/Ubuntu, Arch, Fedora. The popups follow the Omarchy theme and let you change every color and shortcut; the terminal apps use your terminal's colors.

## Install

Every tool lives in its own folder and installs on its own. `install.sh` checks the dependencies (and offers to install missing ones), builds, and installs to `~/.local/bin`. No root needed except for a few optional, clearly explained steps.

```sh
git clone https://github.com/husseyexplores/linux-tools
cd linux-tools/qcalc     # or any other tool
./install.sh
```

Each tool's README covers its hotkey setup, config and the details.

| Tool | What | Where | Language |
|------|------|-------|----------|
| [qcalc](qcalc/) | popup calculator | hotkey | C++ |
| [qnote](qnote/) | popup scratchpad | hotkey | C++ |
| [qocr](qocr/) | screen OCR to clipboard | hotkey | C++ |
| [qdrop](qdrop/) | phone ⇄ computer over Wi-Fi | hotkey | Rust |
| [qnet](qnet/) | network monitor and speed test | hotkey | C++ |
| [qdsk](qdsk/) | disk usage and cache cleaner | terminal | Rust |
| [qlog](qlog/) | systemd journal viewer | terminal | Rust |
| [qsvc](qsvc/) | systemd service manager | terminal | Rust |
| [qopenwith](qopenwith/) | default apps manager | terminal | Rust |
| [qshare](qshare/) | Samba manager | terminal, window, CLI | Rust |

## License

[MIT](LICENSE)
