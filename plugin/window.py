# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""The plugin's window: a status panel (size, cycle, phase, round, counts), the settings with the action to
run (Place, Route, Place and route), and one Start / Stop button.

It uses tkinter, which comes with Python, so the plugin needs no GUI package of its own. The work runs in a
thread and in separate programs (pipeline.py), so neither this window nor KiCad freezes, and Stop ends
the running program at once.

The three loops the panel shows (owner's layout, 2026-12-10):
  Cycle  one complete attempt at the current board size: place or perturb, route, finish, check.
         Cycle 1 is the first route; later cycles are perturbations. (This first version only routes: 1.)
  Phase  where the cycle is: READ, ROUTE, FINISH, CHECK, UPDATE BOARD (later also PLACE, PERTURBATION).
  Round  the router's own rounds inside ROUTE.
Width and Height stand for the outer loop over board sizes.

The window does not know how the board gets in and out: that is the `backend` (route_action.py talks to the
running KiCad; FileBackend below works on a board file, for testing without KiCad)."""
import os, queue, shutil, tempfile, threading, time, traceback
import tkinter as tk
from tkinter import ttk
from tkinter import font as tkfont

import pipeline, shrink


class FileBackend:
    """Board in and out as files: reads `board`, writes the routed board to `out`. For tests and for use
    without a running KiCad."""
    title = 'file'

    def __init__(self, board, out):
        self.board, self.out = os.path.abspath(board), os.path.abspath(out)

    def snapshot(self, workdir):            # -> path of a saved copy of the board to work from
        return self.out if os.path.exists(self.out) and getattr(self, 'placed', False) else self.board

    def apply(self, run, a, label, stitch=True, drop=(), tracks=True):
        self.placed = not tracks
        shutil.copy(a['routed'] if tracks else a['board'], self.out)          # the checked, routed copy (or the placed board)
        return f'{label}: written to {self.out}'

    def done(self, best):
        return f'The result is in {self.out}' if best else None


def clock(sec):
    sec = int(sec)
    return f'{sec // 3600}:{sec % 3600 // 60:02d}:{sec % 60:02d}' if sec >= 3600 else f'{sec // 60}:{sec % 60:02d}'


class Window:
    # the status panel: (key, label) in groups
    ROWS = [[('width', 'Width'), ('height', 'Height')],
            [('cycle', 'Cycle'), ('phase', 'Phase'), ('round', 'Round'), ('progress', 'Cycle progress'), ('info', 'Info'), ('elapsed', 'Elapsed')],
            [('pieces', 'Tracks'), ('length', 'Track length'), ('vias', 'Vias')],
            [('routed', 'Nets routed'), ('left', 'Nets left'), ('stragglers', 'Stragglers')],
            [('check', 'KiCad check'), ('assess', 'Assessment')]]

    # 'keep' is Place and route without the placing: the parts start where they are, and the loop may still
    # shrink the board and move parts (the owner, 2026-12-11: as a tick box it was taken for the plain action)
    ACTIONS = [('place', 'Place'), ('route', 'Route (no part moves)'), ('both', 'Place and route'), ('keep', 'Route and shrink (parts as placed)')]
    VIA_OWN = "the board's own"
    # common via sizes, pad / hole in mm: JLCPCB's smallest on 4 layers, its smallest at no extra charge (as
    # recalled, not checked), and two roomier ones
    VIAS = ['0.45 / 0.2', '0.5 / 0.3', '0.6 / 0.3', '0.7 / 0.35', '0.8 / 0.4']

    def __init__(self, backend, auto=False, close_when_done=False):
        self.backend, self.auto, self.close_when_done = backend, auto, close_when_done
        self.q = queue.Queue()
        self.cancel = threading.Event()
        self.worker = None
        self.meta = None
        self.snapshot = None
        self.outcome = None
        self.loop = None
        self.smallest = None
        self.t0 = None              # start of the run in progress
        self.t_end = None
        self.info_text = 'Reading the board'
        self.assessment = '-'
        self.workdir = tempfile.mkdtemp(prefix='routeralg_')
        self.run = pipeline.Run(self.workdir, say=lambda s, t, f=None: self.q.put(('say', s, t, f)), cancel=self.cancel)

        r = self.root = tk.Tk()
        r.title('Place and Route 0.3.0')
        r.geometry('900x820')
        r.protocol('WM_DELETE_WINDOW', self.on_close)
        f = ttk.Frame(r, padding=10); f.pack(fill='both', expand=True)

        top = ttk.Frame(f); top.pack(fill='x')
        # ---- status panel ----
        st = ttk.LabelFrame(top, text='Status', padding=8); st.pack(side='left', fill='both', expand=True)
        bold = tkfont.nametofont('TkDefaultFont').copy(); bold.configure(weight='bold')
        self.val = {}
        row = 0
        for g, group in enumerate(self.ROWS):
            if g: ttk.Frame(st, height=8).grid(row=row, column=0); row += 1
            for key, label in group:
                ttk.Label(st, text=label + ':').grid(row=row, column=0, sticky='w', padx=(0, 12))
                v = tk.StringVar(value='-'); self.val[key] = v
                ttk.Label(st, textvariable=v, font=bold, wraplength=330, justify='left').grid(row=row, column=1, sticky='w')
                row += 1
        st.columnconfigure(1, weight=1)

        # ---- settings ----
        o = ttk.LabelFrame(top, text='Settings', padding=8); o.pack(side='left', fill='y', padx=(8, 0))
        self.v_finish = tk.BooleanVar(value=True); self.v_arcs = tk.StringVar(value='1.0')
        self.v_rounds = tk.StringVar(value='60'); self.v_replace = tk.BooleanVar(value=True)
        self.v_stitch = tk.BooleanVar(value=True); self.v_early = tk.BooleanVar(value=False)
        self.v_shrink = tk.StringVar(value='none'); self.v_step = tk.StringVar(value='automatic')
        # what Start does (the owner, 2026-12-11: one choice and one Start / Stop button in place of three buttons)
        self.v_action = tk.StringVar(value=self.ACTIONS[2][1])
        rw = ttk.Frame(o); rw.pack(anchor='w', pady=(0, 6))
        ttk.Label(rw, text='Action').pack(side='left')
        self.c_action = ttk.Combobox(rw, textvariable=self.v_action, values=[t for _, t in self.ACTIONS], width=30, state='readonly')
        self.c_action.pack(side='left', padx=4); self.c_action.bind('<<ComboboxSelected>>', lambda e: self.enable())
        self.only = {}                      # widget -> the actions it matters for; greyed out for the others
        rw = ttk.Frame(o); rw.pack(anchor='w')
        ttk.Label(rw, text='Shrink').pack(side='left')
        c = ttk.Combobox(rw, textvariable=self.v_shrink, values=['none', 'both', 'x', 'y'], width=6, state='readonly'); c.pack(side='left', padx=4)
        c.bind('<<ComboboxSelected>>', lambda e: self.enable()); self.only[c] = ('place', 'both', 'readonly')
        ttk.Label(rw, text='step').pack(side='left')
        c = ttk.Combobox(rw, textvariable=self.v_step, values=['automatic', '3', '5', '8'], width=9); c.pack(side='left', padx=4)
        self.only[c] = ('both', 'shrink'); ttk.Label(rw, text='%').pack(side='left')
        self.v_w = tk.StringVar(value=''); self.v_h = tk.StringVar(value=''); self.present = None
        rw = ttk.Frame(o); rw.pack(anchor='w', pady=(2, 0))
        ttk.Label(rw, text='Place on').pack(side='left')
        ttk.Entry(rw, textvariable=self.v_w, width=6).pack(side='left', padx=4); ttk.Label(rw, text='x').pack(side='left')
        ttk.Entry(rw, textvariable=self.v_h, width=6).pack(side='left', padx=4); ttk.Label(rw, text='mm').pack(side='left')
        b = ttk.Button(rw, text='Present size', width=11, command=lambda: self.present and (self.v_w.set(self.present[0]), self.v_h.set(self.present[1]))); b.pack(side='left', padx=4)
        for c in rw.winfo_children():
            if isinstance(c, (ttk.Entry, ttk.Button)): self.only[c] = ('place', 'both')
        # Place makes one placement (the owner, 2026-12-11: no test boards, no test route). More than one, the
        # best placed kept, only for experiments: route_action.py --tries N
        self.v_tries = tk.StringVar(value='1')
        self.v_prounds = tk.StringVar(value='50')
        # the loop's own limits (shrink.Loop): clear lanes that step down, and the smallest edge push worth a route
        self.v_lane = tk.BooleanVar(value=True); self.v_push = tk.StringVar(value='1.0')
        c = ttk.Checkbutton(o, text='Clear lanes get shallower\nwhen the parts stop fitting', variable=self.v_lane); c.pack(anchor='w', pady=(2, 0))
        self.only[c] = ('both', 'shrink')
        self.v_slide = tk.BooleanVar(value=False)
        c = ttk.Checkbutton(o, text='Locked connectors may slide\nalong their edge', variable=self.v_slide); c.pack(anchor='w', pady=(2, 0))
        self.only[c] = ('place', 'both', 'keep')
        rw = ttk.Frame(o); rw.pack(anchor='w', pady=(2, 0))
        ttk.Label(rw, text='Smallest edge push').pack(side='left')
        c = ttk.Entry(rw, textvariable=self.v_push, width=5); c.pack(side='left', padx=4); self.only[c] = ('both', 'shrink')
        ttk.Label(rw, text='mm').pack(side='left')
        # via size: empty = the board's own (its Default net class); else pad and hole in mm for every via the router makes
        # A choice of common sizes (pad / hole, mm); another size can be typed in the same form.
        self.v_via = tk.StringVar(value=self.VIA_OWN)
        rw = ttk.Frame(o); rw.pack(anchor='w', pady=(6, 0))
        ttk.Label(rw, text='Via').pack(side='left')
        self.c_via = ttk.Combobox(rw, textvariable=self.v_via, values=[self.VIA_OWN] + self.VIAS, width=22); self.c_via.pack(side='left', padx=4)
        self.only[self.c_via] = ('route', 'both')
        ttk.Label(rw, text='pad / hole, mm').pack(side='left')
        R = ('route', 'both')
        c = ttk.Checkbutton(o, text='Finishing step', variable=self.v_finish); c.pack(anchor='w', pady=(6, 0)); self.only[c] = R
        rw = ttk.Frame(o); rw.pack(anchor='w', pady=(2, 0))
        ttk.Label(rw, text='Round corners up to').pack(side='left')
        c = ttk.Entry(rw, textvariable=self.v_arcs, width=5); c.pack(side='left', padx=4); self.only[c] = R; ttk.Label(rw, text='mm').pack(side='left')
        rw = ttk.Frame(o); rw.pack(anchor='w', pady=(2, 0))
        ttk.Label(rw, text='Most routing rounds').pack(side='left')
        c = ttk.Entry(rw, textvariable=self.v_rounds, width=5); c.pack(side='left', padx=4); self.only[c] = R
        c = ttk.Checkbutton(o, text='Ground stitching vias', variable=self.v_stitch); c.pack(anchor='w', pady=(2, 0)); self.only[c] = R
        c = ttk.Checkbutton(o, text='Remove existing tracks and vias', variable=self.v_replace); c.pack(anchor='w', pady=(2, 0))
        c = ttk.Checkbutton(o, text='Show every routed cycle in the\nboard, not only perfect ones', variable=self.v_early); c.pack(anchor='w', pady=(2, 0)); self.only[c] = R

        self.rules = tk.StringVar(value='')
        ttk.Label(f, textvariable=self.rules, justify='left', wraplength=730).pack(anchor='w', pady=(8, 0))
        self.bar = ttk.Progressbar(f, maximum=1.0); self.bar.pack(fill='x', pady=6)
        lf = ttk.LabelFrame(f, text='Log', padding=4); lf.pack(fill='both', expand=True)
        self.log = tk.Text(lf, height=8, wrap='word', state='disabled')
        sb = ttk.Scrollbar(lf, command=self.log.yview); self.log['yscrollcommand'] = sb.set
        sb.pack(side='right', fill='y'); self.log.pack(side='left', fill='both', expand=True)
        b = ttk.Frame(f); b.pack(fill='x', pady=(8, 0))
        # one button: Start while idle, Stop while working (Stop keeps what is already in the board)
        self.b_go = ttk.Button(b, text='Start', width=10, command=self.on_go, state='disabled'); self.b_go.pack(side='left')
        self.hint = tk.StringVar(value=''); ttk.Label(b, textvariable=self.hint).pack(side='left', padx=10)
        ttk.Button(b, text='Close', command=self.on_close).pack(side='right')
        self.enable()

        self.t0 = time.time()
        self.spawn(self.read_board)
        r.after(100, self.pump)

    # ---- thread plumbing ----
    def spawn(self, fn):
        def wrap():
            try: fn()
            except pipeline.Cancelled: self.q.put(('done', 'CANCELLED', 'Stopped. Anything already put into the board stays there and can be undone in KiCad.'))
            except pipeline.StepFailed as e: self.q.put(('done', 'STOPPED', f'Stopped: {e}'))
            except Exception as e:
                self.q.put(('line', traceback.format_exc())); self.q.put(('done', 'STOPPED', f'Stopped by an error: {e}'))
        self.worker = threading.Thread(target=wrap, daemon=True); self.worker.start()

    def pump(self):
        try:
            while True:
                m = self.q.get_nowait()
                if m[0] == 'say':
                    _, stage, text, frac = m
                    self.info_text = text
                    # The bar shows how far the present cycle is, and only moves forward inside a cycle:
                    # placing or shrinking up to 10%, routing 10 to 70%, finishing to 85%, KiCad's check to 95%,
                    # the board update to 100%. During Place it is the share of the allowed rounds used.
                    span = dict(read=(0.0, 0.03), place=(0.03, 0.10), route=(0.10, 0.70), finish=(0.70, 0.85), check=(0.85, 0.95), apply=(0.95, 1.0))
                    if self.run.stats.get('phase') == 'PLACE': v = frac if stage == 'route' and frac is not None else None
                    else:
                        lo, hi = span.get(stage, (0.0, 0.0))
                        v = lo + (hi - lo) * (frac or 0.0)
                    key = (getattr(self.loop, 'cycle', None), self.run.stats.get('phase') == 'PLACE')
                    if key != getattr(self, 'bar_key', None): self.bar_key = key; self.bar['value'] = 0
                    if v is not None and v > float(self.bar['value']): self.bar['value'] = v
                    if not text.startswith('Round '): self.line(text)
                elif m[0] == 'line': self.line(m[1])
                elif m[0] == 'ready':
                    self.rules.set(m[1]); self.buttons('normal')
                    if self.meta:               # the board's own via size, named in the choice
                        r = self.meta['rules']; own = f"{self.VIA_OWN} ({r['via_d']:g} / {r['via_drill']:g})"
                        if self.v_via.get() == self.VIA_OWN: self.v_via.set(own)
                        self.c_via.config(values=[own] + self.VIAS)
                    if self.suggest and not self.v_w.get(): self.v_w.set(self.suggest[0]); self.v_h.set(self.suggest[1])
                    self.bar.stop(); self.bar.config(mode='determinate'); self.bar['value'] = 0
                    self.run.stats['phase'] = 'READY'; self.info_text = 'Choose an action and press Start'; self.t_end = time.time()
                    if self.auto: self.start(self.auto if isinstance(self.auto, str) else 'route'); self.auto = False
                elif m[0] == 'done':
                    self.outcome = m[2]
                    self.bar.stop(); self.bar.config(mode='determinate'); self.bar['value'] = 0
                    self.run.stats['phase'] = m[1]; self.info_text = m[2]; self.t_end = time.time(); self.line(m[2])
                    self.buttons('normal' if self.meta else 'disabled')
                    self.show(); print('; '.join(f'{k}={v.get()}' for k, v in self.val.items()), flush=True)
                    if self.close_when_done: self.root.after(300, self.root.destroy)
        except queue.Empty:
            pass
        self.show()
        self.root.after(200, self.pump)

    def show(self):
        """Fill the status panel from the run's numbers."""
        s, m = self.run.stats, self.meta
        n = lambda v, unit='': '-' if v is None else f'{v}{unit}'
        size = (self.loop.size if self.loop and self.loop.size else None) or (m['size'] if m else None)
        cyc = f'{self.loop.cycle} ({self.loop.what})' if self.loop and self.loop.cycle else '-'
        d = dict(width=n(size[0], ' mm') if size else '-', height=n(size[1], ' mm') if size else '-',
                 cycle=cyc, phase=s['phase'] or '-', info=self.info_text,
                 pieces=n(s['pieces']), length=n(s['length'], ' mm'), vias=n(s['vias']),
                 routed=n(s['routed']) + (f" of {s['total']}" if s['routed'] is not None and s['total'] else ''))
        d['round'] = f"{s['round']} of {s['rounds']}" if s['phase'] in ('ROUTE', 'PLACE') and s['round'] else '-'
        if s['phase'] in ('ROUTE', 'PLACE') and s['conflict'] is not None and s['left'] is None: d['left'] = f"{s['conflict']} still in conflict"
        else: d['left'] = n(s['left'])
        d['check'] = '-' if s['unconnected'] is None else f"{s['unconnected']} unconnected, {s['faults']} routing faults ({s['findings']} findings of all kinds)"
        d['elapsed'] = clock((self.t_end or time.time()) - self.t0) if self.t0 else '-'
        d['assess'] = self.assessment
        tot = s['total'] or 0
        if s['phase'] == 'ROUTE' and s['conflict'] is not None and s['left'] is None and tot:
            d['progress'] = f"{100 * max(0, tot - s['conflict']) // tot}% of nets settled"
        elif s['routed'] is not None and tot: d['progress'] = f"{100 * s['routed'] // tot}% of nets routed"
        else: d['progress'] = '-'
        d['stragglers'] = n(s['stragglers'])
        for k, v in d.items():
            if self.val[k].get() != v: self.val[k].set(v)

    def mode(self):
        """'place', 'route' or 'both'; with keep() true, 'both' starts from the present placement."""
        m = {t: k for k, t in self.ACTIONS}.get(self.v_action.get(), 'both')
        return 'both' if m == 'keep' else m

    def keep(self):
        return self.v_action.get() == self.ACTIONS[3][1]

    def busy(self):
        return bool(self.worker and self.worker.is_alive())

    def buttons(self, state):
        """state 'normal': idle with a board read (Start); 'disabled': no board yet; 'busy': working (Stop)."""
        self.b_go.config(text='Stop' if state == 'busy' else 'Start', state='disabled' if state == 'disabled' else 'normal')
        self.enable(state != 'busy')

    def enable(self, idle=None):
        """Settings that do not matter for the chosen action are greyed out; all of them while working."""
        if idle is None: idle = not self.busy()
        m = self.mode(); shrinking = self.v_shrink.get() != 'none'
        self.c_action.config(state='readonly' if idle else 'disabled')
        for w, need in self.only.items():
            on = idle and m in need and ('shrink' not in need or shrinking)
            if w is not self.c_via and m == 'both' and self.keep() and need == ('place', 'both'): on = False   # the size fields: no placing
            w.config(state=('readonly' if 'readonly' in need else 'normal') if on else 'disabled')
        self.hint.set({'place': 'Places the parts; no tracks.', 'route': 'Routes the placement as it stands; no part moves.',
                       'both': 'No placing: routes the parts where they are, then shrinks as set.' if self.keep() else 'Places the parts, then routes, shrinking as set.'}[m] if idle else 'Stop keeps what is already in the board.')

    def on_go(self):
        # one button for both: a second click within a second of Start is taken as a double click, not as Stop
        if self.busy():
            if time.time() - getattr(self, 't_go', 0) > 1.0: self.on_cancel()
        else: self.t_go = time.time(); self.start()

    def via_choice(self):
        """The via field -> (pad, hole) in mm, or None for the board's own. Accepts '0.6 / 0.3', '0.6/0.3', '0.6 0.3', or the pad alone."""
        t = self.v_via.get().strip().lower().replace('mm', '')
        if not t or t.startswith('the board'): return None
        v = [float(x) for x in t.replace('/', ' ').replace(',', ' ').split()]
        if len(v) == 1: v.append(round(v[0] / 2, 2))
        if len(v) != 2 or not (0 < v[1] < v[0]): raise ValueError
        return v[0], v[1]

    def work(self, mode, o):
        """One press of Place, Route, or Place and route. The board is read again from KiCad first, so
        changes made by hand since the last run are what is worked on."""
        self.runs = getattr(self, 'runs', 0) + 1
        self.run.set_dir(os.path.join(self.workdir, f'run{self.runs}'))
        self.run.stats.update(phase='READ', round=None, routed=None, left=None, pieces=None, length=None, vias=None,
                              unconnected=None, findings=None, stragglers=None, conflict=None)
        self.q.put(('say', 'read', 'Reading the board from KiCad', None))
        self.snapshot = self.backend.snapshot(self.run.wd)
        say, self.run.say = self.run.say, (lambda *a, **k: None)      # the board's summary is in the log already
        try: self.meta = self.run.export(self.snapshot, getattr(self, 'via_opt', None))
        finally: self.run.say = say
        if self.meta['counts']['tracks'] and not o['replace']:
            raise pipeline.StepFailed('the board already has tracks; tick "Remove existing tracks and vias" to go on')
        if mode == 'place': return self.place(o)
        if mode == 'route' or o['keep']:       # routing the placement as it stands: it must be a placement
            self.run.tool('Reading the parts', [pipeline.pcbnew_python(), os.path.join(os.path.dirname(os.path.abspath(__file__)), 'parts_export.py'),
                                                self.snapshot, self.run.p('parts.json'), self.run.p('p000.json'), self.run.p('rules.json')], 'parts.log')
            off = shrink.off_board(self.run.p('parts.json'), self.run.p('p000.json'))
            if off: raise pipeline.StepFailed(f"{', '.join(off[:8])}{' ...' if len(off) > 8 else ''} lie(s) off the board: nothing was routed. "
                                              'Move them onto the board, or press Place first.')
        if mode == 'route': return self.route(dict(o, shrink='none', move=False))
        if not o['keep']:
            best = self.place(o, then_route=True)
            if not best: return
        self.route(o)

    def line(self, text):
        self.log.config(state='normal'); self.log.insert('end', text.rstrip() + '\n'); self.log.see('end'); self.log.config(state='disabled')

    # ---- the work ----
    def read_board(self):
        self.snapshot = self.backend.snapshot(self.workdir)
        m = self.meta = self.run.export(self.snapshot)
        r = m['rules']
        planes = ', '.join(f"{n} on {m['layer_names'][l]}" for n, l in m['planes'].items()) or 'none'
        gnd = m['ground'] or 'none found'
        if m['ground'] and not m['ground_special']: gnd += ' (no zone: routed like any net)'
        txt = (f"Read from the board: {m['layers']} copper layers, {m['counts']['nets']} nets, {m['counts']['pads']} pads, "
               f"{m['counts']['tracks']} tracks and vias already there.  "
               f"Rules: clearance {r['clearance']} mm, tracks {', '.join(str(w) for w in m['widths'])} mm, "
               f"via {r['via_d']}/{r['via_drill']} mm, edge {r['edge']} mm.  Planes: {planes}.  Ground net: {gnd}.")
        for w in m['warnings']: txt += f'\nNote: {w}'
        self.suggest = None
        try:                                         # a relaxed size for Place to start on, shown for the user to change
            self.run.tool('Reading the parts', [pipeline.pcbnew_python(), os.path.join(os.path.dirname(os.path.abspath(__file__)), 'parts_export.py'), self.snapshot, self.run.p('parts.json'),
                                                self.run.p('p000.json'), self.run.p('rules.json')], 'parts.log')
            self.present = (m['size'][0], m['size'][1])
            self.suggest = shrink.start_size(self.run.p('parts.json'), *self.present)
            txt += f"\nThe board is {self.present[0]} x {self.present[1]} mm now; a relaxed size for Place to start on is {self.suggest[0]} x {self.suggest[1]} mm (change it above if you like)."
        except pipeline.StepFailed: pass
        self.q.put(('ready', txt))

    def start(self, mode=None):
        if self.busy(): return
        if mode and not (mode == 'both' and self.keep()): self.v_action.set(dict(self.ACTIONS)[mode])
        mode = self.mode()
        try:
            arcs = float(self.v_arcs.get() or 0); rounds = int(float(self.v_rounds.get() or 60))
            auto = self.v_step.get().strip().lower() in ('', 'automatic', 'auto')
            step = 0.97 if auto else 1 - float(self.v_step.get()) / 100
            push = max(0.5, float(self.v_push.get() or 1.0))
        except ValueError:
            self.info_text = 'The settings must be numbers.'; return
        os.environ['ROUTERALG_LOCK_SLIDE'] = '1' if self.v_slide.get() else '0'      # read by parts_export.py
        try: via = self.via_choice()
        except ValueError:
            self.info_text = 'The via must be pad / hole in mm, for example 0.6 / 0.3, the hole smaller than the pad.'; return
        opts = dict(finish=self.v_finish.get(), arcs=arcs, rounds=rounds, stitch=self.v_stitch.get(), early=self.v_early.get(),
                    shrink=self.v_shrink.get(), step=min(0.995, max(0.8, step)), auto_step=auto, slide_min=push,
                    lane_auto=self.v_lane.get(), via=via,
                    replace=self.v_replace.get(), keep=self.keep())      # read here: the working thread must not touch the window
        try: opts['size'] = (round(float(self.v_w.get()), 1), round(float(self.v_h.get()), 1)) if self.v_w.get() and self.v_h.get() else None
        except ValueError:
            self.info_text = 'The settings must be numbers.'; return
        try: opts['place_rounds'] = max(5, int(float(self.v_prounds.get() or 50)))
        except ValueError:
            self.info_text = 'The settings must be numbers.'; return
        self.via_opt = dict(via_d=via[0], via_drill=via[1]) if via else None
        try: opts['tries'] = max(1, int(float(self.v_tries.get() or 1)))
        except ValueError:
            self.info_text = 'The settings must be numbers.'; return
        self.loop = None
        self.cancel.clear()
        self.t0, self.t_end = time.time(), None
        self.assessment = '-'
        if mode == 'place' or (mode == 'both' and not opts['keep']):
            # every placing in this window is another arrangement (the placer's seed): pressing Start again
            # must not give the same placement back (the owner, 2026-12-11)
            opts['seed0'] = self.placings = getattr(self, 'placings', -1) + 1
        self.spawn(lambda: self.work(mode, opts))
        self.buttons('busy')

    def update_board(self, a, label, o):
        prev = self.run.stats.get('phase')
        self.run.stats.update(phase='UPDATE BOARD', round=None)
        self.q.put(('say', 'apply', 'Putting the result into the board', None))
        msg = self.backend.apply(self.run, a, label, stitch=o['stitch'], drop=a['res']['removed_vias'])
        if msg: self.q.put(('line', msg))
        self.run.stats.update(phase=prev)

    def place(self, o, then_route=False):
        """The Place action: fresh placements on test boards, each judged by a quick plain route in the
        background (router rounds; no finishing step, no KiCad check); the best one's part positions and
        board size go into the board (no tracks), as one undo step."""
        import types
        size = o.get('size') or tuple(self.meta['size'])
        def on_size(k, w, h): self.loop = types.SimpleNamespace(size=(w, h), cycle=k, what='placing', best=None)
        best, every = shrink.place_sized(self.run, self.snapshot, o['tries'], dict(o, quick=0), size, o['shrink'], on_size)
        if not best:
            self.q.put(('done', 'DONE', 'The parts did not fit, even on the largest size tried. Set a larger size and press Place again.')); return None
        w, h = best['meta']['size']
        self.loop = types.SimpleNamespace(size=(w, h), cycle=self.loop.cycle, what='placed', best=None)
        self.run.stats.update(phase='UPDATE BOARD', round=None, conflict=None)
        self.q.put(('say', 'apply', 'Putting the part positions into the board', None))
        msg = self.backend.apply(self.run, best, f"Place and route: placement {best['k']} at {w} x {h} mm", tracks=False)
        if msg: self.q.put(('line', msg))
        how = f"the best placed of {len(every)}" + (f", connection length {best['hpwl']:.0f} mm" if best.get('hpwl') else '')
        self.assessment = 'Placed; not routed yet. "Route and shrink (parts as placed)" or Route goes on from here.'
        self.snapshot = best['board']            # Place and route carries on from this placement
        self.meta = best['meta']; self.meta['counts']['tracks'] = 0
        text = (f"Placed at {w} x {h} mm" + (f", connection length {best['hpwl']:.0f} mm." if best.get('hpwl') else '.')) if len(every) == 1 else f"Test board {best['k']} of {len(every)} kept at {w} x {h} mm: {how}."
        if then_route:
            self.q.put(('line', text + ' Going on to route it.')); return best
        self.q.put(('done', 'DONE', text + ' The parts are placed; no tracks were kept. Choose "Route and shrink (parts as placed)" and press Start to go on.'))

    def route(self, o):
        """The place-and-route loop (shrink.py). Every perfect board goes into the board at once, so stopping
        keeps the last perfect one; with 'early' ticked every routed cycle is shown."""
        size = lambda a: f"{a['meta']['size'][0]} x {a['meta']['size'][1]} mm"
        last_shown = [None]
        def perfect(loop, a):
            self.assessment = pipeline.assess(a['stats'], a['res'])
            self.update_board(a, f'Place and route: perfect at {size(a)}', o); last_shown[0] = a['cycle']
        loop = self.loop = shrink.Loop(self.run, o, on_perfect=perfect)
        attempt0 = loop.attempt
        def attempt(*args, **kw):                      # every finished cycle: assessment, and the board if asked
            self.assessment = '-'
            a = attempt0(*args, **kw)
            self.assessment = pipeline.assess(a['stats'], a['res'])
            if a['faults'] and (o['early'] or loop.best is None and a['cycle'] == 1):
                self.update_board(a, f"Place and route: cycle {a['cycle']}, {a['faults']} fault(s) at {size(a)}", o); last_shown[0] = a['cycle']
            return a
        loop.attempt = attempt
        best, why = loop.go(self.snapshot)
        if best and last_shown[0] != best['cycle']: self.update_board(best, f'Place and route: perfect at {size(best)}', o)
        if best:
            self.run.stats.update(best['stats']); loop.size = best['meta']['size']; loop.cycle, loop.what = best['cycle'], 'the board kept'
            self.assessment = why
        msg = self.backend.done(best)
        if msg: self.q.put(('line', msg))
        for c, w, h, f, what in loop.history: self.q.put(('line', f'  cycle {c}: {w} x {h} mm, {f} fault(s), {what}'))
        self.q.put(('done', 'DONE', why))

    def on_cancel(self):
        self.cancel.set(); self.info_text = 'Stopping ...'; self.b_go.config(state='disabled')

    def on_close(self):
        self.cancel.set()
        self.root.destroy()

    def mainloop(self):
        self.root.mainloop()
        return self.outcome
