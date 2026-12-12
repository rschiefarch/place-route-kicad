# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""Write the parts of ANY placed board for the Rust placer, with its present placement and plain rules
(the plugin's shrink loop; ../place_export.py is the ESP HAT's own version).

Usage: python3 parts_export.py board.kicad_pcb parts.json placement.json rules.json

parts.json: every footprint in each of its four rotations (courtyard box and pads, as KiCad computes them).
placement.json: where the parts are now, measured from the outline's top-left corner, with the board size.
rules.json: no edge parts or groups yet; nets with a plane are left out of the wire-length score.
Parts the placer must not move:
  - a locked footprint (KiCad's padlock) keeps its distance from its nearest corner (so it stays exactly
    where it is while the board keeps its size, and travels with that corner when the size changes);
  - a footprint with a field `Place` = corner (its nearest corner), corner-top-left, corner-top-right,
    corner-bottom-left or corner-bottom-right keeps its distance from that corner as the board shrinks.
Parts the placer may only slide along an edge (they keep their distance from that edge and their rotation):
  - a footprint with a field `Place` = edge (its nearest edge), edge-top, edge-bottom, edge-left or edge-right;
  - with ROUTERALG_LOCK_SLIDE=1 in the environment (the window's tick box), every locked footprint that has
    connections (a connector); locked footprints without connections (mounting holes) stay with their corner.
Only reads the board. Runs under a Python that has KiCad's `pcbnew` module."""
import json, os, sys
import pcbnew
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rule_areas
from pcbnew import ToMM as MM, VECTOR2I

src, partsf, placef, rulesf = sys.argv[1:5]
# The clear lane in front of fine-pitch pin rows (rule "escape"; depth = base + used_room x the share of the row's
# pins that are in use, at most max). A fifth argument "place" gives the deep lane of the first placement:
# capacitors and all other parts stand well back from the pins at first. The shrink loop reads the board
# without it and gets the shallower lane, so parts may close in as the board shrinks and routes prove the room.
DEEP = len(sys.argv) > 5 and sys.argv[5] == 'place'
ESCAPE = dict(base=0.8 if DEEP else 0.6, used_room=2.4 if DEEP else 1.8, max=3.2 if DEEP else 2.4, min_pins=6, max_pitch=1.0)
b = pcbnew.LoadBoard(src)
ol = pcbnew.SHAPE_POLY_SET()
if not b.GetBoardPolygonOutlines(ol, False) or ol.OutlineCount() == 0: sys.exit('The board has no closed outline on Edge.Cuts.')
bb = ol.Outline(0).BBox()
OX, OY, W, H = MM(bb.GetX()), MM(bb.GetY()), MM(bb.GetWidth()), MM(bb.GetHeight())
warn = []
parts, place, seen, pinned = [], [], set(), []
nears = []                                   # (part, the part its Colocate field names)
# Rule areas that belong to a part (rule_areas.py: a fiducial's clear area, a keep-out round a module).
# apply_placement.py moves such an area with its part, so here the part's courtyard is widened to cover it
# and the placer keeps other parts out of it.
own_areas = {}
tied, loose = rule_areas.owners(b)
for z, f in tied: own_areas.setdefault(f.GetReference(), []).append(z)
for fp in b.GetFootprints():
    ref = fp.GetReference()
    if ref in seen: sys.exit(f'Two parts are called {ref}: every part needs its own reference.')
    seen.add(ref)
    pos0, deg0 = fp.GetPosition(), fp.GetOrientationDegrees()
    rot0 = round(deg0 / 90) % 4
    if abs(deg0 - 90 * round(deg0 / 90)) > 0.01: warn.append(f'{ref} is turned {deg0:g} degrees: only quarter turns are kept')
    if fp.GetLayer() != pcbnew.F_Cu: warn.append(f'{ref} is on the back: the placer treats both sides as one')
    x0, y0 = MM(pos0.x) - OX, MM(pos0.y) - OY
    tht = any(p.GetAttribute() == pcbnew.PAD_ATTRIB_PTH for p in fp.Pads())
    rots = []
    for k in range(4):
        fp.SetOrientationDegrees(90 * k); fp.SetPosition(VECTOR2I(0, 0))
        if hasattr(fp, 'BuildCourtyardCaches'): fp.BuildCourtyardCaches()
        cy = fp.GetCourtyard(fp.GetLayer() == pcbnew.F_Cu and pcbnew.F_CrtYd or pcbnew.B_CrtYd)
        box = cy.BBox() if cy.OutlineCount() else fp.GetBoundingBox(False)
        L, T, R, B_ = box.GetLeft(), box.GetTop(), box.GetRight(), box.GetBottom()
        for z in own_areas.get(ref, []):          # the part's own rule areas, turned and shifted as the part is here
            ps = pcbnew.SHAPE_POLY_SET(z.Outline())
            ps.Rotate(pcbnew.EDA_ANGLE(90 * k - deg0, pcbnew.DEGREES_T), pos0)
            ps.Move(VECTOR2I(-pos0.x, -pos0.y))
            zb = ps.BBox()
            L, T, R, B_ = min(L, zb.GetLeft()), min(T, zb.GetTop()), max(R, zb.GetRight()), max(B_, zb.GetBottom())
        pads = []
        for p in fp.Pads():
            pb = p.GetBoundingBox()
            pads.append([p.GetNetname(), round(MM(p.GetPosition().x), 4), round(MM(p.GetPosition().y), 4),
                         round(MM(pb.GetWidth()) / 2, 4), round(MM(pb.GetHeight()) / 2, 4)])
        rots.append(dict(cy=[round(MM(v), 4) for v in (L, T, R, B_)], pads=pads))
    fp.SetOrientationDegrees(deg0); fp.SetPosition(pos0)
    part = dict(ref=ref, x=round(x0, 4), y=round(y0, 4), rot=rot0, tht=tht, rots=rots)
    # the middle of the part's area, for "its nearest corner": the anchor is pin 1, which on a long part by an
    # edge can lie in another half of the board than the part itself (J21 on the test board, 2026-12-11)
    cyc = rots[rot0 % 4]['cy']; mx, my = x0 + (cyc[0] + cyc[2]) / 2, y0 + (cyc[1] + cyc[3]) / 2
    label = ''
    for fld in fp.GetFields():
        if fld.GetName().strip().lower() == 'place': label = fld.GetText().strip().lower()
        # Colocate = U3: this part is placed beside that part (see place.rs, "near"), e.g. a bypass capacitor by its chip
        if fld.GetName().strip().lower() == 'colocate' and fld.GetText().strip(): part['near'] = fld.GetText().strip(); nears.append((ref, part['near']))
    if label.startswith('corner'):
        v = 'b' if 'bottom' in label else 't' if 'top' in label else ('b' if my > H / 2 else 't')
        h_ = 'r' if 'right' in label else 'l' if 'left' in label else ('r' if mx > W / 2 else 'l')
        part['corner'] = v + h_; pinned.append(f'{ref} (corner)')
    elif label.startswith('edge') or (not label and fp.IsLocked() and os.environ.get('ROUTERALG_LOCK_SLIDE') == '1'
                                      and any(p.GetNetname() for p in fp.Pads())):
        # the nearest edge: by the gap between the part's area and each edge
        gaps = dict(l=x0 + cyc[0], r=W - (x0 + cyc[2]), t=y0 + cyc[1], b=H - (y0 + cyc[3]))
        e = next((k for k, n in (('t', 'top'), ('b', 'bottom'), ('l', 'left'), ('r', 'right')) if n in label), None)
        part['edge'] = e or min(gaps, key=gaps.get); pinned.append(f"{ref} (slides along the {dict(l='left', r='right', t='top', b='bottom')[part['edge']]} edge)")
    elif label: warn.append(f'{ref}: Place = {label} is not understood (corner... and edge... labels are)')
    if 'corner' not in part and 'edge' not in part and fp.IsLocked():
        # A locked part keeps its distance from its nearest corner (agreed with the owner: on a board that
        # changes size a locked part has to be relative to a corner). On a board that keeps its size this is
        # the same as staying exactly where it is.
        part['corner'] = ('b' if my > H / 2 else 't') + ('r' if mx > W / 2 else 'l'); pinned.append(f'{ref} (locked)')
    parts.append(part)
    place.append(dict(ref=ref, x=round(x0, 4), y=round(y0, 4), rot=rot0))
parts.sort(key=lambda p: p['ref']); place.sort(key=lambda p: p['ref'])

NL = b.GetCopperLayerCount()
inner = [getattr(pcbnew, f'In{i}_Cu') for i in range(1, NL - 1)]
plane_nets = sorted({z.GetNetname() for z in b.Zones() if not z.GetIsRuleArea() and z.GetNetname()
                     and any(z.GetLayerSet().Contains(l) for l in inner)})
if own_areas: warn.append(f"{sum(len(v) for v in own_areas.values())} rule area(s) travel with their parts ({', '.join(sorted(own_areas))})")
if loose: warn.append(f'{loose} rule area(s) with no part in them stay where they are when the board shrinks, and parts are not kept out of them')
edge = max(0.5, MM(b.GetDesignSettings().m_CopperEdgeClearance))
refs = {p['ref']: p for p in parts}
for r, chip in nears:
    # a wrong reference stops the run: going on would place the part somewhere else without a word
    if chip not in refs or chip == r: sys.exit(f'{r} has the field Colocate = {chip}, but the board has no other part called {chip}. Correct or clear the field.')
json.dump(dict(parts=parts, field=[], w=round(W, 4), h=round(H, 4)), open(partsf, 'w'))
json.dump(dict(w=round(W, 4), h=round(H, 4), parts=place), open(placef, 'w'))
# Placer rules. crowding_weight 3 (the placer's own default of 30 pushes connected parts far apart on a roomy
# board), decoupling capacitors tied to supply pins, a cost on connections that leave a fine-pitch pin row on
# the wrong side and on connections that cross (see docs/ASSUMPTIONS.md, "Place: where parts go").
json.dump(dict(edge_units=[], groups=[], not_under_body=[], iso_margin=1.0, edge=edge, hole_keep=0.0, rudy_cap=3.0,
               crowding_weight=3.0, decouple=True, side=1.0, crossing_weight=3.0, crossing_short=10.0, bring_home=True,
               escape=ESCAPE, plane_nets=plane_nets),
          open(rulesf, 'w'), indent=1)
if any('near' in p for p in parts): print('placed beside the part they name: ' + ', '.join(f"{p['ref']} by {p['near']}" for p in parts if 'near' in p))
print(f'{len(parts)} parts on {W:.1f} x {H:.1f} mm' + (f'; not moved: {", ".join(pinned)}' if pinned else ''))
for w_ in warn[:8]: print('note:', w_)
