#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
# Build the installable plugin package: dist/place-route-kicad-<version>-<system>.zip
# Layout as KiCad's Plugin and Content Manager wants it: plugins/ (the plugin's files), resources/icon.png,
# metadata.json. The Rust programs for THIS machine go into plugins/bin/<system>-<cpu>/ (pipeline.py looks there).
# Install in KiCad: Plugin and Content Manager > Install from File.
set -e
HERE="$(cd "$(dirname "$0")" && pwd)"; cd "$HERE"
(cd .. && cargo build --release 2>&1 | tail -1)
VER=$(/usr/bin/python3 -c "import json;print(json.load(open('metadata.json'))['versions'][0]['version'])")
case "$(uname -s)" in Linux) SYS=linux;; Darwin) SYS=macos;; *) SYS=windows;; esac
CPU=$(uname -m); [ "$CPU" = arm64 ] && CPU=aarch64
B=build/pkg; rm -rf build; mkdir -p $B/plugins/bin/$SYS-$CPU $B/plugins/icons $B/resources dist
cp plugin.json requirements.txt route_action.py window.py pipeline.py shrink.py board_export.py parts_export.py \
   apply_file.py apply_placement.py layout_dump.py route_board.py shrink_board.py rule_areas.py $B/plugins/
cp icons/route_24.png icons/route_48.png $B/plugins/icons/
cp icons/route_64.png $B/resources/icon.png
cp ../target/release/routeralg ../target/release/finish ../target/release/adjust ../target/release/place $B/plugins/bin/$SYS-$CPU/
cp metadata.json $B/
OUT="$HERE/dist/place-route-kicad-$VER-$SYS-$CPU.zip"; rm -f "$OUT"
(cd $B && /usr/bin/python3 - "$OUT" <<'PY'
import os, sys, zipfile
with zipfile.ZipFile(sys.argv[1], 'w', zipfile.ZIP_DEFLATED) as z:
    for root, _, files in os.walk('.'):
        for f in sorted(files):
            p = os.path.join(root, f)
            info = zipfile.ZipInfo.from_file(p, os.path.relpath(p, '.'))      # keeps the programs executable
            z.writestr(info, open(p, 'rb').read(), zipfile.ZIP_DEFLATED)
PY
)
rm -rf build
ls -la "$OUT"
