#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
# Copy the plugin's scripts AND the programs built from this source tree into a KiCad plugin folder, so the
# two can never be out of step (2026-12-11: scripts copied alone left yesterday's router, which stopped with
# "unknown parameter pace"). Usage: install_dev.sh /path/to/kicad/10.0/plugins/place-route
set -e
HERE=$(cd "$(dirname "$0")" && pwd); DEST=${1:?the plugin folder to install into}
(cd "$HERE/.." && cargo build --release)
mkdir -p "$DEST/bin/linux-x86_64"
cp "$HERE"/*.py "$HERE"/plugin.json "$DEST"/ 2>/dev/null || cp "$HERE"/*.py "$DEST"/
for b in routeralg finish place adjust; do cp "$HERE/../target/release/$b" "$DEST/bin/linux-x86_64/"; done
echo "installed into $DEST"
