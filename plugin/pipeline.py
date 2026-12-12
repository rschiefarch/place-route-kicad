# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""The plugin's work, apart from talking to KiCad: export a saved board, run the Rust router and finisher,
turn the result into tracks and vias, and let KiCad check a routed copy.

Only the Python standard library is used, so the same code serves the KiCad plugin (route_action.py) and
the command line (route_board.py). Every step is a separate program, so a run can be cancelled at any time
and never blocks KiCad.

Steps and their files in the work folder:
  export   board_export.py  board.kicad_pcb -> problem.json, meta.json   (a Python that has KiCad's pcbnew)
  route    routeralg        problem.json -> result_grid.json, mask_grid.bin
  finish   finish           -> result.json, mask.bin                       (optional)
  check    apply_file.py + kicad-cli pcb drc on a routed copy -> check.json
"""
import json, os, platform, re, shutil, subprocess, sys, threading, time

HERE = os.path.dirname(os.path.abspath(__file__))


class Cancelled(Exception):
    pass


class StepFailed(Exception):
    pass


def bin_dir():
    """Where the Rust programs are: $ROUTERALG_BIN, the plugin's bin/<system>-<cpu>/, or the source tree's build."""
    exe = '.exe' if os.name == 'nt' else ''
    sysname = {'Linux': 'linux', 'Windows': 'windows', 'Darwin': 'macos'}.get(platform.system(), platform.system().lower())
    cpu = {'AMD64': 'x86_64', 'x64': 'x86_64', 'arm64': 'aarch64', 'ARM64': 'aarch64'}.get(platform.machine(), platform.machine())
    cands = [os.environ.get('ROUTERALG_BIN'), os.path.join(HERE, 'bin', f'{sysname}-{cpu}'),
             os.path.join(HERE, '..', 'target', 'release')]
    for c in cands:
        if c and os.path.isfile(os.path.join(c, 'routeralg' + exe)):
            if os.name != 'nt':      # an unzip that dropped the executable bit (some package installs do)
                for p in os.listdir(c):
                    q = os.path.join(c, p)
                    if os.path.isfile(q) and not os.access(q, os.X_OK):
                        try: os.chmod(q, 0o755)
                        except OSError: pass
            return os.path.abspath(c)
    raise StepFailed(f'The router program for this system ({sysname}-{cpu}) is not in the plugin (looked in: '
                     + ', '.join(c for c in cands if c) + ').')


def pcbnew_python():
    """A Python that can `import pcbnew` (KiCad's own on Windows and macOS, the system one on Linux)."""
    cands = [os.environ.get('ROUTERALG_PYTHON'), '/usr/bin/python3',
             '/Applications/KiCad/KiCad.app/Contents/Frameworks/Python.framework/Versions/Current/bin/python3',
             r'C:\Program Files\KiCad\10.0\bin\python.exe', shutil.which('python3'), sys.executable]
    for c in cands:
        if not c or not os.path.exists(c): continue
        try:
            if subprocess.run([c, '-c', 'import pcbnew'], capture_output=True, timeout=60).returncode == 0: return c
        except Exception:
            pass
    raise StepFailed("No Python with KiCad's pcbnew module was found (set ROUTERALG_PYTHON to one).")


def kicad_cli():
    c = os.environ.get('KICAD_CLI') or shutil.which('kicad-cli')
    for p in ('/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli', r'C:\Program Files\KiCad\10.0\bin\kicad-cli.exe'):
        if not c and os.path.exists(p): c = p
    return c


class Run:
    """One routing run in a work folder. `say(stage, text, fraction)` reports progress (fraction 0..1 or None);
    `cancel` is a threading.Event that stops the running program."""

    def __init__(self, workdir, say=None, cancel=None):
        self.wd = os.path.abspath(workdir); os.makedirs(self.wd, exist_ok=True)
        say = say or (lambda stage, text, frac=None: print(f'[{stage}] {text}', flush=True))
        # every message also goes, with the time, into run.log in the run's first folder: the record to
        # diagnose a run from afterwards (router round lines only every fifth round, they are in route.log)
        self.root, self.t0, self._last = self.wd, time.time(), None
        def logged(stage, text, frac=None):
            try:
                m = re.match(r'Round (\d+)', text) if stage == 'route' else None
                if text != self._last and not (m and int(m.group(1)) % 5):
                    self._last = text
                    with open(os.path.join(self.root, 'run.log'), 'a') as f:
                        f.write(f"{time.strftime('%H:%M:%S')} {time.time() - self.t0:7.0f}s [{stage}] {os.path.basename(self.wd)}: {text}\n")
            except Exception: pass
            say(stage, text, frac)
        self.say = logged
        self.cancel = cancel or threading.Event()
        self.meta = None
        self.proc = None
        # what the window shows; filled in as the programs report (None = not known yet)
        self.stats = dict(phase='', round=None, rounds=None, conflict=None, total=None, routed=None, left=None,
                          pieces=None, length=None, vias=None, unconnected=None, findings=None,
                          rounds_used=None, grid_open=None, stragglers=None, faults=None)

    def p(self, name): return os.path.join(self.wd, name)

    def set_dir(self, workdir):
        """Carry on in another work folder (the shrink loop: one folder per cycle)."""
        self.wd = os.path.abspath(workdir); os.makedirs(self.wd, exist_ok=True)

    def tool(self, stage, cmd, logname, ok=(0,)):
        """Run one of the plugin's helper programs; returns (exit code, last line). Codes outside `ok` stop the run."""
        try:
            return 0, self._run(stage, cmd, logname)
        except StepFailed:
            rc = self.last_rc
            if rc in ok: return rc, open(self.p(logname)).read().strip().splitlines()[-1:] and open(self.p(logname)).read().strip().splitlines()[-1] or ''
            raise

    def _run(self, stage, cmd, logname, on_line=None):
        if self.cancel.is_set(): raise Cancelled()
        with open(self.p(logname), 'w') as log:
            flags = dict(creationflags=0x08000000) if os.name == 'nt' else {}     # no console window on Windows
            self.proc = subprocess.Popen(cmd, cwd=self.wd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, **flags)
            stop = threading.Event()
            def watch():
                while not stop.wait(0.2):
                    if self.cancel.is_set():
                        try: self.proc.kill()
                        except Exception: pass
                        return
            threading.Thread(target=watch, daemon=True).start()
            last = ''
            for line in self.proc.stdout:
                log.write(line); log.flush()
                line = line.rstrip()
                if line:
                    last = line
                    if on_line: on_line(line)
            rc = self.proc.wait(); stop.set(); self.proc = None
        if self.cancel.is_set(): raise Cancelled()
        self.last_rc = rc
        if rc != 0: raise StepFailed(f'{stage} stopped with an error: {last or "no message"} (log: {self.p(logname)})')
        return last

    # ---- steps ----
    def export(self, board, options=None):
        """board: a saved .kicad_pcb with its .kicad_pro beside it. Returns meta (see board_export.py)."""
        self.stats.update(phase='READ')
        self.say('read', 'Reading the board', None)
        optf = self.p('options.json'); json.dump(options or {}, open(optf, 'w'))
        last = self._run('Reading the board', [pcbnew_python(), os.path.join(HERE, 'board_export.py'), board,
                                              self.p('problem.json'), self.p('meta.json'), optf], 'export.log')
        self.meta = json.load(open(self.p('meta.json')))
        self.stats.update(total=self.meta['counts']['nets'])
        self.say('read', last, None)
        return self.meta

    def route(self, max_it=60, extra=()):
        """The grid router. Returns its summary line."""
        exe = os.path.join(bin_dir(), 'routeralg' + ('.exe' if os.name == 'nt' else ''))
        def on_line(line):
            m = re.match(r'signals round\s+(\d+):\s+(\d+) nets in conflict', line)
            if m:
                k = int(m.group(1))
                self.stats.update(round=k, conflict=int(m.group(2)))
                self.say('route', f'Round {k}: {m.group(2)} nets still in conflict', min(0.9, k / max_it))
            elif line.startswith(('negotiation', 'polish', 'pull-tight', 'push', 'shove', 'unwall', 'ground', 'grid ')):
                self.say('route', line.split('  ')[0][:90], 0.95 if line.startswith(('polish', 'pull-tight', 'ground')) else None)
        self.stats.update(phase='ROUTE', round=0, rounds=max_it, conflict=None, routed=None, left=None, pieces=None,
                          length=None, vias=None, unconnected=None, findings=None)
        self.say('route', 'Routing', 0.0)
        self.gave_up = None
        try:
            last = self._run('The router', [exe, 'problem.json', 'result_grid.json', 'mask_grid.bin', f'max_it={max_it}', *extra],
                             'route.log', on_line)
        except StepFailed:
            if self.last_rc != 5: raise
            # the router gave the size up (option pace): the conflicts were not coming down and are spread over the board
            text = open(self.p('route.log')).read()
            m = re.search(r'conflict groups: (\d+) net\(s\) in conflict in (\d+) group', text)
            self.gave_up = (int(m.group(1)), int(m.group(2))) if m else (0, 0)
            last = next((l for l in reversed(text.splitlines()) if l.startswith('gave up')), 'gave up')
            self.stats.update(conflict=self.gave_up[0])
            self.say('route', last[:160], 1.0)
            return last
        self.result = self.p('result_grid.json'); self.mask = self.p('mask_grid.bin')
        m = re.search(r'routed (\d+) of (\d+) signal nets, (\d+) mm of track in (\d+) segments, (\d+) vias', last)
        if m:
            a, b, mm, seg, vias = map(int, m.groups())
            self.stats.update(routed=a, total=b, left=b - a, length=mm, pieces=seg, vias=vias, conflict=None,
                              rounds_used=self.stats.get('round'), grid_open=None, stragglers=None)
        self.say('route', last, 1.0)
        return last

    def finish(self, arcs=1.0, extra=()):
        """The gridless finishing step on the router's result. Returns its summary line."""
        exe = os.path.join(bin_dir(), 'finish' + ('.exe' if os.name == 'nt' else ''))
        self.stats.update(phase='FINISH', round=None)
        self.say('finish', 'Finishing: pulling tracks tight, closing leftover nets', None)
        args = ([f'arcs={arcs}'] if arcs and arcs > 0 else []) + list(extra)
        strag = []
        def on_line(l):
            m = re.match(r'in: .* (\d+) net\(s\) open', l)
            if m:      # signal nets the grid router left to the finisher
                self.stats.update(grid_open=int(m.group(1)))
                strag.extend(n.strip().strip('"') for n in l[l.rfind('[') + 1:l.rfind(']')].split(',') if n.strip())
            m = re.match(r'\s*(\S+): (\d+) surface pad\(s\) had no via, (\d+) given one', l)
            if m: strag.append(f'{m.group(1)} ({m.group(3)} of {m.group(2)} pads given a via late)')
            m = re.match(r'\s*(\S+): (routed|closed|still open)', l)
            if m and m.group(1) not in strag: strag.append(m.group(1))
            self.stats.update(stragglers=', '.join(strag) if strag else 'none')
            self.say('finish', l.strip()[:90], None)
        last = self._run('The finishing step', [exe, 'problem.json', 'result_grid.json', 'mask_grid.bin', 'result.json', 'mask.bin', *args],
                         'finish.log', on_line)
        self.result = self.p('result.json'); self.mask = self.p('mask.bin')
        m = re.search(r'out: (\d+) mm of signal track in (\d+) segments, (\d+) vias, (\d+) net', last)
        if m:
            mm, seg, vias, left = map(int, m.groups())
            tot = self.stats.get('total') or 0
            self.stats.update(length=mm, pieces=seg, vias=vias, left=left, routed=tot - left)
        self.say('finish', last, 1.0)
        return last

    def check(self, board, result=None, replace=True, stitch=True, keep=None):
        """Route a copy of the saved board with the result and let KiCad's rule check count what is wrong.
        Returns dict(unconnected, violations, by_type, routed_copy, removed_vias). `keep`: also copy the routed board there."""
        result = result or self.result
        out = self.p('routed_copy.kicad_pcb')
        pro = os.path.splitext(board)[0] + '.kicad_pro'
        if os.path.exists(pro): shutil.copy(pro, self.p('routed_copy.kicad_pro'))
        self.stats.update(phase='CHECK', round=None)
        self.say('check', 'Checking rules with KiCad', None)
        self._run('Writing the routed copy', [pcbnew_python(), os.path.join(HERE, 'apply_file.py'), board, result, self.p('meta.json'), out,
                                              f'replace={int(replace)}', f'stitch={int(stitch)}'], 'apply.log')
        res = dict(unconnected=None, violations=None, by_type={}, routed_copy=out, removed_vias=[])
        if os.path.exists(self.p('removed_vias.json')): res['removed_vias'] = json.load(open(self.p('removed_vias.json')))
        cli = kicad_cli()
        if cli:
            rep = self.p('drc.json')
            self._run("KiCad's rule check", [cli, 'pcb', 'drc', '--severity-all', '--format', 'json', '-o', rep, out], 'drc.log')
            d = json.load(open(rep))
            res['unconnected'] = len(d.get('unconnected_items', []))
            res['violations'] = len(d.get('violations', []))
            self.stats.update(unconnected=res['unconnected'], findings=res['violations'],
                              faults=sum(n for k, n in res['by_type'].items() if k in ROUTING_FINDINGS))
            for v in d.get('violations', []): res['by_type'][v.get('type', '?')] = res['by_type'].get(v.get('type', '?'), 0) + 1
            # where the open connections are, for the report (sheet coordinates, mm)
            # where the faults are (sheet coordinates, mm): what a local perturbation works around
            res['fault_at'] = [[it['pos']['x'], it['pos']['y']] for u in d.get('unconnected_items', []) + [v for v in d.get('violations', []) if v.get('type') in ROUTING_FINDINGS]
                               for it in u.get('items', []) if it.get('pos')]
        if keep:
            shutil.copy(out, keep)
            if os.path.exists(pro) and not os.path.exists(os.path.splitext(keep)[0] + '.kicad_pro'):
                shutil.copy(pro, os.path.splitext(keep)[0] + '.kicad_pro')
        json.dump(res, open(self.p('check.json'), 'w'), indent=1)
        return res


# KiCad's findings that a route can cause. Others (a footprint that differs from its library, silkscreen,
# courtyards, text sizes, starved thermals ...) are shown but do not make a route imperfect.
ROUTING_FINDINGS = {'clearance', 'shorting_items', 'tracks_crossing', 'track_dangling', 'via_dangling', 'hole_clearance',
                    'hole_to_hole', 'hole_near_hole', 'drill_out_of_range', 'copper_edge_clearance', 'edge_clearance', 'track_width',
                    'track_angle', 'track_segment_length', 'annular_width', 'via_diameter', 'items_not_allowed', 'unconnected_items',
                    'connection_width', 'isolated_copper'}


def faults(res):
    """Faults as the squeeze loop counts them: unconnected items and the rule findings a route can cause."""
    if res.get('unconnected') is None: return None
    return res['unconnected'] + sum(n for k, n in res['by_type'].items() if k in ROUTING_FINDINGS)


def assess(stats, res):
    """A plain verdict on how hard this board size was, from what the run measured."""
    f = faults(res)
    if f is None: return 'Not checked (kicad-cli not found).'
    used, most, rescued = stats.get('rounds_used') or 0, stats.get('rounds') or 60, stats.get('grid_open') or 0
    share = used / most
    if f == 0:
        if share <= 0.5 and rescued == 0:
            return f'This size was easy (settled in {used} of {most} rounds, no net needed rescuing): a smaller board will most likely route.'
        if share <= 0.85 and rescued <= 3:
            return (f'This size routed with some effort ({used} of {most} rounds'
                    + (f', {rescued} net(s) closed by the finishing step' if rescued else '') + '): a smaller board may still route.')
        return (f'This size was tight ({used} of {most} rounds'
                + (f', {rescued} net(s) closed by the finishing step' if rescued else '') + '): it is probably close to the smallest.')
    if f <= 4: return f'Nearly: {f} fault(s) left. A local perturbation of the parts near them would probably clear this size.'
    if f <= 12: return f'{f} faults left: this size is hard for this placement. It needs a whole-board perturbation, or a larger board.'
    return f'{f} faults left: this board is too small for this placement.'


def summary_line(res):
    if res.get('unconnected') is None: return 'KiCad check not run (kicad-cli not found)'
    t = ', '.join(f'{n} {k}' for k, n in sorted(res['by_type'].items()))
    return f"KiCad check: {res['unconnected']} unconnected, {faults(res) - res['unconnected']} routing faults; all findings: {res['violations']}" + (f' ({t})' if t else '')


# ---------- result file -> tracks and vias in sheet coordinates ----------
def _tidy_ends(n, eps=0.03):
    """The corner rounding of the finishing step can leave a track ending a few thousandths of a millimetre
    beside the end of the track it joins. The copper overlaps (tracks are far wider), but KiCad reports a
    dangling track. Here an end that lies within `eps` mm of another track's end or a via of the same net
    (same layer for a track) is put exactly on it. Only straight end pieces are moved, never an arc."""
    anchors = [(tuple(v[:2]), None, None) for v in n['vias']]
    anchors += [(tuple(tr['pts'][e]), id(tr), tr['layer']) for tr in n['tracks'] for e in (0, -1)]
    for tr in n['tracks']:
        for e in (0, -1):
            q = tr['pts'][e]
            m = tr.get('mid')
            if m and m[0 if e == 0 else len(tr['pts']) - 2]: continue
            for pt, owner, layer in anchors:
                if owner == id(tr) or (layer is not None and layer != tr['layer']): continue
                d = ((q[0] - pt[0]) ** 2 + (q[1] - pt[1]) ** 2) ** 0.5
                if 1e-7 < d < eps:
                    tr['pts'][e] = [pt[0], pt[1]]; break


def items(result_file, meta, stitch=True, drop=()):
    """The result as plain items, ready for either way into KiCad (file or live):
    dict(kind='track'|'arc'|'via', net, layer (index 0 = front), a, b, mid, w, d, drill), mm on the sheet.
    `drop`: positions of ground vias to leave out (those the check found to join nothing)."""
    res = json.load(open(result_file))
    ox, oy = meta['offset']
    real = lambda n: meta['names'].get(n, n)
    via_d = res['via_d']; drill = res.get('via_drill', round(via_d / 2, 3))
    out = []
    P = lambda q: (round(q[0] + ox, 6), round(q[1] + oy, 6))
    for n in res['nets']:
        net = real(n['name'])
        _tidy_ends(n)
        for tr in n['tracks']:
            mids = tr.get('mid') or [None] * len(tr['pts'])
            for a, b, mid in zip(tr['pts'], tr['pts'][1:], mids):
                if abs(a[0] - b[0]) < 1e-7 and abs(a[1] - b[1]) < 1e-7: continue
                out.append(dict(kind='arc' if mid else 'track', net=net, layer=tr['layer'], a=P(a), b=P(b),
                                mid=P(mid) if mid else None, w=tr.get('w', n['width'])))
        for v in n['vias']:      # each net's own via (its net class's size)
            out.append(dict(kind='via', net=net, a=P(v), d=n.get('via_d', via_d), drill=n.get('via_drill', drill)))
    # stitching vias join the ground zones; without zones on two layers they would join nothing
    if stitch and meta.get('ground_special') and len(meta.get('ground_zone_layers', [])) >= 2:
        gnd = next((n for n in res['nets'] if n['name'] == 'GND'), {})
        for v in res.get('stitch', []):
            out.append(dict(kind='via', net=meta['ground'], a=P(v), d=gnd.get('via_d', via_d), drill=gnd.get('via_drill', drill), stitch=True))
    if drop:
        gone = {(round(x, 4), round(y, 4)) for x, y in drop}
        out = [it for it in out if not (it['kind'] == 'via' and it['net'] == meta.get('ground') and (round(it['a'][0], 4), round(it['a'][1], 4)) in gone)]
    return out
