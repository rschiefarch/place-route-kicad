# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""Write a routing problem for the Rust router from ANY placed KiCad board (the plugin's export step).

Usage: python3 board_export.py board.kicad_pcb problem.json meta.json [options.json]

Unlike ../export.py (which knows the ESP HAT's net names and takes its rules from the command line), this
reads everything from the board and its project file:
  - track width per net and via size from the net classes (.kicad_pro), clearance from the Default class,
    edge and hole clearance and the smallest track width from the board's design rules;
  - a net with a copper zone on an inner layer that covers most of the board is a plane on that layer;
  - the ground net is the one named in the options, else GND, else a net named like ground with a zone.
    The router treats it specially (a via beside each surface pad, stitching vias) only if the board has a
    ground zone; otherwise it is routed like any other net.
The router works from (0, 0), so everything is shifted by the outline's top-left corner; the shift, the
real net names and what was found go to meta.json for the apply step.

Runs under a Python that has KiCad's `pcbnew` module (on Linux /usr/bin/python3). It only reads the board."""
import json, os, re, sys
import pcbnew
from pcbnew import ToMM as MM

src, dst, metaf = sys.argv[1:4]
opt = dict(grid=0.1, ground=None, plane_cover=0.6, neck=None, via_d=None, via_drill=None)   # via_d / via_drill: mm, in place of the Default net class's via
if len(sys.argv) > 4: opt.update({k: v for k, v in json.load(open(sys.argv[4])).items() if k in opt})
warn = []

b = pcbnew.LoadBoard(src)
ds = b.GetDesignSettings()
ERR = pcbnew.FromMM(0.005)

# ---------- outline, shifted to (0, 0) ----------
ol = pcbnew.SHAPE_POLY_SET()
if not b.GetBoardPolygonOutlines(ol, False) or ol.OutlineCount() == 0:
    sys.exit('The board has no closed outline on Edge.Cuts.')
if ol.OutlineCount() > 1: warn.append(f'{ol.OutlineCount()} separate outlines: only the first is routed')
if ol.HoleCount(0) > 0: warn.append(f'{ol.HoleCount(0)} cut-outs inside the outline are not kept clear')
bb = ol.Outline(0).BBox()
OX, OY = MM(bb.GetX()), MM(bb.GetY())
BW, BH = MM(bb.GetWidth()), MM(bb.GetHeight())

def pts(chain):
    return [[round(MM(chain.CPoint(i).x) - OX, 4), round(MM(chain.CPoint(i).y) - OY, 4)] for i in range(chain.PointCount())]
outline = pts(ol.Outline(0))

NL = b.GetCopperLayerCount()
LID = [pcbnew.F_Cu] + [getattr(pcbnew, f'In{i}_Cu') for i in range(1, NL - 1)] + [pcbnew.B_Cu]
LAYERS = tuple(enumerate(LID))

# ---------- rules: net classes from the project file ----------
pro = {}
prof = os.path.splitext(src)[0] + '.kicad_pro'
if os.path.exists(prof): pro = json.load(open(prof))
else: warn.append('no project file beside the board: KiCad default rules used')
classes = {c['name']: c for c in pro.get('net_settings', {}).get('classes', [])}
dflt = classes.get('Default', {})
def cval(cname, key, fallback):
    v = classes.get(cname, {}).get(key)
    if v is None: v = dflt.get(key)
    return float(v) if v else fallback
CLR = max(cval('Default', 'clearance', 0.2), MM(ds.m_MinClearance))
TRACK = cval('Default', 'track_width', 0.2)
VIA_D, VIA_DRILL = cval('Default', 'via_diameter', 0.6), cval('Default', 'via_drill', 0.3)
if opt['via_d']:
    # a via size chosen in the plugin: used for every via the router makes, in place of the net class's
    VIA_D = float(opt['via_d']); VIA_DRILL = float(opt['via_drill'] or round(VIA_D / 2, 2))
    if VIA_DRILL >= VIA_D: raise SystemExit(f'via hole {VIA_DRILL} mm is not smaller than the via pad {VIA_D} mm')
    if MM(ds.m_ViasMinSize) > VIA_D + 1e-9: warn.append(f"the chosen via pad {VIA_D} mm is below the board's smallest allowed via ({MM(ds.m_ViasMinSize):g} mm): KiCad's check will report every via")
    if MM(ds.m_MinThroughDrill) > VIA_DRILL + 1e-9: warn.append(f"the chosen via hole {VIA_DRILL} mm is below the board's smallest allowed hole ({MM(ds.m_MinThroughDrill):g} mm): KiCad's check will report every via")
if opt['via_d']: warn.append(f'via size given on the command line: {VIA_D}/{VIA_DRILL} mm for every via (the net classes\' via sizes are not used)')
def class_via(cname):
    """A net class's via (pad, hole): its own, else the Default class's; the command line's choice goes before both."""
    if opt['via_d']: return VIA_D, VIA_DRILL
    d, h = cval(cname, 'via_diameter', VIA_D), cval(cname, 'via_drill', VIA_DRILL)
    if h >= d: raise SystemExit(f'net class {cname}: via hole {h} mm is not smaller than the via pad {d} mm')
    return d, h
# Copper thickness from the board's stackup (Board Setup > Physical Stackup), plating from the board's
# settings: they set how many vias a wide track needs where it changes layer. The thickest copper layer
# counts, so the number is never too low. No stackup in the file: KiCad's own 0.035 mm.
cu_all = [float(x) for x in re.findall(r'\(layer\s+"[^"]+\.Cu"\s+\(type\s+"copper"\)\s+\(thickness\s+([0-9.]+)\)', open(src, encoding='utf-8').read())]
CU = max(cu_all) if cu_all else 0.035
PLATING = MM(ds.GetHolePlatingThickness()) or 0.02
MINW = MM(ds.m_TrackMinWidth) or TRACK
EDGE = MM(ds.m_CopperEdgeClearance)

# ---------- zones: planes and ground pours ----------
zone_layers = {}            # net name -> {layer index: share of the board's box the zone's box covers}
keepouts = []
for z in b.Zones():
    layers = [l for l, lid in LAYERS if z.GetLayerSet().Contains(lid)]
    if z.GetIsRuleArea():
        if z.GetDoNotAllowTracks() and z.Outline().OutlineCount():
            for k in range(z.Outline().OutlineCount()):
                keepouts.append(dict(name=z.GetZoneName(), layers=layers, no_vias=bool(z.GetDoNotAllowVias()),
                                     poly=pts(z.Outline().Outline(k))))
        continue
    name = z.GetNetname()
    if not name: continue
    zb = z.GetBoundingBox()
    share = (MM(zb.GetWidth()) * MM(zb.GetHeight())) / max(BW * BH, 1e-9)
    for l in layers:
        d = zone_layers.setdefault(name, {}); d[l] = max(d.get(l, 0), share)

planes = {}
for name, d in zone_layers.items():
    inner = [(s, l) for l, s in d.items() if 0 < l < NL - 1 and s >= opt['plane_cover']]
    if inner: planes[name] = max(inner)[1]
taken = {}
for name, l in list(planes.items()):          # one net per plane layer: the bigger zone wins
    if l in taken:
        loser = name if zone_layers[name][l] < zone_layers[taken[l]][l] else taken[l]
        warn.append(f'two plane zones on inner layer {l}: {loser} is routed with tracks'); del planes[loser]
        if loser != name: taken[l] = name
    else: taken[l] = name

pads, holes = [], []
for fp in b.GetFootprints():
    for p in fp.Pads():
        x, y = round(MM(p.GetPosition().x) - OX, 4), round(MM(p.GetPosition().y) - OY, 4)
        if p.GetAttribute() == pcbnew.PAD_ATTRIB_NPTH:
            holes.append(dict(x=x, y=y, r=MM(max(p.GetDrillSize().x, p.GetDrillSize().y)) / 2))
            continue
        layers = [l for l, lid in LAYERS if p.IsOnLayer(lid)]
        if not layers: continue
        extra = 0
        if not p.GetNetname():      # an unconnected pad is only an obstacle; one that asks for more room gets it
            extra = max(0, p.GetOwnClearance(LAYERS[layers[0]][1]) - pcbnew.FromMM(CLR))
        ps = pcbnew.SHAPE_POLY_SET()
        p.TransformShapeToPolygon(ps, LAYERS[layers[0]][1], extra, ERR, pcbnew.ERROR_OUTSIDE)
        if ps.OutlineCount() == 0: continue
        pads.append(dict(net=p.GetNetname(), ref=fp.GetReference(), num=p.GetNumber(), layers=layers,
                         x=x, y=y, poly=pts(ps.Outline(0)), tht=p.GetAttribute() == pcbnew.PAD_ATTRIB_PTH))

by_net = {}
for p in pads:
    if p['net']: by_net.setdefault(p['net'], []).append(p)

# ---------- the ground net ----------
ground = opt['ground']
if ground and ground not in by_net: warn.append(f'ground net {ground} is not on the board'); ground = None
if not ground and 'GND' in by_net: ground = 'GND'
if not ground:
    cand = [n for n in by_net if re.search(r'(^|/)(A|D|P)?(GND|VSS|GROUND)\d*$', n, re.I) and n in zone_layers]
    if cand: ground = max(cand, key=lambda n: len(by_net[n]))
ground_zone_layers = sorted(zone_layers.get(ground, {})) if ground else []
ground_special = bool(ground_zone_layers)
# The router knows the ground net by the name "GND". Give it that name if it is to be treated as ground, and
# make sure no other net carries it.
to_problem = {}
if ground and ground_special: to_problem[ground] = 'GND'
if 'GND' in by_net and to_problem.get('GND') != 'GND' and not (ground == 'GND' and ground_special):
    to_problem['GND'] = 'GND__AS_SIGNAL'
if ground and not ground_special:
    warn.append(f'ground net {ground} has no copper zone: it is routed with tracks like any other net')
pn = lambda name: to_problem.get(name, name)

nets = []
for name in sorted(by_net):
    ps = by_net[name]
    if len(ps) < 2: continue
    cname = b.FindNet(name).GetNetClassName()
    w = cval(cname, 'track_width', TRACK)
    is_gnd = pn(name) == 'GND'
    rank = 1 if is_gnd else (2 if w > TRACK + 1e-9 or name in planes else 3)
    vd, vh = class_via(cname)
    # the net class's clearance, never under the board's smallest (Board Setup > Constraints)
    nets.append(dict(name=pn(name), width=w, clr=max(cval(cname, 'clearance', CLR), MM(ds.m_MinClearance)), via_d=vd, via_drill=vh, rank=rank, plane=planes.get(name, -1), skip=False, field=False))
for p in pads:
    if p['net']: p['net'] = pn(p['net'])

NECK = opt['neck'] if opt['neck'] is not None else min(MINW, TRACK)
ntracks = len(b.GetTracks())
json.dump(dict(rules=dict(grid=opt['grid'], clr=CLR, edge=EDGE, via_d=VIA_D, via_drill=VIA_DRILL,
                          iso=[-9, -9, -8, -8], neck=NECK, hole_clr=MM(ds.m_HoleClearance), cu=CU, plating=PLATING),
               layers=NL, outline=outline, pads=pads, holes=holes, keepouts=keepouts, nets=nets),
          open(dst, 'w'))
meta = dict(board=os.path.abspath(src), offset=[OX, OY], size=[round(BW, 3), round(BH, 3)], layers=NL,
            layer_names=[b.GetLayerName(l) for l in LID],
            names={v: k for k, v in to_problem.items()},          # problem name -> real net name
            ground=ground, ground_special=ground_special, ground_zone_layers=ground_zone_layers,
            planes={n: l for n, l in planes.items()},
            rules=dict(clearance=CLR, track=TRACK, via_d=VIA_D, via_drill=VIA_DRILL, edge=EDGE, neck=NECK, cu=CU, plating=PLATING,
                       vias=sorted({(n['via_d'], n['via_drill']) for n in nets}), clearances=sorted({n['clr'] for n in nets})),
            counts=dict(pads=len(pads), nets=len(nets), holes=len(holes), keepouts=len(keepouts), tracks=ntracks),
            widths=sorted({n['width'] for n in nets}), warnings=warn)
json.dump(meta, open(metaf, 'w'), indent=1)
print(f'{BW:.1f} x {BH:.1f} mm, {NL} layers, {len(pads)} pads, {len(nets)} nets to route, planes {planes or "none"}, '
      f'ground {ground or "none"}{"" if ground_special or not ground else " (as a plain net)"}')
for w_ in warn: print('note:', w_)
