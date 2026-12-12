# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""Write where everything that the shrink loop moves is on a board FILE: footprints, outline shapes and zone
outlines, each under its KiCad id, in nanometres. route_action.py uses this to bring the open board in KiCad
to the same layout (the ids are the same in the open board and in the copies the loop works on).

Usage: python3 layout_dump.py board.kicad_pcb layout.json      (a Python that has KiCad's `pcbnew` module)"""
import json, sys
import pcbnew

b = pcbnew.LoadBoard(sys.argv[1])
P = lambda v: [v.x, v.y]
out = dict(fps={}, shapes={}, zones={})
for f in b.GetFootprints():
    out['fps'][f.m_Uuid.AsString()] = dict(ref=f.GetReference(), pos=P(f.GetPosition()), deg=f.GetOrientationDegrees())
for d in b.GetDrawings():
    if d.GetLayer() != pcbnew.Edge_Cuts or d.GetClass() != 'PCB_SHAPE': continue
    sh = d.GetShape()
    e = dict(start=P(d.GetStart()), end=P(d.GetEnd()))
    if sh == pcbnew.SHAPE_T_ARC: e.update(kind='arc', mid=P(d.GetArcMid()))
    elif sh == pcbnew.SHAPE_T_SEGMENT: e.update(kind='segment')
    elif sh == pcbnew.SHAPE_T_RECTANGLE: e.update(kind='rect')
    else: continue
    out['shapes'][d.m_Uuid.AsString()] = e
for z in b.Zones():      # rule areas too: the ones tied to a part travel with it (rule_areas.py)
    o = z.Outline()
    out['zones'][z.m_Uuid.AsString()] = [[P(o.Outline(k).CPoint(i)) for i in range(o.Outline(k).PointCount())] for k in range(o.OutlineCount())]
json.dump(out, open(sys.argv[2], 'w'))
print(f"{len(out['fps'])} footprints, {len(out['shapes'])} outline shapes, {len(out['zones'])} zones")
