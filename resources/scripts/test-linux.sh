#!/usr/bin/env bash
# Runs the Windows tests on Linux by cross-compiling to
# `x86_64-pc-windows-gnu` and running the test binaries under headless Wine.
#
# Usage: resources/scripts/test-linux.sh [<cargo test args>...]
#
# Requires: mingw-w64, Wine, and (on non-x86_64 hosts) box64.
# Overrides: `WINE64`, `BOX64`, `WINEPREFIX`, `RUST_TEST_TOOLCHAIN`.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."

target=x86_64-pc-windows-gnu
toolchain=${RUST_TEST_TOOLCHAIN:-stable}

die() {
  echo "test-linux: $*" >&2
  exit 1
}

# Prints the first argument that resolves to an executable.
first_executable() {
  local candidate
  for candidate in "$@"; do
    if command -v "$candidate" 2>/dev/null; then return; fi
  done
  return 1
}

command -v x86_64-w64-mingw32-gcc >/dev/null \
  || die "x86_64-w64-mingw32-gcc not found (install mingw-w64)."

# `wine64` is preferred, since `wine` can be a 32-bit binary that box64 is
# unable to run.
wine=$(first_executable ${WINE64:+"$WINE64"} \
  "$HOME"/.local/opt/wine-*/bin/wine64 wine64 wine) \
  || die "wine64 not found (set WINE64)."

wineserver=$(first_executable "$(dirname "$wine")/wineserver" wineserver) \
  || die "wineserver not found."

runner=$wine
if [[ $(uname -m) != x86_64 ]]; then
  box64=$(first_executable ${BOX64:+"$BOX64"} \
    "$HOME/.local/opt/box64/bin/box64" box64) \
    || die "box64 not found (set BOX64)."
  runner="$box64 $wine"
fi

rustup target list --installed --toolchain "$toolchain" | grep -qx "$target" \
  || rustup target add --toolchain "$toolchain" "$target"

export WINEPREFIX=${WINEPREFIX:-${XDG_CACHE_HOME:-$HOME/.cache}/glazewm-test/wine}
export WINEDEBUG=${WINEDEBUG:--all} WINEDLLOVERRIDES="mscoree,mshtml="
export BOX64_LOG=${BOX64_LOG:-0}
# Never open windows on the caller's desktop.
unset DISPLAY WAYLAND_DISPLAY

# Without a display, Wine only creates windows if its null graphics driver is
# enabled. The driver is picked when Wine starts, so the first server has to
# exit before the tests run.
mkdir -p "$WINEPREFIX"
(
  flock 9
  if [[ ! -e $WINEPREFIX/.null-driver ]]; then
    # `$runner` is intentionally split into box64 and Wine.
    $runner reg add 'HKCU\Software\Wine\Drivers' /v Graphics /d null /f \
      >/dev/null 9>&- || die "failed to set up $WINEPREFIX."
    ${box64:-} "$wineserver" -k 9>&- || true
    ${box64:-} "$wineserver" -w 9>&-
    touch "$WINEPREFIX/.null-driver"
  fi
) 9>"$WINEPREFIX/.setup-lock"

# The crates use nightly features, which `RUSTC_BOOTSTRAP` enables on stable.
export RUSTC_BOOTSTRAP=1
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=$runner

exec cargo "+$toolchain" test --locked --target "$target" "$@"
