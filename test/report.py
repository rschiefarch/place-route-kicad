#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""Summarise a test run from its logs: total time, time by stage, a table of cycles, the result.

Usage: python3 report.py RESULT_DIR [REFERENCE_REPORT]

RESULT_DIR is a folder made by run.sh. Every run.log below it is read (the placing run and the routing loop
each write one; each line is "HH:MM:SS  Ns [stage] tag: message"). With REFERENCE_REPORT (a report.txt of an
earlier run, e.g. test/reference/single-quick.txt) the main figures are shown side by side with it.
Only reads; prints the report."""
import glob, json, os, platform, re, subprocess, sys

LINE = re.compile(r'^(\d\d):(\d\d):(\d\d)\s+\d+s \[(\w+)\] ([^:]+): (.*)$')


def read_lines(root):
    """All log lines of all run.log files under root, in time order, each (t_seconds, stage, tag, msg)."""
    out = []
    for f in sorted(glob.glob(os.path.join(root, '**', 'run.log'), recursive=True), key=os.path.getmtime):
        last, day = None, 0
        for ln in open(f, errors='replace'):
            m = LINE.match(ln.rstrip('\n'))
            if not m: continue
            t = int(m[1]) * 3600 + int(m[2]) * 60 + int(m[3])
            if last is not None and t + day < last - 3600: day += 86400       # past midnight
            last = t + day
            out.append((t + day, m[4], m[5].strip(), m[6]))
    out.sort(key=lambda x: x[0])
    return out


def fmt_t(s):
    s = int(round(s))
    return f'{s // 3600}:{s % 3600 // 60:02d}:{s % 60:02d}' if s >= 3600 else f'{s // 60}:{s % 60:02d}'


def cycles(lines):
    """One entry per routed cycle (a tag with [route] lines), in order."""
    cs, by = [], {}
    for i, (t, st, tag, msg) in enumerate(lines):
        c = by.get(tag)
        if st == 'route' and c is None:
            c = by[tag] = dict(tag=tag, t0=t, t1=t, size=None, rounds=None, conflict=None, routed=None, nets=None, route_s=None,
                               track=None, vias=None, open=None, fin=None, kind='route', result=None, n=None)
            cs.append(c)
        if c is None:
            m = re.match(r'([\d.]+) x ([\d.]+) mm, ', msg)
            if st == 'read' and m: by.setdefault('_size_' + tag, (float(m[1]), float(m[2])))
            continue
        nxt = lines[i + 1][0] if i + 1 < len(lines) else t
        c['t1'] = max(c['t1'], nxt)
        c['size'] = c['size'] or by.get('_size_' + tag)
        if m := re.match(r'Round (\d+): (\d+) nets still in conflict', msg): c['conflict'] = int(m[2])
        if m := re.match(r'negotiation: (\d+) rounds', msg): c['rounds'] = int(m[1])
        if m := re.match(r'routed (\d+) of (\d+) signal nets.*?([\d.]+)s$', msg):
            c['routed'], c['nets'], c['route_s'] = int(m[1]), int(m[2]), float(m[3])
        if m := re.match(r'in: \d+ mm of signal track in \d+ segments, \d+ vias, (\d+) net', msg): c['fin'] = int(m[1])
        if m := re.match(r'out: (\d+) mm of signal track in \d+ segments, (\d+) vias, (\d+) net', msg):
            c['track'], c['vias'], c['open'] = int(m[1]), int(m[2]), int(m[3])
        if m := re.match(r'Cycle (\d+) \((.*)\) at ([\d.]+) x ([\d.]+) mm: (.*)$', msg):
            c['n'], c['kind'], c['size'], c['result'] = int(m[1]), m[2], (float(m[3]), float(m[4])), m[5]
    return cs


def machine():
    cpu = platform.processor() or platform.machine()
    try:
        for ln in open('/proc/cpuinfo'):
            if ln.startswith('model name'): cpu = ln.split(':', 1)[1].strip(); break
    except OSError: pass
    try: mem = f", {os.sysconf('SC_PAGE_SIZE') * os.sysconf('SC_PHYS_PAGES') / 2**30:.0f} GB"
    except (ValueError, OSError, AttributeError): mem = ''
    return f'{cpu}, {os.cpu_count()} threads{mem}, {platform.system()} {platform.release()}'


def git_rev(here):
    try:
        r = subprocess.run(['git', '-C', here, 'describe', '--always', '--dirty', '--tags'], capture_output=True, text=True, timeout=10)
        return r.stdout.strip() or '-'
    except Exception: return '-'


def figures(text):
    """The main figures of a report (for the side-by-side comparison)."""
    f = {}
    for k, pat in (('total', r'^Total time\s+(\S+)'), ('final', r'^Smallest perfect board\s+([\d.]+ x [\d.]+) mm'),
                   ('cycles', r'^Cycles\s+(\d+)'), ('rounds', r'^Router rounds, all cycles\s+(\d+)'),
                   ('track', r'^Track on that board\s+(\d+) mm'), ('vias', r'^Vias on that board\s+(\d+)'),
                   ('hpwl', r'^Connection length after Place\s+(\d+) mm')):
        if m := re.search(pat, text, re.M): f[k] = m[1]
    return f


def main():
    if len(sys.argv) < 2: sys.exit(__doc__)
    root = os.path.abspath(sys.argv[1])
    lines = read_lines(root)
    if not lines: sys.exit(f'no run.log under {root}')
    info = {}
    try: info = json.load(open(os.path.join(root, 'info.json')))
    except (OSError, ValueError): pass
    out = []
    p = out.append
    t0, t1 = lines[0][0], lines[-1][0]
    p(f"Board        {info.get('board', '-')}  (mode {info.get('mode', '-')})")
    if m := next((re.match(r'([\d.]+) x ([\d.]+) mm, (\d+) layers, (\d+) pads, (\d+) nets to route, planes (.*), ground (.*)$', x[3])
                  for x in lines if x[1] == 'read' and re.match(r'[\d.]+ x [\d.]+ mm, \d+ layers', x[3])), None):
        p(f"             {info.get('parts', '?')} parts, {m[4]} pads, {m[5]} nets to route, {m[3]} copper layers, planes {m[6]}, ground {m[7]}")
        p(f"             start outline {m[1]} x {m[2]} mm")
    p(f"Machine      {machine()}")
    p(f"Code         {git_rev(os.path.dirname(os.path.abspath(__file__)))}, run {info.get('started', '-')}")
    p('')

    # time by stage: each line's interval to the next is put on that line's stage
    stage = {}
    for i, (t, st, tag, msg) in enumerate(lines[:-1]):
        stage[st] = stage.get(st, 0) + lines[i + 1][0] - t
    total = max(1, t1 - t0)
    p(f'Total time   {fmt_t(total)}')
    names = dict(read='read board', place='place / move parts', route='grid router', finish='finishing step', check='KiCad check')
    for st, s in sorted(stage.items(), key=lambda x: -x[1]):
        if s < 1: continue
        p(f'  {names.get(st, st):<20} {fmt_t(s):>8}  {100 * s / total:5.1f}%')
    p('')

    pl = [x for x in lines if x[1] == 'place']
    if m := next((re.search(r'test boards at ([\d.]+ x [\d.]+) mm', x[3]) for x in pl if 'test boards at' in x[3]), None):
        p(f'Place size                        {m[1]} mm')
    if m := next((re.search(r'connection length (\d+) mm', x[3]) for x in pl if 'connection length' in x[3]), None):
        p(f'Connection length after Place     {m[1]} mm')
    pt = [x[0] for x in pl if x[2].startswith('s') and x[2][1:].isdigit()]
    if pt: p(f'Placing took                      {fmt_t(max(pt) - min(pt) + 1)}')
    p('')

    cs = cycles(lines)
    hdr = f"{'#':>3}  {'kind':<44} {'size mm':>13} {'area':>7} {'rounds':>6} {'left':>5} {'routed':>9} {'fin':>4} {'track mm':>8} {'vias':>5}  {'time':>7}  result"
    p('Cycles  (left = nets still in conflict when the router stopped, routed = signal nets the router routed,')
    p('         fin = nets the finishing step had to close)')
    p(hdr)
    p('-' * len(hdr))
    for i, c in enumerate(cs):
        w, h = c['size'] or (0, 0)
        routed = f"{c['routed']}/{c['nets']}" if c['routed'] is not None else '-'
        res = c['result'] or ('routed' if c['open'] == 0 else f"{c['open']} open" if c['open'] is not None
                              else 'stopped before the end' if i == len(cs) - 1 else '-')
        p(f"{c['n'] or i + 1:>3}  {c['kind'][:44]:<44} {w:>6.1f} x{h:>6.1f} {w * h:>7.0f} {c['rounds'] if c['rounds'] is not None else '-':>6} "
          f"{c['conflict'] if c['conflict'] is not None else '-':>5} {routed:>9} {c['fin'] if c['fin'] is not None else '-':>4} {c['track'] if c['track'] is not None else '-':>8} "
          f"{c['vias'] if c['vias'] is not None else '-':>5}  {fmt_t(c['t1'] - c['t0']):>7}  {res[:60]}")
    p('')

    perfect = [c for c in cs if (c['result'] or '').startswith('perfect')]
    faulty = [c for c in cs if c['result'] and not c['result'].startswith('perfect')]
    pert = [c for c in cs if c['kind'].startswith('perturbation')]
    pushes = [c for c in cs if ' edge in by ' in c['kind']]
    p(f'Cycles                            {len(cs)}')
    p(f'  perfect                         {len(perfect)}')
    p(f'  with faults or given up         {len(faulty)}')
    p(f"  shrink steps                    {sum(1 for c in cs if c['kind'] == 'shrink step')}")
    p(f"  perturbations (cleared a size)  {len(pert)} ({sum(1 for c in pert if c in perfect)})")
    p(f"  edge pushes (perfect)           {len(pushes)} ({sum(1 for c in pushes if c in perfect)})")
    rounds = [c['rounds'] for c in cs if c['rounds'] is not None]
    if rounds:
        p(f'Router rounds, all cycles         {sum(rounds)}')
        p(f'  per cycle: mean / most          {sum(rounds) / len(rounds):.1f} / {max(rounds)}')
    rs = [c['route_s'] for c in cs if c['route_s']]
    if rs: p(f'Router time per cycle: mean       {sum(rs) / len(rs):.0f} s')
    if perfect:
        best = min(perfect, key=lambda c: c['size'][0] * c['size'][1])
        first = perfect[0]
        p(f"First perfect board               {first['size'][0]} x {first['size'][1]} mm (cycle {first['n']}, after {fmt_t(first['t1'] - t0)})")
        p(f"Smallest perfect board            {best['size'][0]} x {best['size'][1]} mm (cycle {best['n']}, after {fmt_t(best['t1'] - t0)})")
        a0 = first['size'][0] * first['size'][1]
        a1 = best['size'][0] * best['size'][1]
        if best is not first: p(f'  area                            {a1:.0f} mm2, {100 * (1 - a1 / a0):.0f}% less than the first perfect board')
        else: p(f'  area                            {a1:.0f} mm2')
        p(f"Track on that board               {best['track']} mm")
        p(f"Vias on that board                {best['vias']}")
    else:
        p('Smallest perfect board            none')
    if info.get('result'): p(f"Board file                        {info['result']}")
    p(f'Logs                              {root}')

    if len(sys.argv) > 2 and os.path.exists(sys.argv[2]):
        here, ref = figures('\n'.join(out)), figures(open(sys.argv[2]).read())
        p('')
        p(f'Compared with {os.path.relpath(sys.argv[2])}')
        for k, label in (('total', 'total time'), ('hpwl', 'connection length (mm)'), ('cycles', 'cycles'), ('rounds', 'router rounds'),
                         ('final', 'smallest perfect board (mm)'), ('track', 'track (mm)'), ('vias', 'vias')):
            p(f"  {label:<30} {here.get(k, '-'):>15}   reference {ref.get(k, '-'):>15}")
    print('\n'.join(out))


if __name__ == '__main__':
    main()
