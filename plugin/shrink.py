# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""The plugin's place-and-route loop: route, perturb the parts near any faults and route again, and, when a
shrink direction is allowed, make the board smaller after every perfect route until a size fails.

It is the squeeze loop's one-board-at-a-time mode (first written as a separate test program) for any board, built from the
plugin's own steps, so it shows progress, can be cancelled, and hands every perfect board to the caller.

  Cycle   one attempt: (shrink or perturb the placement,) route, finish, check with KiCad.
  Perfect nothing unconnected and no rule finding (starved thermals aside).
  Shrink  none | both | x | y. After a perfect cycle the board loses `step` (3%) in the allowed directions:
          the parts are compacted (../src/bin/adjust.rs mode=compact), outline and zones follow.
  Perturbation  after a cycle with faults: first the same placement is routed again from the kept tracks
          with the exits of the open pins guarded; then small parts within 4, 6, 9, 13 mm of the faults may
          move (adjust mode=local) and the router keeps the tracks of every net whose parts stayed put.
  One edge  when scaling has ended (a size did not fit or did not route), each allowed direction goes on by
          itself: one edge slides in, a part in its way steps aside into free space or is pushed, all other
          parts stay and keep their tracks (Loop.slides, adjust mode=slide). A failed step is halved, down
          to 0.5 mm.
  A size is given up after `patience` (6) perturbations in a row without fewer faults, or at once when
  its first route has more than `far` (6) faults. The loop then ends with the last perfect board.
