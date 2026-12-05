#!/usr/bin/env sh
# Build and install qshare: the terminal app (qshare), the window (qshare-gtk), or both, to
# ~/.local/bin. The window also needs a small root helper and its polkit rule (sudo, once).
# Debian/Ubuntu, Arch, Fedora. Safe to run again: it installs what's missing, updates what
# changed and leaves the rest alone.
#   ./install.sh            asks what to install (in a terminal; otherwise installs the default)
#   ./install.sh --tui      terminal app only        --gui   window only     --both   both
#   ./install.sh -y         the default without asking: what's installed already, else both
#   QSHARE_INSTALL=tui|gui|both   same as the options, for pipelines (curl ... | sh)
#   QSHARE_NO_HELPER=1      skips the helper's sudo step
# With --tui/--gui/--both/-y it never asks anything; sudo (for the helper) may still prompt.
set -e
cd "$(dirname "$0")"

BIN="$HOME/.local/bin"
APPS="$HOME/.local/share/applications"
DESKTOP="$APPS/org.qshare.Qshare.desktop"
HELPER=/usr/local/libexec/qshare/qshare-helper
POLICY=/usr/share/polkit-1/actions/org.qshare.helper.policy

say() { printf '%s\n' "$*"; }
fail() { printf 'qshare install: %s\n' "$*" >&2; exit 1; }

PM=
for p in apt-get pacman dnf zypper; do command -v "$p" >/dev/null 2>&1 && { PM=$p; break; }; done
hint() { # what to install for: linker | gtk | pkexec
  case "$PM:$1" in
    apt-get:linker) say "sudo apt install build-essential" ;;
    pacman:linker) say "sudo pacman -S --needed base-devel" ;;
    dnf:linker) say "sudo dnf install gcc" ;;
    zypper:linker) say "sudo zypper install gcc" ;;
    apt-get:gtk) say "sudo apt install libgtk-4-dev pkg-config" ;;
    pacman:gtk) say "sudo pacman -S --needed gtk4 pkgconf" ;;
    dnf:gtk | zypper:gtk) say "sudo ${PM} install gtk4-devel pkgconf" ;;
    apt-get:pkexec) say "sudo apt install pkexec   (older releases: policykit-1)" ;;
    pacman:pkexec) say "sudo pacman -S --needed polkit" ;;
    dnf:pkexec | zypper:pkexec) say "sudo ${PM} install polkit" ;;
    *:linker) say "a C compiler/linker (build-essential, base-devel or gcc)" ;;
    *:gtk) say "the GTK 4 development files (libgtk-4-dev, gtk4 or gtk4-devel) and pkg-config" ;;
    *:pkexec) say "polkit's pkexec" ;;
  esac
}

# --- what to install ------------------------------------------------------------------------
WANT=${QSHARE_INSTALL:-}
ASK=1; [ -t 0 ] || ASK=0
case "$WANT" in "" | tui | gui | both) ;; *) fail "QSHARE_INSTALL must be tui, gui or both (not $WANT)" ;; esac
for a in "$@"; do
  case "$a" in
    --tui | --terminal) WANT=tui ;;
    --gui | --window) WANT=gui ;;
    --both | --all) WANT=both ;;
    -y | --yes) ASK=0 ;;
    -h | --help) sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) fail "unknown option $a (try --tui, --gui, --both)" ;;
  esac
done

[ -n "$WANT" ] && ASK=0 # chosen by option: no questions at all
HAVE_TUI=0; [ -x "$BIN/qshare" ] && HAVE_TUI=1
HAVE_GUI=0; [ -x "$BIN/qshare-gtk" ] && HAVE_GUI=1
GTK_OK=0; GTK_VER=
if command -v pkg-config >/dev/null 2>&1; then
  GTK_VER=$(pkg-config --modversion gtk4 2>/dev/null || true)
  pkg-config --exists 'gtk4 >= 4.10' 2>/dev/null && GTK_OK=1
fi

if [ -z "$WANT" ]; then
  # Default: keep what's installed (updating it); on a first install, both when GTK allows.
  case "$HAVE_TUI$HAVE_GUI" in 11) def=1 ;; 10) def=2 ;; 01) def=3 ;; *) if [ "$GTK_OK" = 1 ]; then def=1; else def=2; fi ;; esac
  if [ "$ASK" = 1 ]; then
    say "qshare installer"
    case "$HAVE_TUI$HAVE_GUI" in
      11) say "Installed now: the terminal app and the window (running this again updates them)." ;;
      10) say "Installed now: the terminal app (qshare)." ;;
      01) say "Installed now: the window (qshare-gtk)." ;;
      *) say "Nothing installed yet." ;;
    esac
    [ "$GTK_OK" = 1 ] || say "Note: GTK 4.10+ development files aren't installed, so the window can't be built yet."
    say ""
    say "What should be installed?"
    say "  1) both: the terminal app and the window"
    say "  2) the terminal app only (qshare)"
    say "  3) the window only (qshare-gtk, menu: File Sharing)"
    printf 'Choose 1-3 [%s]: ' "$def"
    read -r ans || ans=
    case "${ans:-$def}" in
      1 | b*) WANT=both ;; 2 | t*) WANT=tui ;; 3 | g* | w*) WANT=gui ;;
      *) fail "no such choice: $ans" ;;
    esac
    say ""
  else
    case $def in 1) WANT=both ;; 2) WANT=tui ;; 3) WANT=gui ;; esac
    say "qshare installer: installing $WANT (choose with --tui, --gui or --both)"
  fi
