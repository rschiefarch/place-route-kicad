# Changelog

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
