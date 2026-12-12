#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""Place-and-route loop from the command line: route, perturb on faults, shrink while allowed.

Usage: python3 shrink_board.py board.kicad_pcb out.kicad_pcb [shrink=both|x|y|none] [step=0.97] [work=DIR]
                               [rounds=60] [arcs=1.0] [patience=3] [far=6] [max_cycles=200] [guide=0|1]

The source board is only read. out.kicad_pcb is the smallest perfect board found (written after every
perfect cycle, so stopping the run keeps the last one). Exit code 0 if at least one perfect board was found."""
import os, shutil, sys, tempfile, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pipeline, shrink


def main():
    if len(sys.argv) < 3: sys.exit(__doc__)
    board, out = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
    o = dict(shrink='both', step=0.97, work=None, rounds=60, arcs=1.0, patience=3, far=6, max_cycles=200, guide=0)
    for a in sys.argv[3:]:
        k, v = a.split('=', 1)
        if k not in o: sys.exit(f'unknown key {k}')
        o[k] = v if k in ('work', 'shrink') else (int(v) if k in ('rounds', 'patience', 'far', 'max_cycles', 'guide') else float(v))
    t0 = time.time()
    run = pipeline.Run(o.pop('work') or tempfile.mkdtemp(prefix='routeralg_'),
                       say=lambda s, t, f=None: None if t.startswith('Round ') else print(f'[{time.time() - t0:6.0f}s] {t}', flush=True))
    def perfect(loop, a):
        shutil.copy(a['routed'], out)
        pro = os.path.splitext(a['routed'])[0] + '.kicad_pro'
        if os.path.exists(pro): shutil.copy(pro, os.path.splitext(out)[0] + '.kicad_pro')
        print(f"== perfect at {a['meta']['size'][0]} x {a['meta']['size'][1]} mm (cycle {a['cycle']}): {pipeline.assess(a['stats'], a['res'])}", flush=True)
    loop = shrink.Loop(run, o, on_perfect=perfect)
    best, why = loop.go(board)
    print(why)
    for c, w, h, f, what in loop.history: print(f'  cycle {c}: {w} x {h} mm, {f} fault(s), {what}')
    print(f'{time.time() - t0:.0f} s, work folder {loop.root}')
    sys.exit(0 if best else 1)


if __name__ == '__main__':
    main()
