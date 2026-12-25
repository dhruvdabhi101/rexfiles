#!/bin/sh
# Builds rexfiles, installs it, and adds it to the Rex config.
set -eu
cd "$(dirname "$0")"
cargo build --release
conf="${XDG_CONFIG_HOME:-$HOME/.config}/rex"
mkdir -p "$HOME/.local/bin" "$conf"
install -m 755 "${CARGO_TARGET_DIR:-target}/release/rexfiles" "$HOME/.local/bin/rexfiles"
install -m 644 rexfiles.lua "$conf/rexfiles.lua"
touch "$conf/init.lua"
grep -q 'require("rexfiles")' "$conf/init.lua" ||
  printf '\nrequire("rexfiles") -- file, database and screenshot browser\n' >> "$conf/init.lua"
rex config check
rex config reload
