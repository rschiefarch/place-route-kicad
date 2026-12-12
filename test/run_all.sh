#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
# Run the placer's tests, then single, double and quad one after another, and print one line per board.
# usage: test/run_all.sh [quick|loop] [key=value ...]   (quick by default; see run.sh)
set -e
HERE="$(cd "$(dirname "$0")" && pwd)"; MODE="${1:-quick}"; [ $# -gt 0 ] && shift
echo "== placer tests"; (cd "$HERE/.." && cargo test --release 2>&1 | grep "test result" | head -n 1)
T0=$(date +%s)
for b in single double quad; do "$HERE/run.sh" $b "$MODE" "$@"; done
echo
echo "== summary ($MODE), $(( ($(date +%s) - T0) / 60 )) min in all"
for b in single double quad; do
  R=$(ls -d "$HERE"/results/$b-$MODE-* | tail -n 1)/report.txt
  printf '%-7s %s | %s | %s | %s\n' $b "$(grep -m1 '^Total time' "$R")" "$(grep -m1 '^Smallest perfect board' "$R" | sed 's/  */ /g')" \
    "$(grep -m1 '^Cycles ' "$R" | sed 's/  */ /g')" "$(grep -m1 '^Router rounds, all' "$R" | sed 's/  */ /g')"
done