"""
import re
import json, os, shutil

import pipeline

HERE = os.path.dirname(os.path.abspath(__file__))
RADII = [0.0, -6.0, 4.0, 6.0, 9.0, 13.0]     # 0: same placement, exits guarded; negative: tracks lifted, no part moves.
                                             # An entry ('big', r) lets parts of any size within r mm move: off (owner, 2026-12-11)
LIFT = 6.0                                   # mm round a fault within which kept tracks are lifted in a perturbation


def lift_near(paths_in, paths_out, pts, radius):
    """A copy of a kept-tracks file (the router's save=) without the nets that have track within `radius` mm
    of one of `pts` (board coordinates, mm). The router routes those nets afresh and keeps the rest. Without
    this a re-route after a perturbation keeps the very tracks that walled the failed connection in.
    Returns the number of nets lifted."""
    lines = open(paths_in).read().split('\n')
    h = lines[0].split('\t') if '\t' in lines[0] else lines[0].split()
    g, nx, ny = float(h[1]), int(h[2]), int(h[3])
    r2 = (radius / g) ** 2
    cells = [(x / g, y / g) for x, y in pts]
    out, block, hit, lifted = [lines[0]], [], False, 0
    def flush():
        nonlocal lifted
        if block:
            if hit: lifted += 1
            else: out.extend(block)
    for ln in lines[1:]:
        if ln.startswith('N'):
            flush(); block, hit = [ln], False
        elif ln.startswith('P') and block:
            block.append(ln)
            if not hit:
                for tok in ln.split()[1:]:
                    i = int(tok) % (nx * ny)
                    x, y = i % nx, i // nx
                    if any((x - cx) ** 2 + (y - cy) ** 2 <= r2 for cx, cy in cells): hit = True; break
        elif ln and block: block.append(ln)
        elif ln: out.append(ln)
    flush()
    open(paths_out, 'w').write('\n'.join(out) + '\n')
    return lifted


def spread(pts, size, r):
    """How fault spots are distributed: (groups of spots within r mm of each other, share of the board within r of a spot)."""
    g = list(range(len(pts)))
    def find(a):
        while g[a] != a: g[a] = g[g[a]]; a = g[a]
        return a
    for a in range(len(pts)):
        for b in range(a):
            if (pts[a][0] - pts[b][0]) ** 2 + (pts[a][1] - pts[b][1]) ** 2 <= r * r: g[find(a)] = find(b)
    w, h = size; inside = 0; n = 0
    for j in range(int(h)):
        for i in range(int(w)):
            n += 1
            if any((x - i - 0.5) ** 2 + (y - j - 0.5) ** 2 <= r * r for x, y in pts): inside += 1
    return len({find(a) for a in range(len(pts))}), inside / max(n, 1)


def route_ease(route_log):
    """(negotiation rounds, signal nets the router left to the finishing step) of a route, or None."""
    try:
        m = re.findall(r'negotiation: (\d+) rounds(?:, failed \[(.*?)\])?', open(route_log).read())
        if not m: return None
        left = [n for n in re.findall(r'"([^"]+)"', m[-1][1] or '')]
        return int(m[-1][0]), left
    except OSError:
        return None


def route_report(route_log):
    """What the router's log says about how a route went, for the run log: the conflict count through the
    rounds, whether it stuck (and from which round), and for each signal net left open the spots it was
    contested at. Returns (lines, {net: [(x, y), ...]}) with board coordinates in mm."""
    try: text = open(route_log).read().splitlines()
    except OSError: return [], {}
    rounds = [(int(m.group(1)), int(m.group(2)), float(m.group(3))) for m in
              (re.match(r'signals round\s+(\d+):\s+(\d+) nets in conflict.*?([\d.]+)s\s*$', l) for l in text) if m]
    lines, spots, last_spots = [], {}, []
    if rounds:
        pick = [r for r in rounds if r[0] == 1 or r[0] % 10 == 0 or r is rounds[-1]]
        lines.append('conflicts by round: ' + ', '.join(f'r{k} {c}' for k, c, _ in pick) + f' ({rounds[-1][2]:.0f} s)')
        # stuck: from which round on the count never again fell below what it had already reached, less two
        low, since = rounds[0][1], rounds[0][0]
        for k, c, _ in rounds:
            if c < low - 2: low, since = c, k
        if rounds[-1][0] - since >= 10 and rounds[-1][1] > 0:
            lines.append(f'stuck: no real gain after round {since} ({rounds[-1][0] - since} rounds between {min(c for k, c, _ in rounds if k >= since)} and '
                         f'{max(c for k, c, _ in rounds if k >= since)} nets in conflict)')
    for l in text:
        if 'rounds ended at round' in l or l.startswith(('conflict groups', 'gave up', 'the conflicts are local')) or l.startswith('  group of'): lines.append(l.strip())
    for l in text:
        if l.strip().startswith('contested at'):
            last_spots = [(float(a), float(b)) for a, b in re.findall(r'\(([-\d.]+),([-\d.]+)\)', l)]
        m = re.match(r'dropping (\S+)', l.strip())
        if m: spots[m.group(1)] = last_spots; last_spots = []
    m = next((re.search(r'failed \[(.*?)\]', l) for l in text if l.startswith('negotiation')), None)
    failed = re.findall(r'"([^"]+)"', m.group(1)) if m else []
    spots = {n: spots.get(n, []) for n in failed if n in spots or not n.startswith(('+', 'GND'))}
    return lines, spots


def near_parts(parts_file, placement_file, pt, radius=3.0):
    """The parts whose courtyard is within `radius` mm of a point: [(gap mm, ref, pads)], nearest first."""
    parts = {p['ref']: p for p in json.load(open(parts_file))['parts']}
    out = []
    for q in json.load(open(placement_file))['parts']:
        rot = parts[q['ref']]['rots'][int(q['rot']) % 4]; c = rot['cy']
        dx = max(q['x'] + c[0] - pt[0], pt[0] - q['x'] - c[2], 0); dy = max(q['y'] + c[1] - pt[1], pt[1] - q['y'] - c[3], 0)
        g = (dx * dx + dy * dy) ** 0.5
        if g <= radius: out.append((round(g, 1), q['ref'], len(rot['pads'])))
    return sorted(out)


def heat_from(result_file, w, h, n=40):
    """Where the tracks of a route are dense, as the placer's heat map (n x n cells over the board)."""
    res = json.load(open(result_file))
    v = [0.0] * (n * n)
    cw, ch = w / n, h / n
    for net in res['nets']:
        for tr in net['tracks']:
            for (ax, ay), (bx, by) in zip(tr['pts'], tr['pts'][1:]):
                ln = ((bx - ax) ** 2 + (by - ay) ** 2) ** 0.5
                k = max(1, int(ln / (min(cw, ch) / 2)))
                for i in range(k):
                    x, y = ax + (bx - ax) * (i + .5) / k, ay + (by - ay) * (i + .5) / k
                    if 0 <= x < w and 0 <= y < h: v[min(n - 1, int(y / ch)) * n + min(n - 1, int(x / cw))] += ln / k
    cap = cw * ch / 0.3 * 2          # mm of track a cell holds when both signal layers are full at 0.3 mm pitch
    return dict(nx=n, ny=n, v=[round(min(2.0, x / cap), 4) for x in v])


class Loop:
    def __init__(self, run, o, on_cycle=None, on_perfect=None):
        """run: pipeline.Run (its folder becomes the root; each cycle gets a sub-folder).
        o: dict(shrink='none'|'both'|'x'|'y', step=0.97, rounds=60, finish=True, arcs=1.0, stitch=True,
                patience=3, far=6, max_cycles=200, move=True, finish_secs=150). move=False: no part is ever moved (the Route
           action): a route with faults is only tried once more with the open pins' exits guarded.
        on_cycle(loop): a cycle starts. on_perfect(loop, attempt): a perfect board (attempt['routed'])."""
        self.run, self.o = run, dict(dict(shrink='none', step=0.97, rounds=60, finish=True, arcs=1.0, stitch=True,
                                          patience=3, far=6, max_cycles=200, move=True, grow=8, finish_secs=150,
                                          slide=True, slide_step=0.04, slide_min=1.0, stall=10,
                           auto_step=True, step_easy=0.92, step_fair=0.95, resume=None,
                           pace=10, give_clusters=8, give_cover=0.2, phase=None,
                           slide_nets=0.15, slide_far=8.0, lane=None, lane_auto=True, lane_notch=0.75, via=None, guide=False), **o)
        self.root = run.wd
        self.cycle = 0
        self.size = None
        self.what = ''              # what this cycle is: first route, shrink step, perturbation
        self.best = None            # the last perfect attempt
        self.history = []           # (cycle, w, h, faults, what)
        self.on_cycle, self.on_perfect = on_cycle or (lambda l: None), on_perfect or (lambda l, a: None)
        self.py = pipeline.pcbnew_python()
        self.adjust = os.path.join(pipeline.bin_dir(), 'adjust' + ('.exe' if os.name == 'nt' else ''))

    def r(self, name): return os.path.join(self.root, name)

    def attempt(self, board, placement, what, warm=None, guard=None, shift=None, shift2=None, guide=None):
        """Route `board` (a placed board file) in a new cycle folder and check it."""
        run, o = self.run, self.o
        self.cycle += 1; self.what = what
        d = self.r(f'c{self.cycle:03d}'); run.set_dir(d)
        b = os.path.join(d, 'board.kicad_pcb')
        if os.path.abspath(board) != b:
            shutil.copy(board, b)
            pro = os.path.splitext(board)[0] + '.kicad_pro'
            if os.path.exists(pro): shutil.copy(pro, os.path.splitext(b)[0] + '.kicad_pro')
        meta = run.export(b, dict(via_d=o['via'][0], via_drill=o['via'][1]) if o['via'] else None)
        self.size = meta['size']
        self.on_cycle(self)
        extra = ['save=paths.txt']
        if o['stall']: extra.append(f"stall={o['stall']}")      # end the negotiation after this many rounds without gain
        if warm: extra.append(f'warm={warm}')
        # a scale step routes from nothing, but may follow the route of the size before (option guide)
        if guide and o.get('guide'): extra.append(f'guide={guide}')
        if warm and shift and (shift[0] or shift[1]): extra.append(f'warm_shift={shift[0]:.4f}:{shift[1]:.4f}')
        if warm and shift2: extra.append(f'warm_shift2={shift2[0]:.4f}:{shift2[1]:.4f}')
        if guard: extra.append('guard_at=' + ','.join(f'{x:.4f}:{y:.4f}' for x, y in guard))
        if o['pace']: extra += [f"pace={o['pace']}", f"give_clusters={o['give_clusters']}", f"give_cover={o['give_cover']}"]
        run.route(max_it=o['rounds'], extra=extra)
        self.diagnose(d, placement)
        if run.gave_up:
            # no finishing step, no check: the size is given up and nothing local is tried on it
            n, g = run.gave_up
            a = dict(dir=d, board=b, placement=placement, meta=meta, res={}, faults=max(n, 1), result=None, paths=None, routed=None,
                     stats=dict(run.stats), cycle=self.cycle, pts=[], gave_up=True, ease=None)
            self.history.append((self.cycle, meta['size'][0], meta['size'][1], a['faults'], what + ' (given up early)'))
            run.say('check', f"Cycle {self.cycle} ({what}) at {meta['size'][0]} x {meta['size'][1]} mm: given up, {n} net(s) in conflict in {g} group(s) spread over the board", None)
            return a
        if o['finish']: run.finish(arcs=o['arcs'], extra=[f"secs={o['finish_secs']}"] if o.get('finish_secs') else ())
        res = run.check(b, replace=True, stitch=o['stitch'])
        ox, oy = meta['offset']
        a = dict(dir=d, board=b, placement=placement, meta=meta, res=res, faults=pipeline.faults(res), result=run.result,
                 paths=os.path.join(d, 'paths.txt'), routed=res['routed_copy'], stats=dict(run.stats), cycle=self.cycle,
                 pts=[(x - ox, y - oy) for x, y in res.get('fault_at', [])])
        self.history.append((self.cycle, meta['size'][0], meta['size'][1], a['faults'], what))
        a['ease'] = route_ease(os.path.join(d, 'route.log'))
        for x, y in a['pts'][:12]:      # what stands round each fault: the first thing to look at when a size fails
            try: near = near_parts(self.r('parts.json'), placement, (x, y))
            except Exception: near = []
            run.say('diag', f"fault at {x:.1f}, {y:.1f} mm: " + (', '.join(f'{r} ({n} pads) {g} mm' for g, r, n in near[:8]) or 'no part within 3 mm'), None)
        run.say('check', f"Cycle {self.cycle} ({what}) at {meta['size'][0]} x {meta['size'][1]} mm: "
                         + ('perfect' if a['faults'] == 0 else f"{a['faults']} fault(s)"), None)
        return a

    def diagnose(self, d, placement):
        """Into the run log: how the route went and, for each net the router left open, where and beside what."""
        try:
            lines, spots = route_report(os.path.join(d, 'route.log'))
            for l in lines: self.run.say('diag', l, None)
            for net, pts in spots.items():
                if not pts: self.run.say('diag', f'left open by the router: {net} (no contested spot logged)', None); continue
                x, y = sum(p[0] for p in pts) / len(pts), sum(p[1] for p in pts) / len(pts)
                near = near_parts(self.r('parts.json'), placement, (x, y))
                self.run.say('diag', f'left open by the router: {net}, contested at {x:.1f}, {y:.1f} mm; beside it: '
                             + (', '.join(f'{r} ({n} pads) {g} mm' for g, r, n in near[:8]) or 'no part within 3 mm'), None)
        except Exception as e: self.run.say('diag', f'no route report: {e}', None)

    def place(self, base_board, placement_file, out_name):
        """A board file with the parts at `placement_file` (and outline and zones shrunk to its size)."""
        out = self.r(out_name)
        pro = os.path.splitext(base_board)[0] + '.kicad_pro'
        if os.path.exists(pro): shutil.copy(pro, os.path.splitext(out)[0] + '.kicad_pro')
        self.run.tool('Moving the parts', [self.py, os.path.join(HERE, 'apply_placement.py'), base_board, placement_file, out], 'place_apply.log')
        return out

    def perturb(self, base, first_at_size):
        """From an attempt with faults to a perfect one at the same size, or None."""
        o, run = self.o, self.run
        if base.get('gave_up'): return None        # conflicts spread over the board: a local repair cannot help
        if first_at_size and base['pts']:
            # local repair only where the faults are local: few groups of fault spots, a small share of the board
            ng, cover = spread(base['pts'], base['meta']['size'], LIFT)
            if ng > o['give_clusters'] or cover > o['give_cover']:
                run.say('check', f"{base['faults']} fault(s) in {ng} group(s), {cover * 100:.0f}% of the board within {LIFT:g} mm of one: spread too wide for local repair", None)
                return None
            run.say('check', f"{base['faults']} fault(s) in {ng} group(s), {cover * 100:.0f}% of the board within {LIFT:g} mm of one: local repair", None)
        best, nogain, k, zero_done, lift_done = base, 0, 0, False, False
        radii = RADII if o['move'] else RADII[:2]
        while nogain < o['patience'] and self.cycle < o['max_cycles']:
            r = radii[k % len(radii)]; k += 1
            big = isinstance(r, tuple)       # two big parts too close: one must move, and its neighbours make way
            if big: r = r[1]
            if not o['move'] and zero_done and lift_done: return None
            if r == 0 and zero_done: continue
            if not best['pts']: return None
            warm = best['paths']
            if r == 0:
                zero_done = True
                board, pl = best['board'], best['placement']
                what = 'perturbation: same placement, exits guarded'
            elif r < 0:
                # no part moves: the tracks near the faults are lifted and routed again with the exits guarded
                if lift_done: continue
                lift_done = True
                board, pl = best['board'], best['placement']
                warm = self.r(f'lift{self.cycle + 1:03d}.txt')
                n_l = lift_near(best['paths'], warm, best['pts'], -r)
                run.set_dir(self.r('place')); run.stats.update(phase='PERTURBATION', round=None)
                run.say('place', f"Perturbation: the tracks of {n_l} net(s) within {-r:g} mm of the {len(best['pts'])} fault spot(s) are lifted and routed again", None)
                what = f'perturbation: tracks within {-r:g} mm lifted'
            else:
                run.set_dir(self.r('place')); run.stats.update(phase='PERTURBATION', round=None)
                run.say('place', f"Perturbation: {'parts of any size' if big else 'small parts'} within {r:g} mm of the {len(best['pts'])} fault spot(s) may move", None)
                pl = self.r(f'p{self.cycle + 1:03d}.json')
                w, h = best['meta']['size']
                rc, last = run.tool('The perturbation', [self.adjust, self.r('parts.json'), self.r('rules.json'), best['placement'], pl,
                                                          str(w), str(h), str(self.cycle + 1), 'mode=local', f'r={r}', *(['max_pads=100000'] if big else []),
                                                          'pts=' + ','.join(f'{x:.4f}:{y:.4f}' for x, y in best['pts'])], 'adjust.log', ok=(0, 3, 4))
                if rc != 0:
                    run.say('place', f'No use at {r:g} mm: {last}', None); nogain += 1; continue
                board = self.place(best['board'], pl, f'b{self.cycle + 1:03d}.kicad_pcb')
                what = f'perturbation within {r:g} mm' + (', big parts too' if big else '')
                # the tracks near the faults go too: the parts that moved may not be the ones in the way
                warm = self.r(f'lift{self.cycle + 1:03d}.txt')
                lift_near(best['paths'], warm, best['pts'], max(r, LIFT))
            t = self.attempt(board, pl, what, warm=warm, guard=best['pts'])
            if t['faults'] < best['faults']: best, nogain, zero_done, lift_done = t, 0, False, False
            else: nogain += 1
            if best['faults'] == 0: return best
        return None

    def lane_down(self, meta):
        """One notch shallower clear lanes (rule escape in rules.json), down to the floor: room for two staggered
        rows of vias in front of a pin row with every pin in use, 2 x (via + clearance), from the board's own
        rules. False when already at the floor."""
        o = self.o
        rj = json.load(open(self.r('rules.json'))); e = rj.get('escape')
        if not e or 'used_room' not in e: return False
        br = meta.get('rules', {})
        floor = 2 * (br.get('via_d', 0.45) + br.get('clearance', 0.15))
        if e['max'] <= floor + 1e-6: return False
        k = max(o['lane_notch'], floor / e['max'])
        e.update(base=round(e['base'] * k, 3), used_room=round(e['used_room'] * k, 3), max=round(e['max'] * k, 3))
        json.dump(rj, open(self.r('rules.json'), 'w'), indent=1)
        self.run.say('place', f"The parts do not fit by scaling: clear lanes in front of pin rows one notch shallower, at most {e['max']:g} mm (floor {floor:g} mm)", None)
        return True

    def next_step(self, cur):
        """The scale factor of the next shrink step, from how easily the last perfect route went (option
        auto_step): few rounds and nothing left to the finishing step -> a big step (step_easy); a little
        left or more rounds -> a middle one (step_fair); otherwise, and always after the first size that
        failed, the careful one (step). A big step that fails costs one route: the loop goes back to the
        last perfect board and takes careful steps from there."""
        o = self.o
        if not o['auto_step'] or self.careful or not cur.get('ease'): return o['step']
        rounds, left = cur['ease']
        left = [n for n in left if n not in self.planes()]
        if not left and rounds <= 0.6 * o['rounds']: return min(o['step'], o['step_easy'])
        if len(left) <= 2 and rounds <= 0.8 * o['rounds']: return min(o['step'], o['step_fair'])
        return o['step']

    def planes(self):
        try: return set(json.load(open(self.r('rules.json'))).get('plane_nets', [])) | {'GND'}
        except Exception: return {'GND'}

    def go(self, board):
        """Run the loop on a placed board file. Returns (best perfect attempt or None, why it ended)."""
        o, run = self.o, self.run
        run.set_dir(self.r('place')); run.stats.update(phase='READ')
        run.say('read', 'Reading the parts', None)
        run.tool('Reading the parts', [self.py, os.path.join(HERE, 'parts_export.py'), board, self.r('parts.json'), self.r('p000.json'), self.r('rules.json')], 'parts.log')
        if o['lane']:
            # another depth of the clear lane in front of pin rows while shrinking: (base, used_room, max) in mm
            rj = json.load(open(self.r('rules.json')))
            rj['escape'].update(base=o['lane'][0], used_room=o['lane'][1], max=o['lane'][2])
            json.dump(rj, open(self.r('rules.json'), 'w'), indent=1)
            run.say('read', f"Clear lanes while shrinking: {o['lane'][0]} mm + {o['lane'][1]} mm x share of pins in use, at most {o['lane'][2]} mm", None)
        self.careful, self.big = False, False
        if o['resume']:
            # go on from a perfect attempt of an earlier run (its folder, its placement file): no route of the start size
            d, pl, self.cycle = o['resume']; res = json.load(open(os.path.join(d, 'check.json'))); meta = json.load(open(os.path.join(d, 'meta.json')))
            cur = dict(dir=d, board=os.path.join(d, 'board.kicad_pcb'), placement=pl, meta=meta, res=res, faults=pipeline.faults(res),
                       result=os.path.join(d, 'result.json'), paths=os.path.join(d, 'paths.txt'), routed=res['routed_copy'], stats={},
                       cycle=self.cycle, pts=[], ease=route_ease(os.path.join(d, 'route.log')))
            run.say('read', f"Going on from {meta['size'][0]} x {meta['size'][1]} mm of an earlier run", None)
            if o['phase'] == 'slide':
                self.best = cur; self.on_perfect(self, cur)
                return self.slides('Scaling is finished')
        else:
            cur = self.attempt(board, self.r('p000.json'), 'first route')
        first = False            # the start size is never given up as "step too big"
        grown = 0
        # with the slide phase on, one direction alone is its work (an edge slides in); without it: scaling in x, then y
        dirs, di = (['both', 'x', 'y'] if o['shrink'] == 'both' and not o['slide'] else [o['shrink']]), 0
        while True:
            if cur['faults'] > 0 and self.big and self.best is not None:
                # a big step did not route: no perturbation at that size, careful steps from the last perfect board
                self.careful, self.big = True, False
                w, h = self.best['meta']['size']
                run.say('place', f"The big step did not route: back to {w} x {h} mm, smaller steps from here", None)
                cur = self.best
            if cur['faults'] > 0:
                failed = cur
                self.careful = True
                cur = self.perturb(cur, first)
                if cur is None and self.best is None and o['move'] and o['shrink'] != 'none' and grown < o['grow']:
                    # the board's own size does not route: one step larger in the allowed directions, and again
                    grown += 1
                    w0, h0 = failed['meta']['size']
                    w = round(w0 / o['step'], 1) if o['shrink'] in ('both', 'x') else w0
                    h = round(h0 / o['step'], 1) if o['shrink'] in ('both', 'y') else h0
                    run.set_dir(self.r('place')); run.stats.update(phase='GROW', round=None)
                    run.say('place', f'{w0} x {h0} mm did not route: trying {w} x {h} mm', None)
                    d = json.load(open(failed['placement']))
                    for p in d['parts']: p['x'] += (w - w0) / 2; p['y'] += (h - h0) / 2
                    d['w'], d['h'] = w, h
                    json.dump(d, open(self.r('grow.json'), 'w'))
                    json.dump(heat_from(failed['result'], w0, h0), open(self.r('heat.json'), 'w'))
                    pl = self.r(f'p{self.cycle + 1:03d}.json')
                    rc, last = run.tool('Spreading the parts', [self.adjust, self.r('parts.json'), self.r('rules.json'), self.r('grow.json'), pl, str(w), str(h),
                                                                str(self.cycle + 1), 'mode=compact', f"heat={self.r('heat.json')}"], 'adjust.log', ok=(0, 3))
                    if rc != 0: shutil.copy(self.r('grow.json'), pl)
                    board = self.place(failed['board'], pl, f'b{self.cycle + 1:03d}.kicad_pcb')
                    cur = self.attempt(board, pl, 'larger board')
                    first = False
                    continue
                if cur is None:
                    if self.best is None: return None, 'The board did not route perfectly ' + ('at its present size.' if o['move'] else 'as it is placed.')
                    w, h = self.best['meta']['size']
                    di += 1                      # that direction is exhausted: with Shrink = both, go on in x alone, then y alone
                    if di >= len(dirs): return self.slides(f'The next size down did not route')
                    run.say('place', f"No further in {'both directions' if dirs[di - 1] == 'both' else dirs[di - 1]}: going on from {w} x {h} mm in {dirs[di]} only", None)
                    cur = self.best
            if cur is not self.best:
                self.best = cur
                self.on_perfect(self, cur)
            if grown:
                w, h = cur['meta']['size']
                return cur, f'The board had to grow to route: {w} x {h} mm is the smallest perfect board found.'
            if o['shrink'] == 'none' or not o['move']: return cur, 'Perfect at the fixed size.' if o['move'] else 'Perfect: routed as placed.'
            if self.cycle >= o['max_cycles']: return cur, 'Stopped at the cycle limit.'
            w0, h0 = cur['meta']['size']
            f = self.next_step(cur); self.big = f < o['step']
            w = round(w0 * f, 1) if dirs[di] in ('both', 'x') else w0
            h = round(h0 * f, 1) if dirs[di] in ('both', 'y') else h0
            run.set_dir(self.r('place')); run.stats.update(phase='SHRINK', round=None)
            ez = cur.get('ease')
            run.say('place', f'Shrinking to {w} x {h} mm ({(1 - f) * 100:.0f}% step' + (f': the last route took {ez[0]} rounds, {len([n for n in ez[1] if n not in self.planes()])} connection(s) left to finishing' if ez else '') + '): compacting the parts', None)
            json.dump(heat_from(cur['result'], w0, h0), open(self.r('heat.json'), 'w'))
            pl = self.r(f'p{self.cycle + 1:03d}.json')
            cmd = [self.adjust, self.r('parts.json'), self.r('rules.json'), cur['placement'], pl, str(w), str(h), str(self.cycle + 1), 'mode=compact', f"heat={self.r('heat.json')}"]
            rc = 3
            while o['lane_auto']:
                # do the parts fit by plain scaling? If not, the clear lanes in front of pin rows have become the
                # obstacle: one notch shallower and again, before the heavy compaction that moves parts out of place
                rc, last = run.tool('Scaling the parts', cmd + ['plain=1'], 'adjust.log', ok=(0, 3))
                if rc == 0 or not self.lane_down(cur['meta']): break
            if rc != 0:
                rc, last = run.tool('Compacting the parts', cmd, 'adjust.log', ok=(0, 3))
            if rc != 0 and self.big:
                self.careful, self.big = True, False
                run.say('place', f'The parts do not fit at {w} x {h} mm: smaller steps from {w0} x {h0} mm', None)
                continue
            if rc != 0:
                di += 1
                if di >= len(dirs): return self.slides(f'The parts no longer fit at {w} x {h} mm')
                run.say('place', f"The parts no longer fit at {w} x {h} mm: going on from {w0} x {h0} mm in {dirs[di]} only", None)
                continue
            board = self.place(cur['board'], pl, f'b{self.cycle + 1:03d}.kicad_pcb')
            cur = self.attempt(board, pl, 'shrink step', guide=cur.get('paths'))
            first = True

    # ------------------------------------------------------------ one edge at a time
    def slides(self, why):
        """After scaling has ended: each allowed direction goes on by itself. One edge slides in by a step;
        a part in its way steps aside into free space or is pushed (adjust mode=slide), every other part
        stays, and the router keeps the tracks of every net whose parts stayed. A step that fails is halved,
        down to `slide_min` mm; then that direction is finished. Passes over the directions repeat while one
        of them gained. Returns (best, why it ended)."""
        o, run = self.o, self.run
        w, h = self.best['meta']['size']
        if not o['slide'] or not o['move']: return self.best, f'{why}: {w} x {h} mm is the smallest perfect board found.'
        axes = {'both': ['x', 'y'], 'x': ['x'], 'y': ['y']}[o['shrink']]
        run.say('place', f"{why}. Going on from {w} x {h} mm one direction at a time ({' then '.join(axes)}): an edge slides in, the rest of the board stays", None)
        # Each step: for every edge still open, the largest push whose block of parts can move as one with at
        # most slide_nets of the nets routed again (found with the quick block push, no routing); the edge
        # that gives the most area goes first. A step that does not route halves that edge's largest push.
        edges = [(ax, cut) for ax in axes for cut in (0, 1)]
        name = {('x', 0): 'right', ('x', 1): 'left', ('y', 0): 'bottom', ('y', 1): 'top'}
        dmax = {}
        for e in edges:
            size = self.best['meta']['size'][0 if e[0] == 'x' else 1]
            dmax[e] = max(o['slide_min'], round(size * o['slide_step'], 1))
        ended = {}
        while self.cycle < o['max_cycles']:
            cands = []
            for e in edges:
                if e in ended: continue
                got = self.slide_plan(e, dmax[e])
                if got is None: ended[e] = 'no push stays within the limit on nets routed again'; continue
                d, nparts, nets = got
                other = self.best['meta']['size'][1 if e[0] == 'x' else 0]
                cands.append((-d * other, nets, e, d, nparts))
            if not cands: break
            _, nets, e, d, nparts = min(cands)
            ok, note = self.slide(e[0], d, only_cut=e[1])
            if ok: continue
            dmax[e] = round(d / 2, 1)
            if dmax[e] < o['slide_min']:
                ended[e] = note; run.say('place', f'No further from the {name[e]}: {note}', None)
            else:
                run.say('place', f'{note}: at most {dmax[e]} mm from the {name[e]} from now on', None)
        w, h = self.best['meta']['size']
        return self.best, f"{w} x {h} mm is the smallest perfect board found (" + '; '.join(f'{name[e]}: {ended.get(e, "cycle limit")}' for e in edges) + ').'

    def slide_plan(self, e, dmax):
        """The largest push from edge e, up to dmax, whose block moves as one within the limit: (mm, parts, nets
        routed again), or None. No routing: only the push is worked out (all three ways, a few seconds each)."""
        o, run, base = self.o, self.run, self.best
        ax, cut = e
        w0, h0 = base['meta']['size']
        steps = [d for d in (0.5, 1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0) if o['slide_min'] <= d <= dmax + 1e-9]
        best = None
        run.set_dir(self.r('place'))
        for d in steps:
            w, h = (round(w0 - d, 1), h0) if ax == 'x' else (w0, round(h0 - d, 1))
            rc, last = run.tool('Sizing the push', [self.adjust, self.r('parts.json'), self.r('rules.json'), base['placement'], self.r('plan.json'), str(w), str(h),
                                                    str(self.cycle + 1), 'mode=slide', f'cut={cut}:0' if ax == 'x' else f'cut=0:{cut}',
                                                    f"aside={o['slide_far']}", f"max_nets={o['slide_nets']}", f"max_far={d + o['slide_far']}"], 'plan.log', ok=(0, 3))
            m = re.search(r'moved (\d+) part\(s\) with \d+ pin\(s\), (\d+) net', last or '')
            if rc != 0 or not m: break          # a larger push only disturbs more
            best = (d, int(m.group(1)), int(m.group(2)))
        if best: run.say('place', f"From the {dict(x=('right', 'left'), y=('bottom', 'top'))[ax][cut]}: up to {best[0]} mm, {best[1]} part(s) move, {best[2]} net(s) routed again", None)
        return best

    def slide(self, ax, d, only_cut=None):
        """One edge in by `d` mm in direction `ax` from the last perfect board. (True, '') when the result
        routes perfectly (it is then the last perfect board), else (False, why)."""
        o, run, base = self.o, self.run, self.best
        w0, h0 = base['meta']['size']
        w, h = (round(w0 - d, 1), h0) if ax == 'x' else (w0, round(h0 - d, 1))
        run.set_dir(self.r('place')); run.stats.update(phase='SHRINK', round=None)
        run.say('place', f'Sliding an edge in: {w} x {h} mm', None)
        cands = []
        for cut, edge in ((0, 'right' if ax == 'x' else 'bottom'), (1, 'left' if ax == 'x' else 'top')):
            if only_cut is not None and cut != only_cut: continue
            pl = self.r(f'p{self.cycle + 1:03d}_{cut}.json')
            rc, last = run.tool('Sliding the edge', [self.adjust, self.r('parts.json'), self.r('rules.json'), base['placement'], pl, str(w), str(h),
                                                     str(self.cycle + 1), 'mode=slide', f'cut={cut}:0' if ax == 'x' else f'cut=0:{cut}',
                                                     f"aside={o['slide_far']}", f"max_nets={o['slide_nets']}", f"max_far={d + o['slide_far']}"], 'adjust.log', ok=(0, 3))
            m = re.search(r'moved (\d+) part\(s\) with (\d+) pin\(s\), (\d+) net\(s\) to route again, block (\w+)', last or '')
            if rc == 0 and m: cands.append((int(m.group(3)), int(m.group(1)), cut, edge, pl, m.group(4) == 'yes'))
        if not cands: return False, f'at {w} x {h} mm the parts do not fit within the limit on nets routed again'
        nets, nparts, cut, edge, pl, block = min(cands)
        run.say('place', f"The {edge} edge comes in by {d} mm: {nparts} part(s) move" + (' as one block' if block else '') + f", {nets} net(s) are routed again, all others keep their tracks", None)
        board = self.place(base['board'], pl, f'b{self.cycle + 1:03d}.kicad_pcb')
        shift = (-(w0 - w) * cut, -(h0 - h) * cut)
        # a block moved by d away from the edge that came in: its own nets' tracks move with it
        sgn = 1 if cut else -1
        shift2 = ((shift[0] + sgn * d, shift[1]) if ax == 'x' else (shift[0], shift[1] + sgn * d)) if block else None
        t = self.attempt(board, pl, f'{edge} edge in by {d} mm', warm=base['paths'], shift=shift, shift2=shift2)
        if t['faults'] > 0: t = self.perturb(t, True)
        if t is None: return False, f'{w} x {h} mm did not route'
        self.best = t
        self.on_perfect(self, t)
        return True, ''


def off_board(parts_file, placement_file):
    """Parts with more than a quarter of their courtyard outside the board outline: such a board is not placed, and must not be routed."""
    parts = {p['ref']: p for p in json.load(open(parts_file))['parts']}
    pl = json.load(open(placement_file))
    out = []
    for q in pl['parts']:
        c = parts[q['ref']]['rots'][int(q['rot']) % 4]['cy']
        x0, y0, x1, y1 = q['x'] + c[0], q['y'] + c[1], q['x'] + c[2], q['y'] + c[3]
        inside = max(0.0, min(x1, pl['w']) - max(x0, 0.0)) * max(0.0, min(y1, pl['h']) - max(y0, 0.0))
        if inside < 0.75 * (x1 - x0) * (y1 - y0): out.append(q['ref'])      # a connector may overhang a little on purpose
    return out


def start_size(parts_file, w0, h0, fill=0.33, per_pad=12.0):
    """A relaxed first board size for Place, in the present outline's proportions: room for the parts at
    `fill` (a third of the board covered by courtyards) and `per_pad` mm2 of board for every pad, whichever
    is more. First guesses, from the hard test board (clean down to 62% covered; an easy quick route wants
    far more room)."""
    d = json.load(open(parts_file))
    cy = lambda p: p['rots'][0]['cy']
    area = max(sum((cy(p)[2] - cy(p)[0]) * (cy(p)[3] - cy(p)[1]) for p in d['parts']) / fill,
               per_pad * sum(len(p['rots'][0]['pads']) for p in d['parts']))
    k = (area / (w0 * h0)) ** 0.5
    return round(w0 * k, 1), round(h0 * k, 1)


def place_sized(run, board, n, o, size, free, on_size=None):
    """Place on a board of `size` (w, h). If no test board untangles in the quick route and the size is
    free (`free` = both | x | y, not none): 6% larger in the free directions and again, 5 times at most.
    Each size is one cycle; on_size(cycle, w, h) is called at its start. Returns (best, all, cycle)."""
    root = run.wd
    w, h = size
    best = every = None
    steps = 6 if free in ('both', 'x', 'y') else 1
    for k in range(steps):
        run.set_dir(os.path.join(root, f's{k + 1}'))
        if on_size: on_size(k + 1, w, h)
        run.say('place', f'Cycle {k + 1}: test boards at {w} x {h} mm', None)
        b, e = try_placements(run, board, n, o, size=(w, h))
        if b and (best is None or (b['nfail'], b['rounds']) <= (best['nfail'], best['rounds'])): best, every, at = b, e, k + 1
        if every is None: every = e
        if b and b['nfail'] == 0: break
        if not b and not any(c.get('tangled') for c in e):      # nothing could even be judged: a larger board will not help
            why = next((c.get('note') for c in e if c.get('note')), 'no reason given')
            raise pipeline.StepFailed(f'no test board could be placed and routed: {why}')
        if k + 1 < steps:
            if free in ('both', 'x'): w = round(w * 1.06, 1)
            if free in ('both', 'y'): h = round(h * 1.06, 1)
    run.set_dir(root)
    return best, every


def try_placements(run, board, n, o, workers=None, size=None):
    """The Place action at one board size: `n` fresh placements of the board's parts, ranked by the placer's
    own score; the best is kept. No test route (quick=0, the default since 2026-12-11, the owner's word once
    the placer had improved). What follows describes quick > 0, which is kept for experiments: the
    better-placed half of them each judged by a quick plain route in the background (as many at once as
    there are cores to spare).
    No finishing step and no KiCad check: Place looks for a placement that untangles easily; Place and route
    does the rest.

    All `n` are placed first and ranked by the placer's own score (connection length, crossing connections,
    connections that leave a chip on the wrong side, crowding). Only the best `keep` (half of them, at least
    2) are routed; the rest are routed only if none of those untangles. So a poorly placed board cannot win
    merely by happening to untangle first.

    A test board is good when the negotiation ends within `quick` (50) rounds with every signal net routed
    (plane and ground nets, whose late vias the finishing step makes, are not counted). The first test
    board to be good wins and all the others are stopped at once (the owner's rule: Place wants a board
    that routes easily and fast, not the best of several). Also stopped early: one with more than `tangle`
    (40) nets still in conflict at round 20. If none is good, the best is the one with the fewest signal
    nets left, then the fewest rounds.
    Returns (best, all); each a dict with k, board (the
    placed, unrouted board file), placement, nfail, rounds, secs, meta, note."""
    import threading, time
    o = dict(dict(effort=3.0, quick=0, tangle=40, keep=None), **o)       # quick=0 (the default since 2026-12-11): no test route
    keep = min(n, o['keep'] or max(2, (n + 1) // 2))
    root = run.wd
    py = pipeline.pcbnew_python()
    exe = os.path.join(pipeline.bin_dir(), 'place' + ('.exe' if os.name == 'nt' else ''))
    router = os.path.join(pipeline.bin_dir(), 'routeralg' + ('.exe' if os.name == 'nt' else ''))
    r = lambda name: os.path.join(root, name)
    run.stats.update(phase='PLACE', round=None, rounds=o['quick'], conflict=None, routed=None, left=None, pieces=None, length=None,
                     vias=None, unconnected=None, findings=None, stragglers=None)
    run.tool('Reading the parts', [py, os.path.join(HERE, 'parts_export.py'), board, r('parts.json'), r('p000.json'), r('rules.json'), 'place'], 'parts.log')
    w, h = size or (json.load(open(r('p000.json')))['w'], json.load(open(r('p000.json')))['h'])
    workers = workers or max(1, min(n, (os.cpu_count() or 4) - 2))
    out, live, lock, sem = [], [], threading.Lock(), threading.Semaphore(workers)
    won = [None]                          # the first test board to untangle
    subs, good = [], [None]               # good[0]: the fewest rounds in which a test board untangled so far
    placed, ranked, wave2 = [], threading.Event(), threading.Event()   # the ranking, and the go for the second half
    rules = {}
    try: rules.update(json.load(open(r('rules.json'))))
    except Exception: pass
    def cost(pl):                         # the placer's own score of a placement, in mm (lower is better)
        return (pl.get('hpwl', 0) + rules.get('crowding_weight', 30.0) * pl.get('rudy', 0) + rules.get('side', 0) * pl.get('side', 0)
                + rules.get('crossing_weight', 0) * pl.get('crossings', 0))


    def tick():                           # the panel: where the test boards are
        with lock:
            at = [c['round'] for c in live if c.get('round')]
            conf = [c['conflict'] for c in live if c.get('conflict') is not None]
            done = len(out)
        if at:
            run.stats.update(phase='PLACE', round=max(at), conflict=min(conf) if conf else None)
            run.say('route', f"Round {min(at)} to {max(at)} on {len(at)} test board(s), {done} of {n} done"
                    + (f"; fewest nets still in conflict {min(conf)}" if conf else ''), min(0.99, max(at) / o['quick']))

    def one(k):
        d = r(f'pl{k + 1:02d}')
        sub = pipeline.Run(d, say=lambda s, t, f=None: None)
        t1 = time.time()
        with lock: subs.append(sub)
        c = dict(k=k + 1, dir=d, nfail=None, rounds=None, round=0, conflict=None, wave=0)
        try:
            try:
                with sem:
                    if run.cancel.is_set() or sub.cancel.is_set(): return
                    sub.tool('Placing', [exe, r('parts.json'), r('rules.json'), sub.p('placement.json'), str(w), str(h), str(k + 1 + o.get('seed0', 0)),
                                         f"effort={o['effort']}"], 'place.log', ok=(0,))
                    pl = json.load(open(sub.p('placement.json')))
                    c.update(placement=sub.p('placement.json'), legal=bool(pl.get('legal')), cost=cost(pl), hpwl=pl.get('hpwl'),
                             crossings=pl.get('crossings'))
            finally:
                with lock:
                    placed.append(c)
                    if len(placed) == n:      # all placed: the best `keep` are routed, the others wait
                        order = sorted((x for x in placed if x.get('legal')), key=lambda x: (x['cost'], x['k']))
                        for i, x in enumerate(order): x['wave'], x['rank'] = (1 if i < keep else 2), i
                        if order and o['quick'] <= 0 and n == 1:
                            run.say('place', f"Placed: connection length {order[0]['hpwl']:.0f} mm")
                        elif order and o['quick'] <= 0:
                            run.say('place', 'Placed. Test boards from best to worst placed (with connection length): '
                                    + ', '.join(f"{x['k']} ({x['hpwl']:.0f} mm)" for x in order) + f". Test board {order[0]['k']} is kept")
                        elif order:
                            run.say('place', 'Placed. Test boards from best to worst placed (with connection length): ' + ', '.join(f"{x['k']} ({x['hpwl']:.0f} mm)" for x in order)
                                    + f". Routing the {min(keep, len(order))} best placed ({', '.join(str(x['k']) for x in order[:keep])})"
                                    + ('; the others wait' if len(order) > keep else ''))
                        ranked.set()
            if not c.get('legal'):
                c['note'] = c.get('note') or 'the parts did not fit'; c['tangled'] = True; return
            while not ranked.wait(0.3):
                if run.cancel.is_set() or sub.cancel.is_set(): return
            if o['quick'] <= 0:
                # no test route (the owner, 2026-12-11: the placer's own score is trusted): the best placed one is kept
                if c.get('rank') != 0: c['note'] = 'not kept: another test board is placed better'; return
                b = sub.p('board.kicad_pcb')
                pro = os.path.splitext(board)[0] + '.kicad_pro'
                if os.path.exists(pro): shutil.copy(pro, os.path.splitext(b)[0] + '.kicad_pro')
                sub.tool('Moving the parts', [py, os.path.join(HERE, 'apply_placement.py'), board, sub.p('placement.json'), b], 'place_apply.log')
                c.update(board=b, meta=sub.export(b), nfail=0, rounds=0, secs=time.time() - t1, note='kept: the best placed')
                with lock: won[0] = c['k']
                return
            while c['wave'] == 2 and not wave2.wait(0.3):
                if run.cancel.is_set(): return
                if sub.cancel.is_set(): c['note'] = 'not routed: a better placed test board untangled'; return
            with sem:
                if run.cancel.is_set() or sub.cancel.is_set(): return
                b = sub.p('board.kicad_pcb')
                pro = os.path.splitext(board)[0] + '.kicad_pro'
                if os.path.exists(pro): shutil.copy(pro, os.path.splitext(b)[0] + '.kicad_pro')
                sub.tool('Moving the parts', [py, os.path.join(HERE, 'apply_placement.py'), board, sub.p('placement.json'), b], 'place_apply.log')
                meta = sub.export(b)
                c.update(board=b, meta=meta)
                skip = set(meta.get('planes') or {}) | {'GND', meta.get('ground')}
                with lock: live.append(c)

                def stop(note=None):
                    if note: c['note'] = note
                    c['ended'] = True
                    try: sub.proc.kill()
                    except Exception: pass

                c['stop'] = stop

                def on_line(line):
                    m = re.match(r'signals round\s+(\d+):\s+(\d+) nets in conflict', line)
                    if m:
                        c['round'], c['conflict'] = int(m.group(1)), int(m.group(2))
                        with lock: lim = good[0]
                        if lim is not None:
                            stop(f"stopped at round {c['round']}: another test board had untangled first")
                        elif c['round'] >= 20 and c['conflict'] > o['tangle']:
                            c['tangled'] = True
                            stop(f"stopped at round {c['round']}: too tangled ({c['conflict']} nets still in conflict)")
                        tick()
                    elif line.startswith('negotiation'):
                        m = re.match(r'negotiation:\s+(\d+) rounds', line)
                        left = [x for x in re.findall(r'"([^"]+)"', line) if x not in skip]
                        c.update(rounds=int(m.group(1)) if m else c['round'], nfail=len(left), left=left, secs=time.time() - t1)
                        if left: c['tangled'] = True
                        else:
                            with lock:
                                good[0] = min(good[0] or 10 ** 9, c['rounds'])
                                first = won[0] is None
                                if first: won[0] = c['k']
                                others = [x for x in live if x is not c] if first else []
                            for x in others:         # the first test board to untangle wins: the others stop at once
                                if x.get('stop'): x['stop'](f"stopped at round {x['round']}: test board {c['k']} had untangled first")
                            if first:
                                for s_ in subs:
                                    if s_ is not sub: s_.cancel.set()      # also those still placing or waiting for a core
                        stop()                       # the rest of the router's work is not needed to judge a placement
                try:
                    sub._run('The router', [router, 'problem.json', 'result_grid.json', 'mask_grid.bin', f"max_it={o['quick']}"], 'route.log', on_line)
                except pipeline.StepFailed:
                    if not c.get('ended'): raise
                if c['nfail'] is None and not c.get('note'): c['note'] = 'the router ended without a result'
        except pipeline.Cancelled: c['note'] = c.get('note') or 'stopped'
        except pipeline.StepFailed as e: c['note'] = str(e)[:160]
        finally:
            with lock:
                out.append(c)
                if c in live: live.remove(c)
                nd = len(out)
                # the better half is through and none untangled: the others get their turn
                if ranked.is_set() and won[0] is None and all(x in out for x in placed if x['wave'] == 1): wave2.set()
            if not run.cancel.is_set():
                run.say('place', f"Test board {c['k']}: " + (c.get('note') or (f"untangled in {c['rounds']} rounds" if c['nfail'] == 0 else
                        f"{c['nfail']} signal net(s) left after {c['rounds']} rounds" if c['nfail'] is not None else 'stopped'))
                        + f"  ({nd} of {n} done)", nd / n)

    run.say('place', ('Placing the parts' + (f", arrangement {o['seed0'] + 1}" if o.get('seed0') else '') + ' (no progress is shown; one to a few minutes)') if n == 1 and o['quick'] <= 0 else f'Placing the parts {n} time(s) ({workers} at a time); ' + ('the best placed is kept' if o['quick'] <= 0 else f'the {keep} best placed are then routed quickly to judge them'), 0.0)
    ts = [threading.Thread(target=one, args=(k,), daemon=True) for k in range(n)]
    for t in ts: t.start()
    while any(t.is_alive() for t in ts):
        if run.cancel.is_set():
            with lock:
                for s_ in subs: s_.cancel.set()
        for t in ts: t.join(0.3)
    if run.cancel.is_set(): raise pipeline.Cancelled()
    done = [c for c in out if c['nfail'] is not None]
    best = next((c for c in done if c['k'] == won[0]), None) or min(done, key=lambda c: (c['nfail'], c['rounds'], c['k']), default=None)
    return best, sorted(out, key=lambda c: c['k'])
