#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""Place a board's parts from the command line, with the same steps as the window's Place action.

Usage: python3 place_board.py board.kicad_pcb placed.kicad_pcb [size=WxH] [slide=0|1] [seed=0] [effort=3]
                                                                [tries=1] [work=DIR]

  size    the board size to place on, in mm (default: the relaxed size the window suggests)
  slide   1 = locked parts with connections may slide along their nearest edge (the window's tick box)
  seed    another seed gives another arrangement
  effort  the placer's annealing work (the window uses 3)
  tries   placements made; the best by the placer's own score is kept (the window makes 1)

The source board is only read. placed.kicad_pcb gets the new part positions, outline and zones; no tracks.
Exit code 0 if the parts were placed."""
import os, shutil, sys, tempfile, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pipeline, shrink


def main():
    if len(sys.argv) < 3: sys.exit(__doc__)
    board, out = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
    o = dict(size=None, slide=0, seed=0, effort=3.0, tries=1, work=None)
    for a in sys.argv[3:]:
        k, v = a.split('=', 1)
        if k not in o: sys.exit(f'unknown key {k}')
        o[k] = v if k in ('work', 'size') else (int(v) if k in ('slide', 'seed', 'tries') else float(v))
    os.environ['ROUTERALG_LOCK_SLIDE'] = '1' if o['slide'] else '0'      # read by parts_export.py
    t0 = time.time()
    run = pipeline.Run(o['work'] or tempfile.mkdtemp(prefix='routeralg_'),
                       say=lambda s, t, f=None: None if t.startswith('Round ') else print(f'[{time.time() - t0:6.0f}s] {t}', flush=True))
    if o['size']:
        w, h = (float(x) for x in o['size'].lower().split('x'))
    else:
        run.tool('Reading the parts', [pipeline.pcbnew_python(), os.path.join(os.path.dirname(os.path.abspath(__file__)), 'parts_export.py'),
                                       board, run.p('parts.json'), run.p('p000.json'), run.p('rules.json')], 'parts.log')
        import json
        p0 = json.load(open(run.p('p000.json')))
        w, h = shrink.start_size(run.p('parts.json'), p0['w'], p0['h'])
    print(f'placing on {w} x {h} mm', flush=True)
    best, every = shrink.place_sized(run, board, o['tries'], dict(quick=0, seed0=o['seed'], effort=o['effort']), (w, h), 'none')
    if not best:
        print('the parts did not fit: try a larger size=')
        sys.exit(1)
    shutil.copy(best['board'], out)
    pro = os.path.splitext(board)[0] + '.kicad_pro'
    if os.path.exists(pro): shutil.copy(pro, os.path.splitext(out)[0] + '.kicad_pro')
    print(f"placed at {best['meta']['size'][0]} x {best['meta']['size'][1]} mm: {out}  ({time.time() - t0:.0f} s, work folder {run.wd})")


if __name__ == '__main__':
    main()
