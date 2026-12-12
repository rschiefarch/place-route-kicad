#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
"""The "Place and route" button (KiCad IPC plugin entry point, see plugin.json).

KiCad starts this file in the plugin's own Python environment with KICAD_API_SOCKET and KICAD_API_TOKEN set.
It talks to the running KiCad through the `kipy` package (kicad-python):
  1. asks KiCad to save a COPY of the open board into a work folder (the board on screen and its file are
     not touched), and reads the copy (pipeline.py: board_export.py);
  2. runs the router and the finishing step as separate programs, with progress and Cancel (window.py);
  3. puts the tracks and vias into the open board as one undo step per update, and refills the zones.

For testing without KiCad:  python3 route_action.py --file board.kicad_pcb routed.kicad_pcb [--auto] [--place|--both] [--shrink both] [--slide] [--guide] [--stay]
"""
import json, os, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pipeline, window

HERE = os.path.dirname(os.path.abspath(__file__))


class KiCadBackend:
    """The open board in the running KiCad."""
    title = 'KiCad'
    BATCH = 400          # items per request, so no single request runs into the time limit

    def __init__(self):
        from kipy import KiCad
        self.kicad = KiCad(timeout_ms=120000)
        self.board = self.kicad.get_board()

    def snapshot(self, workdir):
        path = os.path.join(workdir, 'board_copy.kicad_pcb')
        self.board.save_as(path, overwrite=True, include_project=True)
        if not os.path.exists(path): raise pipeline.StepFailed('KiCad did not write the copy of the board.')
        pro = os.path.splitext(path)[0] + '.kicad_pro'
        if not os.path.exists(pro):          # the rules live in the project file: take the open project's
            try:
                d = self.board.document
                src = os.path.join(d.project.path, os.path.splitext(d.board_filename)[0] + '.kicad_pro')
                if os.path.exists(src):
                    import shutil; shutil.copy(src, pro)
            except Exception:
                pass
        return path

    def apply(self, run, a, label, stitch=True, drop=(), tracks=True):
        """`_apply`, waiting while KiCad is busy (a dialog open, a drag in progress, a long redraw): KiCad then
        refuses every request, and a long run must not be lost to that. Tried for five minutes."""
        import time
        for k in range(100):
            try: return self._apply(run, a, label, stitch, drop, tracks)
            except Exception as e:
                if 'busy' not in str(e).lower() or k == 99: raise
                run.say('apply', 'KiCad is busy (a dialog open or something being dragged?): waiting to update the board', None)
                time.sleep(3)

    def _apply(self, run, a, label, stitch=True, drop=(), tracks=True):
        """Bring the open board to attempt `a` of the loop (shrink.py): parts, outline and zones where the
        attempt's board file has them, its tracks and vias in place of whatever is there. One undo step."""
        from kipy.board_types import Track, ArcTrack, Via, Net, BoardLayer
        from kipy.geometry import Vector2, Angle
        meta = a['meta']
        nl = meta['layers']
        lid = [BoardLayer.BL_F_Cu] + [getattr(BoardLayer, f'BL_In{i}_Cu') for i in range(1, nl - 1)] + [BoardLayer.BL_B_Cu]
        nm = lambda mm: int(round(mm * 1_000_000))
        V = lambda q: Vector2.from_xy(nm(q[0]), nm(q[1]))
        VI = lambda q: Vector2.from_xy(int(q[0]), int(q[1]))
        nets = {}
        def net(name):
            if name not in nets: nets[name] = Net(name=name)
            return nets[name]
        new = []
        for it in (pipeline.items(a['result'], meta, stitch=stitch, drop=drop) if tracks else []):
            if it['kind'] == 'via':
                t = Via(); t.position = V(it['a']); t.diameter = nm(it['d']); t.drill_diameter = nm(it['drill'])
            else:
                t = ArcTrack() if it['kind'] == 'arc' else Track()
                t.start = V(it['a']); t.end = V(it['b'])
                if it['kind'] == 'arc': t.mid = V(it['mid'])
                t.width = nm(it['w']); t.layer = lid[it['layer']]
            t.net = net(it['net']); new.append(t)
        # where the parts, the outline and the zones are in the attempt's board file
        lf = os.path.join(a['dir'], 'layout.json')
        run.tool('Reading the layout', [pipeline.pcbnew_python(), os.path.join(HERE, 'layout_dump.py'), a['board'], lf], 'layout.log')
        lay = json.load(open(lf))
        b = self.board
        changed = []
        for f in b.get_footprints():
            want = lay['fps'].get(f.id.value)
            if not want: continue
            pos = VI(want['pos'])
            turn = abs(((f.orientation.degrees - want['deg']) + 180) % 360 - 180) > 0.01
            if turn or f.position.x != pos.x or f.position.y != pos.y:
                if turn: f.orientation = Angle.from_degrees(want['deg'])
                f.position = pos; changed.append(f)
        nfp = len(changed)
        for sh in b.get_shapes():
            want = lay['shapes'].get(sh.id.value)
            if not want: continue
            if want['kind'] == 'rect':
                if (sh.top_left.x, sh.top_left.y, sh.bottom_right.x, sh.bottom_right.y) == (*want['start'], *want['end']): continue
                sh.top_left = VI(want['start']); sh.bottom_right = VI(want['end'])
            else:
                if (sh.start.x, sh.start.y, sh.end.x, sh.end.y) == (*want['start'], *want['end']): continue
                sh.start = VI(want['start']); sh.end = VI(want['end'])
                if want['kind'] == 'arc': sh.mid = VI(want['mid'])
            changed.append(sh)
        for z in b.get_zones():
            want = lay['zones'].get(z.id.value)
            if not want: continue
            nodes = z.outline.outline.nodes
            if len(nodes) != len(want[0]) or all((n.point.x, n.point.y) == tuple(p) for n, p in zip(nodes, want[0])): continue
            for n, p in zip(nodes, want[0]): n.point = VI(p)
            changed.append(z)
        commit = b.begin_commit()
        try:
            old = list(b.get_tracks()) + list(b.get_vias())
            for k in range(0, len(old), self.BATCH): b.remove_items(old[k:k + self.BATCH])
            for k in range(0, len(changed), 50): b.update_items(changed[k:k + 50])
            for k in range(0, len(new), self.BATCH): b.create_items(new[k:k + self.BATCH])
            b.push_commit(commit, label)
        except Exception:
            try: b.drop_commit(commit)
            except Exception: pass
            raise
        moved = f', {nfp} parts moved, outline and zones to {meta["size"][0]} x {meta["size"][1]} mm' if changed else ''
        if not tracks:
            try: b.refill_zones(block=True, max_poll_seconds=120.0)
            except Exception: pass
            return f'{label}: {nfp} parts moved, existing tracks removed, one undo step'
        try: b.refill_zones(block=True, max_poll_seconds=120.0)
        except Exception as e: return f'{label}: {len(new)} tracks and vias put into the board{moved} (zones not refilled: {e}; press B in KiCad)'
        return f'{label}: {len(new)} tracks and vias put into the board as one undo step{moved}, zones refilled'

    def done(self, best):
        return 'The board in KiCad holds the result. It is not saved: look at it, then save or undo.'


