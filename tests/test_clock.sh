#!/bin/sh
# Exercise real mouse input on a private X server, never the user's desktop.
set -eu
cd "$(dirname "$0")/../src-tauri"
cargo test --locked --lib --no-run
env -u DISPLAY -u WAYLAND_DISPLAY -u WAYLAND_SOCKET xvfb-run -a -s '-screen 0 1000x1000x24 -nolisten tcp' sh -ec '
  export OD_TEST_DISPLAY="$DISPLAY"
  timeout 40s cargo test --locked --lib clock_canvas -- --ignored --nocapture
  OD_CLOCK_FAINT=1 OD_CLOCK_ENDPOINTS_ONLY=1 timeout 40s cargo test --locked --lib clock_canvas -- --ignored --nocapture
'
