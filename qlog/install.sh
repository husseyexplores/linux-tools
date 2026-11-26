#!/usr/bin/env sh
# Build qlog from source and install to ~/.local/bin (works on Debian/Ubuntu, Arch, Fedora).
set -e
cd "$(dirname "$0")"
if ! command -v cargo >/dev/null 2>&1; then
  [ -x "$HOME/.cargo/bin/cargo" ] || curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
  PATH="$HOME/.cargo/bin:$PATH"
fi
command -v cc >/dev/null 2>&1 || { echo "Need a C linker: apt install build-essential | pacman -S base-devel | dnf install gcc"; exit 1; }
# qlog links to libsystemd.so.0, which every systemd system has. The build links through a
# symlink to it, so the libsystemd-dev / systemd-devel package isn't needed.
lib=""
for d in /usr/lib/x86_64-linux-gnu /usr/lib/aarch64-linux-gnu /usr/lib64 /usr/lib /lib/x86_64-linux-gnu /lib64 /lib; do
  [ -e "$d/libsystemd.so.0" ] && { lib="$d/libsystemd.so.0"; break; }
done
[ -z "$lib" ] && lib=$(/sbin/ldconfig -p 2>/dev/null | awk '/libsystemd\.so\.0 / {print $NF; exit}')
[ -n "$lib" ] || { echo "Can't find libsystemd.so.0: qlog needs a systemd system"; exit 1; }
mkdir -p target/syslib
ln -sf "$lib" target/syslib/libsystemd.so
cargo build --release
mkdir -p "$HOME/.local/bin"
install -m 755 target/release/qlog "$HOME/.local/bin/qlog"
echo "Installed: $HOME/.local/bin/qlog"
case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) echo "Add ~/.local/bin to your PATH" ;; esac
