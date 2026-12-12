#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""Route a placed KiCad board from the command line, with the same steps as the plugin's "Route board" button.

Usage: python3 route_board.py board.kicad_pcb routed.kicad_pcb [work=DIR] [max_it=60] [arcs=1.0] [finish=1]
                                                               [ground=NETNAME] [grid=0.1] [stitch=1]

The source board is only read. Rules come from the board and its project file (see board_export.py).
Ends with KiCad's rule check on the routed board; exit code 0 only if nothing is unconnected."""
import os, sys, tempfile, time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pipeline


def main():
    if len(sys.argv) < 3: sys.exit(__doc__)
    board, out = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
    o = dict(work=None, max_it=60, arcs=1.0, finish=1, ground=None, grid=0.1, stitch=1)
    for a in sys.argv[3:]:
        k, v = a.split('=', 1)
        if k not in o: sys.exit(f'unknown key {k}')
        o[k] = v if k in ('work', 'ground') else float(v)
    t0 = time.time()
    run = pipeline.Run(o['work'] or tempfile.mkdtemp(prefix='routeralg_'))
    meta = run.export(board, dict(grid=o['grid'], ground=o['ground']))
    for w in meta['warnings']: print('note:', w)
    run.route(max_it=int(o['max_it']))
    if o['finish']: run.finish(arcs=o['arcs'])
    res = run.check(board, stitch=bool(o['stitch']), keep=out)
    print(pipeline.summary_line(res))
    print(pipeline.assess(run.stats, res))
    print(f'{out}  ({time.time() - t0:.0f} s, work folder {run.wd})')
    sys.exit(0 if res.get('unconnected') == 0 else 1)


if __name__ == '__main__':
    main()
