#!/usr/bin/env sh
# Build qnote and install it to ~/.local/bin, with an autostart entry and an app launcher entry.
# Works on Debian/Ubuntu, Arch/Manjaro and Fedora.
#   ./install.sh                         build + install + start in background
#   ./install.sh --hotkey '<Super>n'     also bind a hotkey (XFCE, GNOME)
#   ./install.sh --uninstall
set -e
cd "$(dirname "$0")"
PREFIX="$HOME/.local"
AUTOSTART="${XDG_CONFIG_HOME:-$HOME/.config}/autostart/qnote.desktop"
DESKTOP="${XDG_DATA_HOME:-$HOME/.local/share}/applications/qnote.desktop"
CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/qnote/config"
NOTES="${XDG_DATA_HOME:-$HOME/.local/share}/qnote"
HOTKEY=""

while [ $# -gt 0 ]; do
  case "$1" in
    --hotkey)
      [ $# -ge 2 ] || { echo "--hotkey needs a key, e.g. --hotkey '<Super>n'"; exit 2; }
      HOTKEY="$2"; shift 2 ;;
    --uninstall)
      "$PREFIX/bin/qnote" quit 2>/dev/null || true
      rm -f "$PREFIX/bin/qnote" "$PREFIX/bin/qnoted" "$AUTOSTART" "$DESKTOP"
      echo "Removed qnote. Left in place: your notes ($NOTES) and config ($CONFIG)."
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
"$PREFIX/bin/qnote" quit 2>/dev/null || true   # the old daemon saves your notes and exits
make install PREFIX="$PREFIX"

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
Name=qnote
Comment=Popup scratchpad (background process)
Exec=$PREFIX/bin/qnoted
NoDisplay=true
X-GNOME-Autostart-enabled=true
EOF

# ---- app launcher entry (Omarchy's Super+Alt+Space, XFCE/GNOME/KDE menus)
mkdir -p "$(dirname "$DESKTOP")"
cat > "$DESKTOP" <<EOF
[Desktop Entry]
Type=Application
Name=qnote
GenericName=Scratchpad
Comment=Popup notes for phone numbers, commands and other snippets
Exec=$PREFIX/bin/qnote show
Icon=accessories-text-editor
Terminal=false
Categories=Utility;TextEditor;
Keywords=notes;scratchpad;snippets;clipboard;
EOF

sleep 0.2
(setsid "$PREFIX/bin/qnoted" >/dev/null 2>&1 &)

# ---- hotkey
bind_hotkey() {
  key="$1"; cmd="$PREFIX/bin/qnote"
  case "$(printf '%s' "${XDG_CURRENT_DESKTOP:-}" | tr '[:upper:]' '[:lower:]')" in
    *xfce*)
      xfconf-query -c xfce4-keyboard-shortcuts -p "/commands/custom/$key" -n -t string -s "$cmd" ;;
    *gnome*|*unity*)
      schema=org.gnome.settings-daemon.plugins.media-keys
      p=/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/qnote/
      gsettings set "$schema.custom-keybinding:$p" name 'qnote' &&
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
echo "Installed: $PREFIX/bin/qnote (hotkey command) and $PREFIX/bin/qnoted (background process)"
echo "Notes are saved in $NOTES/notes"
if [ -n "$HOTKEY" ] && bind_hotkey "$HOTKEY"; then
  echo "Bound $HOTKEY to qnote."
else
  [ -n "$HOTKEY" ] && echo "Could not bind the hotkey automatically on '${XDG_CURRENT_DESKTOP:-unknown}'."
  cat <<EOF
Bind a hotkey to: $PREFIX/bin/qnote
  XFCE:      Settings > Keyboard > Application Shortcuts   (or ./install.sh --hotkey '<Super>n')
  GNOME:     Settings > Keyboard > Custom Shortcuts         (or ./install.sh --hotkey '<Super>n')
  KDE:       System Settings > Shortcuts > Add New > Command
  i3:        bindsym \$mod+n exec --no-startup-id $PREFIX/bin/qnote
  Hyprland / Omarchy: see README.md ("Bind a hotkey")
EOF
fi
case ":$PATH:" in *":$PREFIX/bin:"*) ;; *) echo "Note: add $PREFIX/bin to your PATH" ;; esac
