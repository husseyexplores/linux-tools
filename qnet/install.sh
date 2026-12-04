#!/usr/bin/env sh
# Build qnet and install it to ~/.local/bin, with an autostart entry and an app launcher entry.
# Works on Debian/Ubuntu, Arch/Manjaro and Fedora.
#   ./install.sh                         build + install + start in background
#   ./install.sh --hotkey '<Super>i'     also bind a hotkey (XFCE, GNOME)
#   ./install.sh --no-setcap             don't ask for sudo; the process list then shows TCP only
#   ./install.sh --uninstall
set -e
cd "$(dirname "$0")"
PREFIX="$HOME/.local"
AUTOSTART="${XDG_CONFIG_HOME:-$HOME/.config}/autostart/qnet.desktop"
DESKTOP="${XDG_DATA_HOME:-$HOME/.local/share}/applications/qnet.desktop"
CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/qnet/config"
CAP="$PREFIX/bin/qnet-cap"
HOTKEY=""
SETCAP=ask

while [ $# -gt 0 ]; do
  case "$1" in
    --hotkey)
      [ $# -ge 2 ] || { echo "--hotkey needs a key, e.g. --hotkey '<Super>i'"; exit 2; }
      HOTKEY="$2"; shift 2 ;;
    --no-setcap) SETCAP=no; shift ;;
    --uninstall)
      "$PREFIX/bin/qnet" quit 2>/dev/null || true
      rm -f "$PREFIX/bin/qnet" "$PREFIX/bin/qnetd" "$CAP" "$AUTOSTART" "$DESKTOP" "$PREFIX/lib/qnet/qnet-cap.src"
      rmdir "$PREFIX/lib/qnet" 2>/dev/null || true
      echo "Removed qnet. Left in place: your config ($CONFIG)."
      exit 0 ;;
    *) echo "unknown option: $1"; exit 2 ;;
  esac
done

# ---- build dependencies
missing=""
for p in x11 xext xrandr cairo pangocairo fontconfig; do
  pkg-config --exists "$p" 2>/dev/null || missing="$missing $p"
done
if [ -n "$missing" ] || ! command -v c++ >/dev/null 2>&1 || ! command -v pkg-config >/dev/null 2>&1; then
  if command -v pacman >/dev/null 2>&1; then
    cmd="sudo pacman -S --needed base-devel pkgconf libx11 libxext libxrandr cairo pango fontconfig"
  elif command -v apt-get >/dev/null 2>&1; then
    cmd="sudo apt-get install -y build-essential pkg-config libx11-dev libxext-dev libxrandr-dev libcairo2-dev libpango1.0-dev libfontconfig-dev"
  elif command -v dnf >/dev/null 2>&1; then
    cmd="sudo dnf install -y gcc-c++ make pkgconf libX11-devel libXext-devel libXrandr-devel cairo-devel pango-devel fontconfig-devel"
  else
    echo "Missing build dependencies:$missing (install the dev packages for X11, Xext, Xrandr, cairo, pango, fontconfig)"; exit 1
  fi
  echo "Missing build dependencies:$missing"
  echo "Will run: $cmd"
  printf "Continue? [Y/n] "
  read -r ans || ans=n
  case "$ans" in n|N) exit 1 ;; esac
  sh -c "$cmd"
fi

# ---- build + install
make -j"$(nproc 2>/dev/null || echo 2)"
"$PREFIX/bin/qnet" quit 2>/dev/null || true
make install PREFIX="$PREFIX"   # qnet-cap is replaced only when it changed, so its capability stays

# ---- the capture helper's one privilege
# qnet-cap needs cap_net_raw to count packets (UDP and QUIC too, not just TCP). It is the only
# privileged part: it drops the capability right after opening its socket and only ever reports
# byte counts per connection. Mode 0700: only you can run it.
# getcap/setcap live in /usr/sbin, which often isn't on a user's PATH (Debian).
sbin_tool() { command -v "$1" 2>/dev/null || { for d in /usr/sbin /sbin; do [ -x "$d/$1" ] && { echo "$d/$1"; return; }; done; }; }
has_cap() { g=$(sbin_tool getcap) && [ -n "$g" ] && "$g" "$CAP" 2>/dev/null | grep -q cap_net_raw; }
if has_cap; then
  echo "qnet-cap already has cap_net_raw."
elif [ "$SETCAP" = no ]; then
  echo "Skipped setcap: qnet will list processes for TCP traffic only (see README)."
