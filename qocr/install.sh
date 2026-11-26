#!/usr/bin/env sh
# Build qocr and install it to ~/.local/bin, with an app launcher entry.
# Works on Debian/Ubuntu, Arch/Manjaro and Fedora, on X11 and on Wayland (Hyprland/Omarchy, sway).
#   ./install.sh                         build + install
#   ./install.sh --hotkey '<Super><Shift>t'   also bind a hotkey (XFCE, GNOME)
#   ./install.sh --uninstall
set -e
cd "$(dirname "$0")"
PREFIX="$HOME/.local"
DESKTOP="${XDG_DATA_HOME:-$HOME/.local/share}/applications/qocr.desktop"
CONFIG="${XDG_CONFIG_HOME:-$HOME/.config}/qocr/config"
HOTKEY=""

while [ $# -gt 0 ]; do
  case "$1" in
    --hotkey) HOTKEY="$2"; shift 2 ;;
    --uninstall)
      rm -f "$PREFIX/bin/qocr" "$DESKTOP"
      echo "Removed qocr. Left in place: your config ($CONFIG)."
      exit 0 ;;
    *) echo "unknown option: $1"; exit 2 ;;
  esac
done

wayland=false
[ -n "${WAYLAND_DISPLAY:-}" ] && wayland=true

# ---- dependencies: build (X11, cairo, pango) + runtime (tesseract, clipboard, Wayland screenshots)
missing=""   # needed
optional=""  # nice to have: QR codes, notifications, window picking on Hyprland
for p in x11 xext xrandr cairo pangocairo; do
  pkg-config --exists "$p" 2>/dev/null || missing="$missing $p"
done
command -v c++ >/dev/null 2>&1 || missing="$missing c++"
command -v pkg-config >/dev/null 2>&1 || missing="$missing pkg-config"
if ! command -v tesseract >/dev/null 2>&1; then
  missing="$missing tesseract"
elif ! tesseract --list-langs 2>/dev/null | grep -qx eng; then
  missing="$missing tesseract-english-data"
fi
if $wayland; then
  for c in wl-copy grim slurp; do command -v $c >/dev/null 2>&1 || missing="$missing $c"; done
  [ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] && ! command -v jq >/dev/null 2>&1 && optional="$optional jq"
else
  command -v xclip >/dev/null 2>&1 || command -v xsel >/dev/null 2>&1 || missing="$missing xclip"
fi
zbar=false
for f in /usr/lib/libzbar.so.0 /usr/lib64/libzbar.so.0 /usr/lib/*/libzbar.so.0; do [ -e "$f" ] && zbar=true; done
$zbar || optional="$optional zbar"
command -v notify-send >/dev/null 2>&1 || optional="$optional notify-send"

if [ -n "$missing$optional" ]; then
  if command -v pacman >/dev/null 2>&1; then
    cmd="sudo pacman -S --needed base-devel pkgconf libx11 libxext libxrandr cairo pango tesseract tesseract-data-eng zbar libnotify"
    if $wayland; then cmd="$cmd wl-clipboard grim slurp jq"; else cmd="$cmd xclip"; fi
  elif command -v apt-get >/dev/null 2>&1; then
    cmd="sudo apt-get install -y build-essential pkg-config libx11-dev libxext-dev libxrandr-dev libcairo2-dev libpango1.0-dev tesseract-ocr tesseract-ocr-eng zbar-tools libnotify-bin"
    if $wayland; then cmd="$cmd wl-clipboard grim slurp jq"; else cmd="$cmd xclip"; fi
  elif command -v dnf >/dev/null 2>&1; then
    cmd="sudo dnf install -y gcc-c++ make pkgconf libX11-devel libXext-devel libXrandr-devel cairo-devel pango-devel tesseract tesseract-langpack-eng zbar libnotify"
    if $wayland; then cmd="$cmd wl-clipboard grim slurp jq"; else cmd="$cmd xclip"; fi
  else
    cmd=""
  fi
  if [ -z "$missing" ]; then
    echo "Optional, not installed:$optional"
    [ -n "$cmd" ] && echo "  (to add them: $cmd)"
  elif [ -z "$cmd" ]; then
    echo "Missing:$missing (install the dev packages for X11, Xrandr, cairo, pango; tesseract with English data; xclip or wl-clipboard)"; exit 1
  else
    echo "Missing:$missing${optional:+ (optional:$optional)}"
    echo "Will run: $cmd"
    printf "Continue? [Y/n] "
    read -r ans || ans=n
    case "$ans" in n|N) exit 1 ;; esac
    sh -c "$cmd"
  fi
fi

# ---- build + install
make -j"$(nproc 2>/dev/null || echo 2)"
make install PREFIX="$PREFIX"

# ---- default config (never overwrites an existing file or symlink, e.g. from stow)
if [ -e "$CONFIG" ] || [ -L "$CONFIG" ]; then
  echo "Keeping existing config: $CONFIG"
else
  install -Dm644 config "$CONFIG"
  echo "Installed default config: $CONFIG"
fi

# ---- app launcher entry (Omarchy's Super+Alt+Space, XFCE/GNOME/KDE menus)
mkdir -p "$(dirname "$DESKTOP")"
cat > "$DESKTOP" <<EOF
[Desktop Entry]
Type=Application
Name=qocr
GenericName=Copy Text from Screen
Comment=Select an area of the screen and copy its text (OCR)
Exec=$PREFIX/bin/qocr
Icon=edit-select-all
Terminal=false
Categories=Utility;
Keywords=ocr;text;screenshot;clipboard;qr;
EOF

# ---- hotkey
bind_hotkey() {
  key="$1"; cmd="$PREFIX/bin/qocr"
  case "$(printf '%s' "${XDG_CURRENT_DESKTOP:-}" | tr '[:upper:]' '[:lower:]')" in
    *xfce*)
      xfconf-query -c xfce4-keyboard-shortcuts -p "/commands/custom/$key" -n -t string -s "$cmd" ;;
    *gnome*|*unity*)
      schema=org.gnome.settings-daemon.plugins.media-keys
      p=/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/qocr/
      gsettings set "$schema.custom-keybinding:$p" name 'qocr' &&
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
echo "Installed: $PREFIX/bin/qocr"
if [ -n "$HOTKEY" ] && bind_hotkey "$HOTKEY"; then
  echo "Bound $HOTKEY to qocr."
else
  [ -n "$HOTKEY" ] && echo "Could not bind the hotkey automatically on '${XDG_CURRENT_DESKTOP:-unknown}'."
  cat <<EOF
Bind a hotkey to: $PREFIX/bin/qocr
  XFCE:      Settings > Keyboard > Application Shortcuts   (or ./install.sh --hotkey '<Super><Shift>t')
  GNOME:     Settings > Keyboard > Custom Shortcuts         (or ./install.sh --hotkey '<Super><Shift>t')
  KDE:       System Settings > Shortcuts > Add New > Command
  i3:        bindsym \$mod+Shift+t exec --no-startup-id $PREFIX/bin/qocr
  Hyprland / Omarchy: see README.md ("Bind a hotkey")
EOF
fi
case ":$PATH:" in *":$PREFIX/bin:"*) ;; *) echo "Note: add $PREFIX/bin to your PATH" ;; esac