def main():
    a = sys.argv[1:]
    mode = ('place' if '--place' in a else 'both' if '--both' in a else 'route') if '--auto' in a else False
    if a and a[0] == '--file':
        w = window.Window(window.FileBackend(a[1], a[2]), auto=mode, close_when_done='--auto' in a and '--stay' not in a)
        if '--shrink' in a: w.v_shrink.set(a[a.index('--shrink') + 1])
        if '--keep' in a: w.v_action.set(w.ACTIONS[3][1]); w.enable()
        if '--slide' in a: w.v_slide.set(True)
        if '--guide' in a: w.v_guide.set(True)
        if '--tries' in a: w.v_tries.set(a[a.index('--tries') + 1])
        print(w.mainloop()); return
    try:
        backend = KiCadBackend()
    except Exception as e:
        import tkinter as tk
        from tkinter import messagebox
        r = tk.Tk(); r.withdraw()
        messagebox.showerror('Place and Route', f'Could not reach the board in KiCad:\n\n{e}\n\n'
                             'Open a board in the PCB editor, and tick Preferences > Plugins > "Enable KiCad API".')
        return
    w = window.Window(backend, auto=mode)
    if '--shrink' in a: w.v_shrink.set(a[a.index('--shrink') + 1])      # for tests: preset the Shrink choice
    if '--slide' in a: w.v_slide.set(True)      # for tests: locked connectors may slide along their edge
    if '--guide' in a: w.v_guide.set(True)      # shrink steps follow the previous route
    if '--keep' in a: w.v_action.set(w.ACTIONS[3][1]); w.enable()
    if '--tries' in a: w.v_tries.set(a[a.index('--tries') + 1])      # for tests: the number of test boards
    w.mainloop()      # --auto: start routing without waiting for the button


if __name__ == '__main__':
    main()