fi
TUI=0; GUI=0
case $WANT in tui) TUI=1 ;; gui) GUI=1 ;; both) TUI=1; GUI=1 ;; esac

# --- what the build needs -------------------------------------------------------------------
if [ "$GUI" = 1 ] && [ "$GTK_OK" = 0 ]; then
  if [ -n "$GTK_VER" ]; then
    say "The window needs GTK 4.10 or newer; this system has GTK $GTK_VER."
  else
    say "The window needs the GTK 4 development files, which aren't installed. Install them with:"
    say "  $(hint gtk)"
  fi
  if [ "$TUI" = 1 ] && [ "$ASK" = 1 ]; then
    printf 'Install only the terminal app for now? [Y/n]: '
    read -r ans || ans=n
    case "$ans" in n* | N*) fail "nothing installed. Run ./install.sh again once GTK is installed." ;; esac
    GUI=0
  else
    fail "nothing installed. Install GTK as above and run ./install.sh again, or use --tui for the terminal app."
  fi
fi

if ! command -v cargo >/dev/null 2>&1; then
  if [ ! -x "$HOME/.cargo/bin/cargo" ]; then
    say "Rust isn't installed: installing it with rustup to ~/.cargo (no sudo)."
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal \
      || fail "couldn't install Rust. Install it from https://rustup.rs and run this again."
  fi
  PATH="$HOME/.cargo/bin:$PATH"
fi
command -v cc >/dev/null 2>&1 || fail "need a C linker to build. Install it with: $(hint linker)"

# --- build ----------------------------------------------------------------------------------
set --
[ "$TUI" = 1 ] && set -- "$@" -p qshare
[ "$GUI" = 1 ] && set -- "$@" -p qshare-gtk -p qshare-helper
say "Building ($*)…"
cargo build --release "$@" || fail "the build failed (the error is above). If it's about a missing library, install it and run this again; 'cargo clean' helps after a Rust upgrade."

# --- install: only what's missing or changed ------------------------------------------------
same() { [ -f "$2" ] && cmp -s "$1" "$2"; }
put() { # src dest mode label
  if same "$1" "$2"; then say "Up to date: $4"; return; fi
  if [ -e "$2" ]; then w=Updated; else w=Installed; fi
  mkdir -p "$(dirname "$2")"
  install -m "$3" "$1" "$2" || fail "couldn't write $2"
  say "$w: $4"
}

[ "$TUI" = 1 ] && put target/release/qshare "$BIN/qshare" 755 "$BIN/qshare"

if [ "$GUI" = 1 ]; then
  put target/release/qshare-gtk "$BIN/qshare-gtk" 755 "$BIN/qshare-gtk"
  tmp=$(mktemp)
  sed "s|^Exec=.*|Exec=$BIN/qshare-gtk|" gtk/org.qshare.Qshare.desktop > "$tmp"
  if same "$tmp" "$DESKTOP"; then rm -f "$tmp"; say "Up to date: menu entry (File Sharing)"; else
    put "$tmp" "$DESKTOP" 644 "menu entry (File Sharing)"; rm -f "$tmp"
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$APPS" || true
  fi

  if same target/release/qshare-helper "$HELPER" && same helper/org.qshare.helper.policy "$POLICY"; then
    say "Up to date: the root helper ($HELPER)"
  elif [ "${QSHARE_NO_HELPER:-}" = 1 ]; then
    say "Skipped the root helper (QSHARE_NO_HELPER=1): the window can't change system files until it's installed."
  else
    if [ -e "$HELPER" ]; then w="Updating"; else w="Installing"; fi
    say ""
    say "$w the window's root helper. It's the only part that runs as root, started by pkexec"
    say "for each change you confirm. This needs sudo, once:"
    say "  $HELPER"
    say "  $POLICY"
    if sudo install -D -m 755 -o root -g root target/release/qshare-helper "$HELPER" \
      && sudo install -D -m 644 -o root -g root helper/org.qshare.helper.policy "$POLICY"; then
      say "Done: the root helper."
    else
      say "The helper wasn't installed (sudo failed or was cancelled). The window still opens, but"
      say "can't change system files until it is: run ./install.sh --gui again."
    fi
  fi
  command -v pkexec >/dev/null 2>&1 || say "Note: pkexec isn't installed, and the window needs it for root steps: $(hint pkexec)"
fi

# --- what's left from before ----------------------------------------------------------------
if [ "$TUI" = 0 ] && [ "$HAVE_TUI" = 1 ]; then
  say "Left as is: the terminal app from before ($BIN/qshare; remove it with: rm $BIN/qshare)"
fi
if [ "$GUI" = 0 ] && [ "$HAVE_GUI" = 1 ]; then
  say "Left as is: the window from before ($BIN/qshare-gtk). To remove it:"
  say "  rm $BIN/qshare-gtk $DESKTOP"
  say "  sudo rm -r ${HELPER%/*} $POLICY"
fi
case ":$PATH:" in *":$BIN:"*) ;; *) say "Add ~/.local/bin to your PATH to run qshare by name." ;; esac
if [ "$TUI" = 1 ] && [ "$GUI" = 1 ]; then say "Run: qshare (terminal) or open File Sharing from the menu (qshare-gtk)."
elif [ "$TUI" = 1 ]; then say "Run: qshare"
else say "Run: open File Sharing from the menu, or qshare-gtk"; fi