else
  echo
  echo "qnet can show which process uses the network for all traffic (UDP and QUIC too, as used by"
  echo "browsers and video calls) if its small helper may capture packet headers."
  echo "That needs one capability on one file:  sudo setcap cap_net_raw=ep $CAP"
  echo "Without it qnet still works, and the process list covers TCP only."
  printf "Set it now? [Y/n] "
  read -r ans || ans=n
  case "$ans" in
    n|N) echo "Skipped. Run the setcap line above any time (after each update that changes qnet-cap)." ;;
    *)
      if [ -z "$(sbin_tool setcap)" ]; then
        if command -v pacman >/dev/null 2>&1; then sudo pacman -S --needed libcap
        elif command -v apt-get >/dev/null 2>&1; then sudo apt-get install -y libcap2-bin
        elif command -v dnf >/dev/null 2>&1; then sudo dnf install -y libcap
        fi
      fi
      SETCAP_BIN=$(sbin_tool setcap); SETCAP_BIN=${SETCAP_BIN:-/usr/sbin/setcap}
      if sudo "$SETCAP_BIN" cap_net_raw=ep "$CAP"; then
        if findmnt -no OPTIONS -T "$CAP" 2>/dev/null | grep -q nosuid; then
          echo "Note: $(dirname "$CAP") is on a nosuid mount, where file capabilities are ignored."
          echo "      qnet will fall back to TCP only."
        fi
        echo "Set cap_net_raw on $CAP."
      else
        echo "setcap failed: qnet will list processes for TCP traffic only."
      fi ;;
  esac
fi

# ---- default config (never overwrites an existing file or symlink, e.g. from stow)
if [ -e "$CONFIG" ] || [ -L "$CONFIG" ]; then
  echo "Keeping existing config: $CONFIG"
else
  install -Dm644 config "$CONFIG"
  echo "Installed default config: $CONFIG"
fi

# ---- start with the session (hidden), so the first hotkey press is instant too
mkdir -p "$(dirname "$AUTOSTART")"
cat > "$AUTOSTART" <<EOF
[Desktop Entry]
Type=Application
Name=qnet
Comment=Network monitor popup (background process)
Exec=$PREFIX/bin/qnetd
NoDisplay=true
X-GNOME-Autostart-enabled=true
EOF

# ---- app launcher entry (Omarchy's Super+Alt+Space, XFCE/GNOME/KDE menus)
mkdir -p "$(dirname "$DESKTOP")"
cat > "$DESKTOP" <<EOF
[Desktop Entry]
Type=Application
Name=qnet
GenericName=Network Monitor
Comment=Why is the internet slow? Bandwidth per process, Wi-Fi, ping and DNS at a glance
Exec=$PREFIX/bin/qnet show
Icon=network-wireless
Terminal=false
Categories=Utility;Network;Monitor;
Keywords=network;bandwidth;wifi;ping;dns;internet;speed;nethogs;
EOF

sleep 0.2
(setsid "$PREFIX/bin/qnetd" >/dev/null 2>&1 &)

# ---- hotkey
bind_hotkey() {
  key="$1"; cmd="$PREFIX/bin/qnet"
  case "$(printf '%s' "${XDG_CURRENT_DESKTOP:-}" | tr '[:upper:]' '[:lower:]')" in
    *xfce*)
      xfconf-query -c xfce4-keyboard-shortcuts -p "/commands/custom/$key" -n -t string -s "$cmd" ;;
    *gnome*|*unity*)
      schema=org.gnome.settings-daemon.plugins.media-keys
      p=/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/qnet/
      gsettings set "$schema.custom-keybinding:$p" name 'qnet' &&
      gsettings set "$schema.custom-keybinding:$p" command "$cmd" &&
      gsettings set "$schema.custom-keybinding:$p" binding "$key" || return 1
      list=$(gsettings get $schema custom-keybindings)
      case "$list" in
        *"$p"*) ;;
        "@as []"|"[]") gsettings set $schema custom-keybindings "['$p']" ;;
        *) gsettings set $schema custom-keybindings "$(printf '%s' "$list" | sed "s|]\$|, '$p']|")" ;;
      esac ;;
    *) return 1 ;;
  esac
}

echo
echo "Installed: $PREFIX/bin/qnet (hotkey command), $PREFIX/bin/qnetd (background process)"
echo "           and $CAP (packet-counting helper)"
if [ -n "$HOTKEY" ] && bind_hotkey "$HOTKEY"; then
  echo "Bound $HOTKEY to qnet."
else
  [ -n "$HOTKEY" ] && echo "Could not bind the hotkey automatically on '${XDG_CURRENT_DESKTOP:-unknown}'."
  cat <<EOF
Bind a hotkey to: $PREFIX/bin/qnet
  XFCE:      Settings > Keyboard > Application Shortcuts   (or ./install.sh --hotkey '<Super>i')
  GNOME:     Settings > Keyboard > Custom Shortcuts         (or ./install.sh --hotkey '<Super>i')
  KDE:       System Settings > Shortcuts > Add New > Command
  i3:        bindsym \$mod+i exec --no-startup-id $PREFIX/bin/qnet
  Hyprland / Omarchy: see README.md ("Bind a hotkey")
EOF
fi
command -v curl >/dev/null 2>&1 || echo "Note: the speed test needs curl (install it with your package manager)."
case ":$PATH:" in *":$PREFIX/bin:"*) ;; *) echo "Note: add $PREFIX/bin to your PATH" ;; esac
