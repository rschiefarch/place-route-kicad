#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""Check the vias of a routed board against its track widths: where a wide track changes layer there must be
enough vias in parallel to carry what the track carries.

Usage: /usr/bin/python3 via_groups.py routed.kicad_pcb

Needed per layer change: track width x copper thickness / (pi x via hole x plating), rounded up, 8 at most
(the router's rule). Copper thickness comes from the board's stackup (0.035 mm if it has none), plating from
the board's settings. Vias of one net that touch or overlap count as one group. Ground and nets with a
plane are left out: their vias go to a pour. Exit code 0 only if no group is too small."""
import collections, json, math, os, re, sys
import pcbnew
from pcbnew import ToMM as MM

src = sys.argv[1]
b = pcbnew.LoadBoard(src)
ds = b.GetDesignSettings()
cu = [float(x) for x in re.findall(r'\(layer\s+"[^"]+\.Cu"\s+\(type\s+"copper"\)\s+\(thickness\s+([0-9.]+)\)', open(src, encoding='utf-8').read())]
CU = max(cu) if cu else 0.035
PLATING = MM(ds.GetHolePlatingThickness()) or 0.02
pro = json.load(open(os.path.splitext(src)[0] + '.kicad_pro'))
classes = {c['name']: c for c in pro.get('net_settings', {}).get('classes', [])}
zoned = {z.GetNetname() for z in b.Zones()}

vias = collections.defaultdict(list)
for t in b.GetTracks():
    if t.GetClass() == 'PCB_VIA':
        vias[t.GetNetname()].append((MM(t.GetPosition().x), MM(t.GetPosition().y), MM(t.GetWidth(pcbnew.F_Cu)), MM(t.GetDrillValue())))

rows, bad = collections.Counter(), 0
for net, vs in sorted(vias.items()):
    if net in zoned: continue
    cname = b.FindNet(net).GetNetClassName()
    w = float(classes.get(cname, {}).get('track_width') or classes['Default']['track_width'])
    # groups: vias whose pads touch
    left, groups = list(vs), []
    while left:
        g = [left.pop()]
        k = 0
        while k < len(g):
            near = [v for v in left if math.hypot(v[0] - g[k][0], v[1] - g[k][1]) <= (v[2] + g[k][2]) / 2 + 0.3]
            for v in near: left.remove(v)
            g += near; k += 1
        groups.append(g)
    for g in groups:
        need = min(8, max(1, math.ceil(w * CU / (math.pi * g[0][3] * PLATING) - 1e-6)))
        ok = len(g) >= need
        rows[(cname, w, g[0][2], g[0][3], need, len(g), ok)] += 1
        if not ok:
            bad += 1
            print(f'  TOO FEW: {net} at ({g[0][0]:.2f}, {g[0][1]:.2f}): {len(g)} of {need} vias')
print(f'copper {CU * 1000:g} um, plating {PLATING * 1000:g} um')
print(f"{'class':<12}{'track':>7}{'via':>11}{'needed':>8}{'found':>7}{'groups':>8}")
for (c, w, d, h, need, n, ok), k in sorted(rows.items()):
    print(f"{c:<12}{w:>7g}{f'{d:g}/{h:g}':>11}{need:>8}{n:>7}{k:>8}{'' if ok else '   TOO FEW'}")
print('via groups: all large enough' if not bad else f'via groups: {bad} too small')
sys.exit(1 if bad else 0)
