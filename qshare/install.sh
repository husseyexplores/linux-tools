#!/usr/bin/env sh
# Build qshare (terminal) and qshare-gtk (window) and install them to ~/.local/bin, plus the
# window's root helper and its polkit rule (with sudo, once). Debian/Ubuntu, Arch, Fedora.
#   QSHARE_NO_HELPER=1 ./install.sh   skips the sudo step (the terminal app doesn't need it)
set -e
cd "$(dirname "$0")"
if ! command -v cargo >/dev/null 2>&1; then
  [ -x "$HOME/.cargo/bin/cargo" ] || curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  PATH="$HOME/.cargo/bin:$PATH"
fi
command -v cc >/dev/null 2>&1 || { echo "Need a C linker: apt install build-essential | pacman -S base-devel | dnf install gcc"; exit 1; }

GTK=1
if ! pkg-config --exists 'gtk4 >= 4.10' 2>/dev/null; then
  GTK=0
  echo "GTK 4 development files not found: building only the terminal app."
  echo "For the window too: apt install libgtk-4-dev | pacman -S gtk4 | dnf install gtk4-devel, then run this again."
fi
if [ "$GTK" = 1 ]; then cargo build --release; else cargo build --release -p qshare; fi

mkdir -p "$HOME/.local/bin"
install -m 755 target/release/qshare "$HOME/.local/bin/qshare"
echo "Installed: $HOME/.local/bin/qshare"

if [ "$GTK" = 1 ]; then
  install -m 755 target/release/qshare-gtk "$HOME/.local/bin/qshare-gtk"
  mkdir -p "$HOME/.local/share/applications"
  sed "s|^Exec=.*|Exec=$HOME/.local/bin/qshare-gtk|" gtk/org.qshare.Qshare.desktop > "$HOME/.local/share/applications/org.qshare.Qshare.desktop"
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$HOME/.local/share/applications" || true
  echo "Installed: $HOME/.local/bin/qshare-gtk (menu: File Sharing)"
  if [ "${QSHARE_NO_HELPER:-}" != 1 ]; then
    echo
    echo "The window changes system files through a small root helper, started by pkexec."
    echo "Installing it and its polkit rule needs sudo, once:"
    echo "  /usr/local/libexec/qshare/qshare-helper"
    echo "  /usr/share/polkit-1/actions/org.qshare.helper.policy"
    sudo install -D -m 755 -o root -g root target/release/qshare-helper /usr/local/libexec/qshare/qshare-helper
    sudo install -D -m 644 -o root -g root helper/org.qshare.helper.policy /usr/share/polkit-1/actions/org.qshare.helper.policy
    echo "Installed the helper."
  fi
fi
case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) echo "Add ~/.local/bin to your PATH" ;; esac
