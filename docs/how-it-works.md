# How it works

This is the technical side of the Place and Route Plugin for KiCad. For installing and using it, see the
[README](../README.md).

## The pipeline

Each action is a chain of separate programs. That way nothing freezes KiCad, and Stop takes effect at once.

1. **Read.** KiCad saves a *copy* of the open board into a work folder, through the KiCad API. The board on screen
   and its file are not touched. `plugin/board_export.py` reads the copy with KiCad's `pcbnew` module and writes
   the routing problem: outline, layers, pads with their exact shapes, nets, the rules (see the README's "Rules
   taken from your board"), planes and keep-outs. `plugin/parts_export.py` writes the placement problem: every
   footprint in each of its four rotations (courtyard and pads), where the parts are now, which parts are held,
   and the placer's rules.
2. **Place** (`place`, Rust): simulated annealing over positions and quarter turns. It is followed by legalising
   (no courtyard overlaps, held parts where they belong) and a last pass for small parts.
3. **Route** (`routeralg`, Rust): the grid router.
4. **Finish** (`finish`, Rust): the gridless finishing step.
5. **Check.** `plugin/apply_file.py` builds a routed copy of the board, and `kicad-cli pcb drc` checks it. Ground
   vias that join nothing are left out.
6. **Update.** The tracks, vias and arcs, or the new part positions, outline and zones, go into the open board as
   one undo step through the KiCad API, and the zones are refilled.

The shrink loop (`plugin/shrink.py`) repeats steps 3 to 6 at smaller sizes. It uses `adjust` (Rust) to move the
parts between sizes.

## The grid router (`src/router.rs`)

- **Grid.** 0.1 mm by default, on every copper layer that is not a plane. Pads are rasterised from their exact
  shapes (as polygons from KiCad), widened by the clearance and half the
  track width.
- **Negotiated congestion (PathFinder).** In each round every net is routed by A* search over the grid, with eight
  directions and vias between layers. Cells used by more than one net get a present-sharing cost and a history
  cost that grows each round they stay contested. Over the rounds nets learn to stay out of contested places.
  The negotiation ends when no cell is shared, or after 10 rounds without gain, or when the fall of the conflict
  count is too slow to reach zero by the round limit.
- **Push and shove.** When a net is walled in, it may pass through other nets' tracks at a cost. Those nets are
  ripped up and routed again.
- **Neck-down.** Next to fine-pitch pads a track narrows to the smallest width the rules allow, for the length it
  needs to leave the pad.
- **Hole spacing.** Vias keep the hole-to-hole clearance from drilled holes as well as copper clearance.
- **Ground.** Ground is routed late. Each surface ground pad gets a via beside it to the pour, the negotiation is
  re-run around those vias, and thermal spokes are kept free.
- **Planes.** A net with a plane on an inner layer gets a via per pad instead of tracks.
- **Net class rules.** Each net has its class's width, clearance and via. Occupancy is kept per pair of half
  width and clearance, and between two nets the larger clearance counts.
- **Via groups.** A wide track changes layer through several vias in parallel (count from the track's copper
  section against one via's plated wall). The search treats the group as one fat via: a disc that holds them all
  must be clear on every layer.
- **Pull-tight.** After the negotiation each track is shortened within its corridor.
- **Warm start.** The router can start from kept tracks (`warm=`) and route only the nets that changed. The shrink
  loop uses this so that a perturbation re-routes only the nets near a fault.

## The finishing step (`src/finish.rs`)

The finishing step works on exact geometry instead of the grid:

- **Any-angle pull-tight.** Track corners are cut as far as exact clearances allow, so tracks are shorter and
  cleaner than the grid's 45° steps.
- **Leftover nets.** A net the grid router left open is routed with a gridless search, pushing other nets' tracks
  aside where needed. This search is limited to 150 s per route.
- **Late supply vias.** Supply pads that had no room for their via get one.
- **Arcs.** Corners are rounded into arcs up to the radius set in the window.

## The placer (`src/place.rs`)

Simulated annealing over the free parts' positions and quarter turns. The score adds:

- **Connection length**: the half-perimeter of each net's bounding box. Nets with a plane are left out.
- **Crowding**: a penalty for many connections crossing one place.
- **Crossings**: each crossing between the straight lines of two connections costs a fixed length, so a bus whose
  order is reversed between two chips is seen as a knot.
- **Side**: a connection that leaves a fine-pitch pin row towards the inside of its chip costs the distance its
  other end lies behind the row.
- **Decoupling**: a capacitor between a supply and ground is tied to one supply pin of a chip.
- **Rule breaks**: courtyard overlaps, parts outside the board, parts in a clear lane in front of a fine-pitch
  pin row, big parts in a held part's strip.

When held parts have connections, the weights for side and crossings are lowered. The held parts
already fix much of the layout, and full weights pushed connected parts into knots round them.

**Held parts.** Locked footprints and corner parts keep their distance from a corner. Edge parts keep their distance
from an edge and their rotation, and may only move along the edge. The rule that keeps big parts out of a held
part's strip is checked at every size, because the share of the edge a held part covers grows as the board shrinks.

**Clear lanes.** In front of each fine-pitch pin row (pitch up to 1 mm, at least 6 pins) a lane is kept free of other
parts. Its depth is a base plus a share of the row's pins that are in use, up to a maximum. Place uses deep lanes.
The shrink loop starts shallower, and makes them shallower again when the parts stop fitting, down to a floor of
twice the via size plus clearance.

**Warped shrinking.** When the board shrinks, the parts' positions are mapped, not scaled alike. The coverage of
each 0.5 mm column and row by courtyards is measured. The size difference is taken from each column and row in
proportion to its emptiness, and no column gives up more than 70% of its width. The crowded middle keeps its room
and the empty margins go first. If the map cannot be made, plain scaling is used.

## The shrink loop (`plugin/shrink.py`, `src/bin/adjust.rs`)

- **Scale** by the step, automatic (8%, 5% or 3% after an easy, fair or hard route) or fixed. A large step that fails
  is not perturbed. The size goes back and the step drops to 3%.
- **Fit.** If the parts do not fit after scaling, the clear lanes go a notch shallower (x 0.75) and it is tried
  again. Only after that are the parts compacted (`adjust mode=compact`).
- **Perturbation** after a route with faults, in this order:
  1. route again from the kept tracks with the exits of open pins guarded;
  2. lift the kept tracks of every net within 6 mm of a fault and route them again, with no part moved;
  3. let small parts (at most 12 pads) within 4, 6, 9 and 13 mm of the faults move (`adjust mode=local`), with
     the tracks near the faults lifted.

  A size is given up after 3 perturbations in a row without fewer faults, or at once when its first route is far
  off: more than 8 separate conflict groups, or conflicts spread over more than a fifth of the board.
- **Edge pushes** (`adjust mode=slide`) when scaling ends. For all four edges, the largest push from 1 mm upwards
  that needs at most 15% of the nets routed again is worked out, and the edge that gains most area goes first.
  Three ways are tried: push only, step aside then push, and a block pushed as one whose tracks move with it. The
  legal result that disturbs the fewest pins is used. Kept tracks are carried over to the new size, so only the
  moved parts' nets are routed.
- **Perfect** = no unconnected items and no routing finding from `kicad-cli pcb drc`.

## Files in a run's work folder

| File | What it is |
|---|---|
| `run.log` | Every message of the run, with the time, and `[diag]` lines after each route and check. |
| `runN/` | One cycle: the problem, `route.log` (every router round), the result, `drc.rpt`. |
| `problem.json` | The routing problem written by `board_export.py`. |
| `parts.json`, `placement.json`, `rules.json` | The placement problem written by `parts_export.py`. |
| `result.json`, `mask.bin` | The router's tracks and vias, and the mask of where ground vias fit. |

## Programs

All read and write JSON and take `key=value` options; each source file's header lists them.

| Program | Source | What it does |
|---|---|---|
| `routeralg` | `src/main.rs`, `src/router.rs` | Grid router. |
| `finish` | `src/bin/finish.rs`, `src/finish.rs` | Gridless finishing step. |
| `place` | `src/bin/place.rs`, `src/place.rs` | Placer (`score=1` scores a placement without moving anything). |
| `adjust` | `src/bin/adjust.rs`, `src/place.rs` | Moves placed parts: `mode=compact` (shrink), `mode=local` (perturbation), `mode=slide` (edge push). |

`cargo test --release` runs the placer's tests: held parts, sliding edge parts and their strip, scaling and
compaction.
