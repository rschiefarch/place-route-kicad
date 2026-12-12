# Changelog

## 0.4.0 (2026-12-12)

- Wide net classes: supply stubs beside fine-pitch pins are written at the narrow width they were routed at (a
  0.6 mm supply class gave 93 clearance faults on the test board before), and stubs get their full width back
  wherever it fits.
- Vias in parallel: where a wide track changes layer the router places as many vias as the track's copper
  section needs (copper thickness from the board's stackup), with room kept for the whole group.
- Clearance, via size and via hole per net class (were the Default class's for every net). The via setting in
  the plugin's window is gone: the net classes say it.
- `Colocate` footprint field: a part is placed beside the part it names (a bypass capacitor beside one
  particular chip, a crystal beside its chip).
- Option, off by default: scale steps may follow the route of the previous size as a preference (a tick box in
  the window, `guide=1` on the command line). Steps are faster; tracks are somewhat longer.
- `test/via_groups.py`: counts the vias at every layer change of a routed board against the rule.
- Test bench (`test/`): three test boards, `run.sh`, `run_all.sh` and a report of times, cycles and results.
- `plugin/place_board.py`: the Place action from the command line.
- README: techniques, the idea behind the design, track widths, digital-logic scope.

## 0.3.0 (2026-12-12)

First public release, as the Place and Route Plugin for KiCad.

- Actions: Place; Route (no part moves); Place and route; Route and shrink (parts as placed).
- Shrink loop: automatic step, warped scaling that takes size from the emptiest columns and rows first, clear lanes
  that get shallower, perturbation near faults with kept tracks, edge pushes one edge at a time.
- Held parts: locked footprints (distance from their nearest corner), `Place` field for a corner or an edge
  (parts held to an edge slide along it), a tick box that lets locked connectors slide along their edge, and a
  clear strip along long held parts that big parts may not enter.
- Router: negotiated congestion on a 0.1 mm grid with exact pad shapes, push-and-shove, neck-down near fine-pitch
  pads, late ground with stitching, inner planes, any layer count. Gridless finishing step with any-angle
  pull-tight, leftover nets (limited to 150 s), and arcs.
- One package for KiCad 10 with the programs for Linux, macOS and Windows, each on x86-64 and ARM64. Tested on
  Linux x86-64 only.

Versions 0.1 and 0.2 were development versions and were not published.
