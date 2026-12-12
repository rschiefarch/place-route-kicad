# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""Move the parts of a board FILE to a placement and shrink its outline and zones to match (the plugin's
shrink loop; the open board in KiCad is changed by route_action.py from the file this writes).

Usage: python3 apply_placement.py board.kicad_pcb placement.json out.kicad_pcb

The placement's size may be smaller (or larger) than the board: the same margin is then cut off opposite sides, so every
corner of the outline and of every zone moves inwards by that margin (this keeps rounded corners whole).
Outlines made of lines, arcs and rectangles are handled. Tracks and vias are removed (the board is routed
again). A rule area that belongs to a part travels with it (rule_areas.py says which part); one that belongs
to no part stays where it is on the sheet. Runs under a Python that has KiCad's `pcbnew` module."""
import json, os, sys
import pcbnew
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rule_areas
from pcbnew import FromMM as M, ToMM as MM, VECTOR2I

src, placef, dst = sys.argv[1:4]
pl = json.load(open(placef))
b = pcbnew.LoadBoard(src)
ol = pcbnew.SHAPE_POLY_SET()
b.GetBoardPolygonOutlines(ol, False)
bb = ol.Outline(0).BBox()
OX, OY, W0, H0 = bb.GetX(), bb.GetY(), bb.GetWidth(), bb.GetHeight()
mx, my = (W0 - M(pl['w'])) // 2, (H0 - M(pl['h'])) // 2
# a placement for a larger board gives negative margins: every corner then moves outwards by the same rule
cx, cy = OX + W0 // 2, OY + H0 // 2
def inw(p):     # a point of the outline or of a zone moves inwards with its side of the board
    return VECTOR2I(p.x + (mx if p.x < cx else -mx), p.y + (my if p.y < cy else -my))

for t in list(b.GetTracks()): b.Delete(t)      # not Remove: see apply_file.py
if mx or my:
    for d in b.GetDrawings():
        if d.GetLayer() != pcbnew.Edge_Cuts or d.GetClass() != 'PCB_SHAPE': continue
        sh = d.GetShape()
        if sh == pcbnew.SHAPE_T_ARC:
            d.SetArcGeometry(inw(d.GetStart()), inw(d.GetArcMid()), inw(d.GetEnd()))
        elif sh in (pcbnew.SHAPE_T_SEGMENT, pcbnew.SHAPE_T_RECTANGLE):
            s, e = inw(d.GetStart()), inw(d.GetEnd()); d.SetStart(s); d.SetEnd(e)
        else:
            sys.exit('The outline has a shape other than lines, arcs and rectangles: shrinking is not supported for it yet.')
    for z in b.Zones():
        if z.GetIsRuleArea(): continue
        o = z.Outline()
        for k in range(o.OutlineCount()):
            ch = o.Outline(k)
            for i in range(ch.PointCount()): ch.SetPoint(i, inw(ch.CPoint(i)))
        z.UnFill(); z.SetNeedRefill(True)
        if hasattr(z, 'HatchBorder'): z.HatchBorder()
NX, NY = OX + mx, OY + my          # the new outline's top-left corner on the sheet
fps = {f.GetReference(): f for f in b.GetFootprints()}

# rule areas and the parts they travel with, as they stand before anything moves
tied = [(z, f.GetReference(), VECTOR2I(f.GetPosition()), f.GetOrientationDegrees()) for z, f in rule_areas.owners(b)[0]]
moved = 0
for p in pl['parts']:
    f = fps[p['ref']]
    pos = VECTOR2I(NX + M(p['x']), NY + M(p['y']))
    if f.GetPosition() != pos or round(f.GetOrientationDegrees() / 90) % 4 != p['rot']: moved += 1
    f.SetOrientationDegrees(90 * p['rot']); f.SetPosition(pos)
for z, ref, pos0, deg0 in tied:        # the same turn and shift as its part
    f = fps[ref]
    turn = (f.GetOrientationDegrees() - deg0) % 360
    if abs(turn) > 0.01: z.Rotate(pos0, pcbnew.EDA_ANGLE(turn, pcbnew.DEGREES_T))
    d = f.GetPosition() - pos0
    if d.x or d.y: z.Move(VECTOR2I(d.x, d.y))
    if hasattr(z, 'HatchBorder'): z.HatchBorder()
b.Save(dst)
print(f"{dst}: {pl['w']} x {pl['h']} mm, {moved} of {len(pl['parts'])} parts moved" + (f", {len(tied)} rule area(s) moved with their parts" if tied else ''))
