#!/usr/bin/env sh
# Build qdrop and install it to ~/.local/bin, with an autostart entry and an app launcher entry.
# Works on Debian/Ubuntu, Arch/Manjaro and Fedora.
#   ./install.sh                         build + install + start in background
#   ./install.sh --hotkey '<Super><Shift>d'   also bind a hotkey (XFCE, GNOME)
#   ./install.sh --ufw                   also allow qdrop's ports in ufw (asks for sudo)
#   ./install.sh --uninstall
set -e
cd "$(dirname "$0")"
PREFIX="$HOME/.local"
AUTOSTART="${XDG_CONFIG_HOME:-$HOME/.config}/autostart/qdrop.desktop"
DESKTOP="${XDG_DATA_HOME:-$HOME/.local/share}/applications/qdrop.desktop"
CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/qdrop/config"
HOTKEY=""
UFW=0

while [ $# -gt 0 ]; do
  case "$1" in
    --hotkey)
      [ $# -ge 2 ] || { echo "--hotkey needs a key, e.g. --hotkey '<Super><Shift>d'"; exit 2; }
      HOTKEY="$2"; shift 2 ;;
    --ufw) UFW=1; shift ;;
    --uninstall)
      "$PREFIX/bin/qdrop" quit 2>/dev/null || true
      rm -f "$PREFIX/bin/qdrop" "$PREFIX/bin/qdropd" "$AUTOSTART" "$DESKTOP"
      echo "Removed qdrop. Left in place: received files (~/Downloads/qdrop) and config ($CONFIG)."
      exit 0 ;;
    *) echo "unknown option: $1"; exit 2 ;;
  esac
done

# ---- build dependencies: Rust, a C linker, pkg-config, cairo and pango dev files
missing=""
for p in cairo pangocairo; do
  pkg-config --exists "$p" 2>/dev/null || missing="$missing $p"
done
command -v cc >/dev/null 2>&1 || missing="$missing cc"
command -v pkg-config >/dev/null 2>&1 || missing="$missing pkg-config"
if [ -n "$missing" ]; then
  if command -v pacman >/dev/null 2>&1; then
    cmd="sudo pacman -S --needed base-devel pkgconf cairo pango libnotify"
  elif command -v apt-get >/dev/null 2>&1; then
    cmd="sudo apt-get install -y build-essential pkg-config libcairo2-dev libpango1.0-dev libnotify-bin"
  elif command -v dnf >/dev/null 2>&1; then
    cmd="sudo dnf install -y gcc pkgconf cairo-devel pango-devel libnotify"
  else
    echo "Missing build dependencies:$missing (install a C compiler, pkg-config and the cairo and pango dev packages)"; exit 1
  fi
  echo "Missing build dependencies:$missing"
  echo "Will run: $cmd"
  printf "Continue? [Y/n] "
  read -r ans || ans=n
  case "$ans" in n|N) exit 1 ;; esac
  sh -c "$cmd"
fi
if ! command -v cargo >/dev/null 2>&1; then
  if [ -x "$HOME/.cargo/bin/cargo" ]; then
    PATH="$HOME/.cargo/bin:$PATH"
  elif command -v pacman >/dev/null 2>&1; then
    echo "Rust is missing. Will run: sudo pacman -S --needed rust"
    printf "Continue? [Y/n] "; read -r ans || ans=n
    case "$ans" in n|N) exit 1 ;; esac
    sudo pacman -S --needed rust
  else
    echo "Rust is missing. Will install it with rustup (https://rustup.rs) into ~/.cargo"
    printf "Continue? [Y/n] "; read -r ans || ans=n
    case "$ans" in n|N) exit 1 ;; esac
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    PATH="$HOME/.cargo/bin:$PATH"
  fi
fi

# ---- build + install
cargo build --release --locked
"$PREFIX/bin/qdrop" quit 2>/dev/null || true   # stop the old daemon (it runs the old binary)
mkdir -p "$PREFIX/bin"
install -m 755 target/release/qdrop "$PREFIX/bin/qdrop"
install -m 755 target/release/qdropd "$PREFIX/bin/qdropd"

# ---- default config (never overwrites an existing file or symlink, e.g. from stow)
if [ -e "$CONFIG" ] || [ -L "$CONFIG" ]; then
  echo "Keeping existing config: $CONFIG"
else
  install -Dm644 config "$CONFIG"
  echo "Installed default config: $CONFIG"
fi

