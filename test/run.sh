#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
# Run one test board through the plugin's own steps, without KiCad's window, and print a report.
#
# usage: test/run.sh BOARD [quick|loop] [key=value ...]
#   BOARD   single, double or quad (test/boards/), or the path of any .kicad_pcb with its .kicad_pro beside it
#   quick   (default) Place, then route at that size; faults are perturbed until the size is perfect or given up
#   loop    Place, then the full shrink loop (shrink=both) until no smaller size routes: this takes long
#   key=value  passed on to the loop (plugin/shrink_board.py), e.g. rounds=80 step=0.95 shrink=x
#   PLACE_ARGS="seed=1 slide=1"  passed on to Place (plugin/place_board.py)
#
# Results go to test/results/BOARD-MODE-YYYYmmdd-HHMMSS/: placed.kicad_pcb, routed.kicad_pcb (the smallest
# perfect board), the work folders with every log, and report.txt. The report is compared with
# test/reference/BOARD-MODE.txt when there is one. Builds the Rust programs first (cargo build --release).
set -e
HERE="$(cd "$(dirname "$0")" && pwd)"; ROOT="$HERE/.."
B="${1:?usage: test/run.sh BOARD [quick|loop] [key=value ...]}"; MODE="${2:-quick}"; shift; [ $# -gt 0 ] && shift
case "$MODE" in quick) SHRINK=shrink=none;; loop) SHRINK=shrink=both;; *) echo "mode must be quick or loop"; exit 2;; esac
if [ -f "$B" ]; then BOARD="$(cd "$(dirname "$B")" && pwd)/$(basename "$B")"; NAME=$(basename "$B" .kicad_pcb)
else BOARD="$HERE/boards/$B/$B.kicad_pcb"; NAME="$B"; fi
[ -f "$BOARD" ] || { echo "no board $BOARD"; exit 2; }
PY=${PYTHON:-python3}
OUT="$HERE/results/$NAME-$MODE-$(date +%Y%m%d-%H%M%S)"; mkdir -p "$OUT"
echo "== building the programs"; (cd "$ROOT" && cargo build --release 2>&1 | tail -n 1)
PARTS=$(grep -c '^\s*(footprint ' "$BOARD" || true)
printf '{"board": "%s", "mode": "%s", "parts": %s, "started": "%s"}\n' "$NAME" "$MODE" "$PARTS" "$(date '+%Y-%m-%d %H:%M')" > "$OUT/info.json"
echo "== $NAME, $MODE: results in $OUT"
echo "== Place"
$PY "$ROOT/plugin/place_board.py" "$BOARD" "$OUT/placed.kicad_pcb" work="$OUT/place" $PLACE_ARGS 2>&1 | grep -v 'Debug:' | tee "$OUT/place.txt"
echo "== Route ($SHRINK)"
set +e
$PY "$ROOT/plugin/shrink_board.py" "$OUT/placed.kicad_pcb" "$OUT/routed.kicad_pcb" work="$OUT/route" $SHRINK "$@" 2>&1 | grep -v 'Debug:' | tee "$OUT/route.txt"
set -e
[ -f "$OUT/routed.kicad_pcb" ] && $PY - "$OUT/info.json" "$OUT/routed.kicad_pcb" <<'PY'
import json, sys
d = json.load(open(sys.argv[1])); d['result'] = sys.argv[2]; json.dump(d, open(sys.argv[1], 'w'))
PY
echo
REF="$HERE/reference/$NAME-$MODE.txt"
$PY "$HERE/report.py" "$OUT" "$REF" | tee "$OUT/report.txt"
