# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""Put a routing result into a board FILE (the plugin uses this for the routed copy that KiCad checks, and
route_board.py for its output). The live board in the editor is changed by route_action.py instead.

Usage: python3 apply_file.py board.kicad_pcb result.json meta.json out.kicad_pcb [replace=1] [stitch=1]

replace=1 removes the tracks and vias already on the board first. The board's own zones are filled again.
Ground vias that end up joining nothing (no track, and inside ground copper on fewer than two layers) are
removed, as ../apply.py does. Runs under a Python that has KiCad's `pcbnew` module."""
import json, os, sys
import pcbnew
from pcbnew import FromMM as M, VECTOR2I

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pipeline

src, resf, metaf, dst = sys.argv[1:5]
opt = dict(replace=1, stitch=1)
for a in sys.argv[5:]:
    k, v = a.split('=', 1); opt[k] = int(v)
meta = json.load(open(metaf))
b = pcbnew.LoadBoard(src)
if opt['replace']:
    # Delete, not Remove: Remove hands the items to Python, and when it frees removed arcs KiCad 10.0.8's module
    # loses its types (zones then come back as bare objects and the script crashes)
    for t in list(b.GetTracks()): b.Delete(t)
NL = meta['layers']
LID = [pcbnew.F_Cu] + [getattr(pcbnew, f'In{i}_Cu') for i in range(1, NL - 1)] + [pcbnew.B_Cu]
V = lambda q: VECTOR2I(M(q[0]), M(q[1]))
nets = {}
def net(name):
    if name not in nets: nets[name] = b.FindNet(name)
    return nets[name]
n = dict(track=0, arc=0, via=0)
for it in pipeline.items(resf, meta, stitch=bool(opt['stitch'])):
    if it['kind'] == 'via':
        t = pcbnew.PCB_VIA(b); t.SetPosition(V(it['a'])); t.SetWidth(M(it['d'])); t.SetDrill(M(it['drill']))
    else:
        t = pcbnew.PCB_ARC(b) if it['kind'] == 'arc' else pcbnew.PCB_TRACK(b)
        t.SetStart(V(it['a'])); t.SetEnd(V(it['b']))
        if it['kind'] == 'arc': t.SetMid(V(it['mid']))
        t.SetWidth(M(it['w'])); t.SetLayer(LID[it['layer']])
    t.SetNet(net(it['net'])); b.Add(t); n[it['kind']] += 1
filler = pcbnew.ZONE_FILLER(b)
zones = [z for z in b.Zones() if not z.GetIsRuleArea()]
if zones: filler.Fill(b.Zones())
removed = 0
gone = []
if meta.get('ground_special'):
    gcode = b.FindNet(meta['ground']).GetNetCode()
    for _ in range(3):
        gz = [z for z in zones if z.GetNetCode() == gcode]
        ends = set()
        for t in b.GetTracks():
            if t.GetClass() != 'PCB_VIA' and t.GetNetCode() == gcode:
                ends.add((t.GetStart().x, t.GetStart().y)); ends.add((t.GetEnd().x, t.GetEnd().y))
        def layers_with_copper(v):
            return sum(1 for z in gz for lid in LID if z.GetLayerSet().Contains(lid) and z.GetFilledPolysList(lid).Contains(v.GetPosition()))
        dead = [v for v in b.GetTracks() if v.GetClass() == 'PCB_VIA' and v.GetNetCode() == gcode
                and (v.GetPosition().x, v.GetPosition().y) not in ends and layers_with_copper(v) < 2]
        if not dead: break
        for v in dead:
            gone.append([round(pcbnew.ToMM(v.GetPosition().x), 6), round(pcbnew.ToMM(v.GetPosition().y), 6)]); b.Delete(v)
        removed += len(dead)
        filler.Fill(b.Zones())
b.Save(dst)
json.dump(gone, open(os.path.join(os.path.dirname(os.path.abspath(dst)), 'removed_vias.json'), 'w'))
print(f"{dst}: {n['track']} track pieces, {n['arc']} arcs, {n['via']} vias" + (f', {removed} ground vias that joined nothing removed' if removed else ''))