# ---- start with the session (hidden; the server only runs while the window is open)
mkdir -p "$(dirname "$AUTOSTART")"
cat > "$AUTOSTART" <<EOF
[Desktop Entry]
Type=Application
Name=qdrop
Comment=Phone <-> computer file drop (background process)
Exec=$PREFIX/bin/qdropd
NoDisplay=true
X-GNOME-Autostart-enabled=true
EOF

# ---- app launcher entry (Omarchy's Super+Alt+Space, XFCE/GNOME/KDE menus)
mkdir -p "$(dirname "$DESKTOP")"
cat > "$DESKTOP" <<EOF
[Desktop Entry]
Type=Application
Name=qdrop
GenericName=Phone file drop
Comment=Send files and text between your phone and this computer over Wi-Fi with a QR code
Exec=$PREFIX/bin/qdrop show
Icon=folder-download
Terminal=false
Categories=Utility;Network;FileTransfer;
Keywords=phone;share;send;transfer;qr;airdrop;wifi;
EOF

sleep 0.2
(setsid "$PREFIX/bin/qdropd" >/dev/null 2>&1 &)

# ---- firewall
port=$(sed -n 's/^[[:space:]]*port[[:space:]]*=[[:space:]]*\([0-9]*\).*/\1/p' "$CONFIG" 2>/dev/null | tail -1)
port=${port:-28317}
ufw_on=0
grep -qi '^[[:space:]]*ENABLED=yes' /etc/ufw/ufw.conf 2>/dev/null && ufw_on=1
if [ "$port" != "0" ]; then
  ufw_cmd="sudo ufw allow from 192.168.0.0/16 to any port $port:$((port + 9)) proto tcp comment qdrop"
else
  ufw_cmd=""
fi
if [ "$UFW" = 1 ]; then
  if ! command -v ufw >/dev/null 2>&1; then
    echo "ufw is not installed: nothing to do."
  elif [ -z "$ufw_cmd" ]; then
    echo "port = 0 (any free port) can't be allowed in a firewall; set a fixed port in $CONFIG first."
  else
    echo "Running: $ufw_cmd"
    sh -c "$ufw_cmd"
    echo "If your Wi-Fi uses 10.x or 172.16-31.x addresses, allow that range too (see README.md)."
  fi
fi

# ---- hotkey
bind_hotkey() {
  key="$1"; cmd="$PREFIX/bin/qdrop"
  case "$(printf '%s' "${XDG_CURRENT_DESKTOP:-}" | tr '[:upper:]' '[:lower:]')" in
    *xfce*)
      xfconf-query -c xfce4-keyboard-shortcuts -p "/commands/custom/$key" -n -t string -s "$cmd" ;;
    *gnome*|*unity*)
      schema=org.gnome.settings-daemon.plugins.media-keys
      p=/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/qdrop/
      gsettings set "$schema.custom-keybinding:$p" name 'qdrop' &&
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
echo "Installed: $PREFIX/bin/qdrop (hotkey command) and $PREFIX/bin/qdropd (background process)"
echo "Files from the phone are saved in ~/Downloads/qdrop (save_dir in $CONFIG)"
if [ "$ufw_on" = 1 ] && [ "$UFW" = 0 ] && [ -n "$ufw_cmd" ]; then
  echo
  echo "ufw is on, so the phone can't connect yet. Allow qdrop's ports once with:"
  echo "  $ufw_cmd"
  echo "(or run ./install.sh --ufw)"
fi
if [ -n "$HOTKEY" ] && bind_hotkey "$HOTKEY"; then
  echo "Bound $HOTKEY to qdrop."
else
  [ -n "$HOTKEY" ] && echo "Could not bind the hotkey automatically on '${XDG_CURRENT_DESKTOP:-unknown}'."
  cat <<EOF
Bind a hotkey to: $PREFIX/bin/qdrop
  XFCE:      Settings > Keyboard > Application Shortcuts   (or ./install.sh --hotkey '<Super><Shift>d')
  GNOME:     Settings > Keyboard > Custom Shortcuts         (or ./install.sh --hotkey '<Super><Shift>d')
  KDE:       System Settings > Shortcuts > Add New > Command
  sxhkd:     super + shift + d  ->  $PREFIX/bin/qdrop
  i3:        bindsym \$mod+Shift+d exec --no-startup-id $PREFIX/bin/qdrop
  Hyprland / Omarchy: see README.md ("Bind a hotkey")
EOF
fi
case ":$PATH:" in *":$PREFIX/bin:"*) ;; *) echo "Note: add $PREFIX/bin to your PATH" ;; esac
