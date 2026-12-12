# Place and Route Plugin for KiCad

Version 0.3.0 · KiCad 10 · Linux, macOS, Windows (x86-64 and ARM64) · GPL-3.0-or-later

> This page describes the source in this repository. Some of it is newer than the 0.3.0 package on the Releases
> page: see [What is newer than the 0.3.0 package](#what-is-newer-than-the-030-package).

A KiCad plugin that places the parts of a board, routes it, and can make the board smaller step by step for as long
as every size still routes with no faults. It works on your open board in KiCad's PCB editor. Every result goes in
as one undo step, so you can always step back.

**Written as much as possible in RUST** &nbsp; <a href="https://www.youtube.com/watch?v=OFpMEtBTxHU"><img src="docs/images/written_in_rust.png" alt="Written as much as possible in RUST (video)" height="120" align="middle"></a>

![The four-copy test board (283 parts, 737 nets) placed, routed and shrunk to 123.9 x 109.9 mm, perfect](docs/images/quad_123.9x109.9_routed.png)

![A render of the four-copy test board at 131 x 117 mm](docs/images/render_131x117_hero.jpg)

**The idea behind it.** An optimally dense board can only be reached when placement and routing are done
together, over and over, each informing the other. Placement alone cannot know where tracks will need room;
routing alone cannot move a part that is in the way. Here every route is evidence about the placement:

- where a route fails, the parts round the fault are shown to be badly placed, so they are moved to make extra
  space and the board is routed again;
- where a route succeeds easily, the board has room to spare, so it is made smaller and parts close up the empty
  space;
- the loop repeats until no smaller board routes perfectly.

Placement and routing are therefore not two separate steps but one iterative process. This is the fundamental
concept of the design, and every technique below serves it.

**Made for digital logic.** The main aim is dense digital boards: chips, buses, supplies and their decoupling.
Analog boards are still as much art as science, and no great regard has been given to the extra concerns of
analog signals. Those include keeping sensitive nets short and away from noisy ones, ground return paths, guard
traces, star grounds, matched lengths, and separating analog and digital ground. The router treats every net
alike, apart from its net class's rules (track width, clearance, via) and the ground and plane handling. For
analog or mixed-signal boards, place the analog parts yourself and lock them. The plugin still routes every net,
so look over the analog routing when the run is over and re-route it by hand where it matters.

**No manual routing.** At the moment you cannot route some tracks by hand and have the plugin keep them. The
normal way of working is to shrink the board automatically to the smallest size that still routes, and on the
way parts move and the whole board is routed again many times; a track laid by hand would not survive the first
of those steps. So every run starts by removing the tracks and vias that are on the board, and routes all nets
itself. What you control instead is where parts are held (lock, `Place`, `Colocate`) and the rules of each net
class. Do your hand routing last, on the final board.

**The price is time.** Fine-grained iteration means many full routes. The engine is built to run on one core, so a
run can be left going for a long time without swamping your machine: you can keep working beside it. A small
board takes minutes to an hour. Large boards can take many hours, but they reach a good density. Stop the run
at any time and the last perfect board stays in KiCad.

What it does:

- **Place**: puts every free part on the board, near the parts it connects to, keeping supply capacitors next to
  their chip's supply pins and leaving room for tracks in front of fine-pitch pin rows. A part can name another
  part to be placed beside (`Colocate`).
- **Route**: routes every net, each with its net class's track width, clearance and via. Where a wide track
  changes layer it gets several vias in parallel. A grid router (negotiated congestion on a 0.1 mm grid, exact pad shapes,
  push-and-shove) is followed by a gridless finishing step that pulls tracks tight at any angle, closes nets the
  grid left open and can round corners into arcs.
- **Shrink**: after each perfect route the board is made smaller, and placed and routed again, until a size no longer
  routes. The last perfect board is what you keep.
- **Hold parts in place**: locked parts, parts held at a distance from a corner, and parts held to an edge that may
  slide along it. Connectors and mounting holes stay where your enclosure needs them while everything else moves.
- **Check**: each result is checked with KiCad's own design rule check before it goes into your board.

The engine (placer, router and finishing step) is written in Rust and ships inside the package as ready-built
programs. The plugin around it is Python.

**Status.** This is an early release, tested on a set of test boards with up to 283 parts and 737 nets. The test
boards in this repository have four copper layers (two for tracks, two planes); the engine was also run on
two-layer boards during development. It has not yet been used for a board that was ordered. Check every result yourself before you
order a board.

---

## Techniques

### Placement

Place puts every free part on the board in one pass of simulated annealing, then tidies up.

- **Starting size.** A relaxed board, in your outline's proportions, on which part courtyards cover about a third
  of the area (or 12 mm² per pad, whichever is larger). It leaves the router room. The shrink loop takes the size
  down later, once routes prove there is room to spare.
- **Annealing.** Parts move, swap and turn in quarter turns. A move is kept if it lowers the score, and sometimes
  even if it raises it, less often as the search cools. The score adds:
  - **connection length**: each net's bounding half-perimeter. Nets on a plane are left out, since they never get
    tracks;
  - **crowding**: many connections crossing one place;
  - **crossings**: every crossing between the straight lines of two connections costs a fixed length. A bus whose
    order is reversed between two chips is a knot that connection length alone does not see;
  - **side**: a connection that leaves a fine-pitch pin row towards the inside of its chip costs the distance its
    other end lies behind the row. Parts end up on the side of the chip their pins face;
  - **decoupling**: each capacitor between a supply and ground is tied to one supply pin of a chip and pulled next
    to it. Chips with the most pads are served first, one capacitor per supply pin. A part with a `Colocate`
    field is tied to the part it names instead;
  - **rule breaks**: overlapping courtyards, parts off the board, parts in a clear lane, big parts in a held part's
    strip.
- **Clear lanes.** In front of each fine-pitch pin row (pitch up to 1 mm, 6 pins or more) a lane is kept free of
  other parts, so tracks can leave the pins. At Place the lane is deep: 0.8 mm plus 2.4 mm times the share of the
  row's pins in use, at most 3.2 mm. In the shrink loop it is shallower (0.6 mm plus 1.8 mm times that share, at
  most 2.4 mm), so parts may close in once routes have shown the room.
- **Held parts.** Locked and corner parts stay at their distance from a corner. Edge parts keep their distance from
  an edge and slide only along it. When held parts are present, the big free parts are placed first, and a held
  part that runs along more than half an edge keeps big parts out of its strip. When held parts have connections,
  the side and crossing weights are lowered, because the held parts already fix much of the layout.
- **Tidy-up.** Legalising removes any overlap left with the smallest moves. A last pass then puts each small part
  (8 pads at most) on the best free spot within 8 mm of the pins it connects to.

### Routing

Routing runs in two steps, a grid router and a gridless finishing step, followed by KiCad's own check.

- **Grid router: negotiated congestion (PathFinder).** All copper layers that are not planes are covered by a
  0.1 mm grid, with pads rasterised from their exact shapes. In each round every net is routed by an A* search,
  with eight directions and vias, at the net's own track width, clearance and via size (between two nets the
  larger clearance counts). A cell used by more than one net costs more, and more again for every round it
  stays contested, so the nets learn to share the board out. Along the way:
  - **push and shove**: a walled-in net may pass through another net's track at a price, and that net is routed
    again;
  - **neck-down**: within 1 mm of its own pads a wide track may narrow to the smallest allowed width, and gets
    its full width back wherever that fits;
  - **via groups**: a wide track changes layer through several vias in parallel, and room for the whole group is
    kept during the search (see [vias in parallel](#wide-tracks-that-change-layer-vias-in-parallel));
  - **hole spacing**: drilled holes keep their hole-to-hole distance;
  - **late ground**: ground is routed last. Each surface ground pad gets a via to the pour, and the negotiation
    re-runs round those vias, with thermal spokes kept free. Nets with an inner plane get a via per pad;
  - **stopping**: the negotiation ends when no cell is shared, after 10 rounds without gain, or when the
    conflicts are not falling fast enough to reach zero within the round limit;
  - **pull-tight**: each track is shortened inside its corridor.
- **Finishing step (gridless).** On exact geometry, it pulls track corners tight at any angle and routes any net
  the grid left open with a free search, pushing other tracks aside if it must. It also gives late supply pads
  their vias and rounds corners into arcs. A wide net with via groups is left as the grid router laid it; if it
  is open, the finishing step may join it on one layer only.
- **Check.** A routed copy of the board is checked with `kicad-cli pcb drc`. Perfect means nothing unconnected and
  no finding that routing can cause.

#### Shrinking: scale, perturbation and edge push, and their order

With Shrink on, routing becomes a loop that makes the board smaller after every perfect route. It uses three
techniques, always in this order:

1. **Scale.** The whole board gets smaller by a step: 8% after an easy route, 5% after a fair one, 3% after a hard
   one. The parts keep their places relative to each other. The size difference is taken mostly from the
   emptiest columns and rows, so the crowded middle keeps its room. Held parts follow their corner or edge. If the
   parts no longer fit, the clear lanes get a notch shallower (x 0.75, down to a floor of twice the Default
   class's via pad plus clearance), and only then are the parts compacted. Route, check, and on success scale again.
2. **Perturbation**, when a route at some size has faults. Each step is tried in turn until the size is perfect:
   1. route again from the kept tracks, with the exits of the open pins guarded;
   2. lift the tracks of every net within 6 mm of a fault and route those again, with no part moved;
   3. let small parts (12 pads at most) within 4, then 6, 9 and 13 mm of the faults move, with the tracks near
      the faults lifted.

   Tracks away from the faults are kept, so these routes are quick. A size is given up after 3 perturbations in a
   row without fewer faults. It is also given up at once when its first route is far off: more than 8 separate
   conflict groups, or conflicts spread over a fifth of the board. A large scaling step that fails is not
   perturbed: the size goes back and the step drops to 3%.
3. **Edge push**, once scaling stops (the parts no longer fit, or a size is given up). Scaling keeps every part's
   neighbours, so a row of parts from edge to edge stops it even when there is free space beside the row. Edge
   pushes move one edge at a time:
   - for each of the four edges, the plugin works out the largest push, from 1 mm up, for which at most 15% of the
     nets must be routed again. The edge that gains the most area goes first;
   - three ways of pushing are tried: push only (parts in the way move straight in, each only as far as it must),
     step aside then push (a part at the edge jumps to the best free spot nearby), and a block pushed as one with
     its tracks. The legal result that disturbs the fewest pins is used;
   - every other part, and its tracks, stays exactly where it is, so only the moved parts' nets are routed;
   - faults go through the perturbation steps above. A push that fails is halved, down to the smallest edge push
     (1 mm by default), and then that edge is finished.

The run ends when no edge can be pushed any further. The last perfect board is the one in KiCad. If the board's
own size does not route at the start, the loop first grows it a step at a time (at most 8) until it does.

---

## Contents

- [Techniques](#techniques)
- [Install](#install) (and [what is newer than the 0.3.0 package](#what-is-newer-than-the-030-package))
- [Quick start](#quick-start)
- [The window](#the-window)
- [Actions](#actions)
- [Holding parts in place](#holding-parts-in-place)
- [Rules taken from your board](#rules-taken-from-your-board) (including [track widths](#track-widths-wider-tracks-for-some-nets) and [vias in parallel](#wide-tracks-that-change-layer-vias-in-parallel))
- [Shrinking](#shrinking)
- [Reading the result](#reading-the-result)
- [Command line](#command-line)
- [Limits of this version](#limits-of-this-version)
- [Building from source](#building-from-source)
- [Licence](#licence)

---

## Install

You need:

- **KiCad 10** (tested with 10.0.8).
- **Linux, macOS or Windows**, on x86-64 or ARM64. One package holds the programs for all six. Only Linux x86-64
  has been tested so far; macOS and Windows are built and packed the same way but have not been run. Please
  report what you find.
- A Python that has KiCad's `pcbnew` module. On macOS and Windows that is KiCad's own Python, found by itself. On
  Linux it is the system Python, which KiCad's Linux packages provide. If yours is elsewhere, set
  `ROUTERALG_PYTHON` to it.
- On Linux also `python3-venv`, `python3-pip` and `python3-tk`. On Ubuntu or Debian:

  ```bash
  sudo apt install python3-venv python3-pip python3-tk
  ```

Then:

1. Download `place-route-kicad-0.3.0.zip` from the
   [Releases page](https://github.com/rschiefarch/place-route-kicad/releases).
2. In KiCad's main window, open **Plugin and Content Manager**, press **Install from File...** and choose the zip.
3. Open **Preferences > Preferences > Plugins** and tick **Enable KiCad API**.
4. Restart KiCad. On the first start KiCad sets up the plugin's own Python environment and installs
   `kicad-python` into it. This can take a minute or two.

The **Place and route** button then appears on the PCB editor's top toolbar.

To remove the plugin, uninstall it in the Plugin and Content Manager.

### What is newer than the 0.3.0 package

The 0.3.0 package was built before these changes. Until the next release they are only in the source (see
[Building from source](#building-from-source)):

- vias in parallel where a wide track changes layer;
- clearance and via size per net class. The 0.3.0 package uses the Default class's clearance and via for every
  net, and has a **Via** setting in its window that is no longer there;
- the `Colocate` field;
- a fix for net classes wider than about 0.3 mm, which gave clearance faults beside fine-pitch pins in 0.3.0;
- `plugin/place_board.py` and the test bench in `test/`.

## Quick start

Try it on the demo board in [`examples/demo/`](examples/demo/) first:

1. Open `examples/demo/demo.kicad_pro` in KiCad and open its PCB. The 86 parts lie scattered and overlapping on a
   90 x 80 mm board. The four mounting holes are held to their corners. The two long headers are held to the top
   and left edges and may slide along them.
2. Press **Place and route** on the toolbar. The window opens and reads the board, which takes a few seconds.
3. Leave **Action** at *Place and route* and set **Shrink** to `both`.
4. Press **Start**. The parts are placed and the board is routed. Then the board shrinks step by step. Each
   perfect size goes into the board in KiCad as its own undo step, so you can watch the board get smaller.
5. Press **Stop** whenever you like. The last perfect board stays in KiCad. Without Stop, the run ends by itself
   when no smaller size routes.
6. Look at the board, run KiCad's own DRC if you like, then save. The plugin never saves your board.

[`examples/demo/routed/`](examples/demo/routed/) holds the result of one such run: perfect at 76.7 x 72.0 mm,
four copper layers.

For your own board: draw the board outline on Edge.Cuts, have all the footprints on the board (Update PCB from
Schematic), and set the net classes (track width, clearance, via) and zones you want. Lock or label the parts
that must stay put (see [Holding parts in place](#holding-parts-in-place)). Do not route anything by hand first:
the run removes existing tracks. Then press the button.

## The window

The window has a **Status** panel on the left, **Settings** on the right, a line with the rules read from your
board, a **Log**, and the **Start / Stop** and **Close** buttons. Settings that do not apply to the chosen action
are greyed out, and all settings are greyed out while a run is going.

### Settings

| Setting | Default | What it does |
|---|---|---|
| **Action** | Place and route | What to do: see [Actions](#actions). |
| **Shrink** | none | `none`: keep the board size. `both`: make the board smaller in both directions. `x` or `y`: only its width or only its height. With Place, this is also the direction the board may *grow* if the starting size does not route. |
| **step** | automatic | How much smaller each shrink step makes the board. *automatic* uses 8% after an easy route, 5% after a fair one, and 3% after a hard one and after the first size that fails. You can also choose a fixed 3, 5 or 8%. |
| **Place on W x H mm** | worked out from the parts | The board size Place starts from. It is a relaxed size: courtyards cover about a third of the board, in your outline's proportions. Type another size if you want. **Present size** puts your outline's own size back. |
| **Clear lanes get shallower when the parts stop fitting** | on | Place leaves a clear lane in front of fine-pitch pin rows, for the tracks that leave them. When the board shrinks and the parts no longer fit, these lanes get shallower step by step, down to a floor taken from your via and clearance rules. |
| **Locked connectors may slide along their edge** | off | Every locked footprint that has connections may slide along its nearest edge, as if it had `Place` = `edge`. Locked footprints with no connections, such as mounting holes, stay with their corner. See [Holding parts in place](#holding-parts-in-place). |
| **Smallest edge push** | 1.0 mm | When shrinking by scaling stops, the loop pushes one edge at a time inwards. A push smaller than this is not worth a route, and that edge is finished. |
| **Finishing step** | on | Runs the gridless finishing step after the grid router. Leave it on, except to see the grid router's result alone. |
| **Round corners up to** | 1.0 mm | The finishing step rounds track corners into arcs up to this radius. `0` keeps sharp 45° corners. |
| **Most routing rounds** | 60 | The most negotiation rounds the grid router may take on one route. The router usually stops earlier: after 10 rounds with no gain, or when the conflicts are clearly not falling fast enough. |
| **Ground stitching vias** | on | Adds stitching vias between ground pours on different layers. Applies only when the board has a ground zone. |
| **Remove existing tracks and vias** | on | Removes the board's present tracks and vias before routing. The plugin routes the whole board and cannot keep tracks laid by hand, so it will not start with this unticked if the board has tracks. Unticking it only protects you from losing them by mistake. |
| **Show every routed cycle in the board, not only perfect ones** | off | Also puts routes that still have faults into the board, each as its own undo step, so you can see what went wrong. |

### Status panel

| Line | Meaning |
|---|---|
| Width, Height | The board size being worked on. |
| Cycle | The number of the present attempt and its kind: first route, shrink step, perturbation (parts near faults moved), edge push. |
| Phase | READ, PLACE, GROW, SHRINK, PERTURBATION, ROUTE, FINISH, CHECK, UPDATE BOARD, then DONE, STOPPED or CANCELLED. |
| Round | The router's negotiation round within ROUTE. |
| Cycle progress | While routing: the share of nets no longer in conflict. Afterwards: the share of nets routed. |
| Info | What is happening now. |
| Elapsed | Time since Start. |
| Tracks, Track length, Vias | For the signal nets of the latest route. |
| Nets routed, Nets left | During ROUTE, "left" counts the nets still in conflict. |
| Stragglers | Nets that needed the finishing step's extra care. |
| KiCad check | Unconnected items and rule findings from KiCad's check of the routed board. |
| Assessment | A plain verdict on this size, for example "easy: a smaller board will most likely route", or "nearly: a local perturbation would probably clear it". |

## Actions

### Place

Places every free part afresh on a board of the size in **Place on**, and writes only the part positions, the
outline and the zones into your board, as one undo step. No tracks are made.

Where the parts go:

- Parts are pulled towards the parts they connect to, and the placer tries to keep the straight-line connections
  from crossing.
- A capacitor between a supply and ground is tied to one supply pin of a chip and placed next to it. Chips with the
  most pads are served first, one capacitor per supply pin.
- A part with a `Colocate` field is pulled beside the part it names.
- A connection that leaves a fine-pitch pin row towards the inside of the chip costs extra, so parts end up on the
  side of a chip that their pins face.
- Clear lanes are kept in front of fine-pitch pin rows, so tracks can leave the pins.
- A last pass moves each small part to the best free spot near the pins it connects to.
- Held parts stay where they are told to (see [Holding parts in place](#holding-parts-in-place)).
- Parts keep quarter-turn rotations only.

### Route (no part moves)

Routes the board as it is placed. No part moves and the board size does not change. If the first route has faults,
the plugin tries again: first from the tracks it kept, with the exits of the open pins guarded; then with the
tracks near each fault lifted and routed again.

### Place and route

Place, then route, then (with **Shrink** not `none`) the shrink loop. This is the main action. If a route has
faults, the parts near the faults are moved a little (a *perturbation*) and the board is routed again. See
[Shrinking](#shrinking).

### Route and shrink (parts as placed)

Like Place and route, but it starts from your own placement instead of placing afresh. Use it when you have placed
the parts yourself (or with an earlier Place) and want the board routed and made smaller from there.

### Start and Stop

**Start** runs the chosen action. While it runs the button becomes **Stop**. Stop ends the run at once. Every
program the run started is stopped, and whatever is already in your board stays there. **Close** closes the
window. Every change to the board is a separate undo step in KiCad (**Edit > Undo**, Ctrl+Z).

## Holding parts in place

By default every footprint is free: Place and the shrink loop may move it and turn it. There are three ways to hold
a part in place, and a fourth field, `Colocate`, that keeps a part beside another.

### 1. Lock it: fixed distance from its nearest corner

Lock the footprint in KiCad: select it, then right-click and choose **Locking > Lock**. A padlock shows on it.

A locked footprint is not moved by Place or by perturbations. While the board keeps its size it stays exactly where
it is. When the board shrinks, it keeps its distance from its nearest corner and travels with that corner. The
nearest corner is judged from the middle of the footprint's courtyard. Its rotation is kept.

Use it for mounting holes, and for connectors whose place is fixed relative to a corner.

### 2. A `Place` field: hold it to a corner or an edge

Give the footprint a field named `Place`:

1. Select the footprint and open its properties (press **E**, or double-click it).
2. In the fields table press **+** (Add field). Type `Place` as the name and one of the values below as the value.
3. Untick **Show** so the field is not printed on the board, and press **OK**.

You can also add the field to the symbol in the schematic. **Tools > Update PCB from Schematic** then copies it to
the footprint.

| `Place` value | What the part does |
|---|---|
| `corner` | Keeps its distance from its nearest corner, as a locked part does. |
| `corner-top-left`, `corner-top-right`, `corner-bottom-left`, `corner-bottom-right` | Keeps its distance from that corner. |
| `edge` | Held to its nearest edge: keeps its distance from that edge and its rotation, but may **slide along the edge** wherever placement and routing are best. |
| `edge-top`, `edge-bottom`, `edge-left`, `edge-right` | The same, held to that edge. |

A part with a `Place` field does not need to be locked. Lock it as well if you also want KiCad to stop you moving it
by hand. The `Place` field then decides what the plugin does.

Put an edge part where you want it before you start: at its distance from the edge, and turned the way it must face.
The plugin keeps that distance and that rotation, and chooses only the position along the edge.

### 3. The tick box: locked connectors slide

With **Locked connectors may slide along their edge** ticked, every *locked* footprint that has electrical
connections behaves as `Place` = `edge` for its nearest edge. Locked footprints with no connections (mounting
holes, fiducials) still stay with their corner. This is a quick way to say "these connectors must be on the board
edge, but I don't mind where along it", without editing fields. The window's log lists every held part and what it
does, for example "J22 (slides along the top edge)".

### A `Colocate` field: put a part beside another

Give a footprint a field named `Colocate` whose value is another part's reference (for example `U3`), the same
way as the `Place` field above. Place then pulls that part next to the one it names: its pad on a net the two
share is tied to the other part's pad on that net.

The main use is a **bypass capacitor for one particular chip**. Without the field, Place already hands every
supply-to-ground capacitor to a supply pin of some chip, one capacitor per pin, so they spread over the chips by
themselves. With `Colocate` = `U3` on a capacitor, that one goes to a supply pin of U3, and the rest are handed
out round it. The field works for any part, for example a crystal or a termination resistor beside its chip.

It is a pull, not a fixed distance: the part ends as close as the other parts and the clear lanes allow.

KiCad does not check the field: it is free text there. The plugin does: a `Colocate` that names a part the
board does not have stops Place with a message that names the footprint.

### Big parts keep out of a held part's strip

A held part (locked, corner or edge) that lies along an edge claims a strip of the board:

- it must lie within 3 mm of that edge;
- it must be longer than half the board along that edge. This is checked again at every board size.

The strip is as deep as the part and runs the whole length of the edge. A free part with a courtyard side over 8 mm
may not stand in that strip. If it did, it would sit in line with the held part, and the two together would set the
smallest size the board could shrink to. Small parts may still use the strip.

### Rule areas travel with their part

A rule area (keep-out) belongs to the part inside it, nearest its middle: a fiducial's clear area, or a keep-out
round a module. Failing that, it belongs to the part whose reference is a word of the area's name, for example
`FIDUCIAL_CLEAR_FID3` belongs to FID3. The area moves and turns with its part, and the placer keeps other parts out
of it. A rule area that belongs to no part stays where it is on the sheet.

## Rules taken from your board

The plugin reads everything from the board and its project file. There is nothing to set up for it separately.

| From your board | How it is used |
|---|---|
| Board outline (Edge.Cuts) | The routing area. It must be closed. Lines, arcs and rectangles can be shrunk. |
| Copper layer count | All copper layers are used for routing, except inner layers that are planes (below). |
| Net classes | Track width, clearance, via size and via hole of each net. A value a class leaves empty comes from the Default class. |
| Board design rules | Edge clearance, hole clearance, smallest clearance, smallest track width. |
| Physical stackup | Copper thickness, for the number of vias a wide track needs (below). 0.035 mm if the board has no stackup. |
| Footprint fields | `Place` holds a part to a corner or an edge; `Colocate` puts a part beside another (see [Holding parts in place](#holding-parts-in-place)). |
| Zones | A zone on an inner layer that covers most of the board makes its net a plane on that layer: its pads get a via to the plane instead of tracks. Zones on outer layers are refilled after routing. |
| Ground net | A net called `GND`, or a ground-like net with a zone. Each surface pad gets a via beside it to the ground pour, and stitching vias are added. This happens only if the board has a ground zone; otherwise ground is routed like any other net. |
| Rule areas | Kept clear, and moved with their part (above). |

### Track widths: wider tracks for some nets

Each net is routed at the track width of its **net class**, so wider tracks are set up in KiCad itself:

1. In the PCB editor open **File > Board Setup > Design Rules > Net Classes** and add a class, for example
   `Power` with a 0.5 mm track width.
2. Assign nets to the class, either way:
   - on the same page, add a pattern under the net class assignments (`+5V`, `VBUS`, `*PWR*` ...);
   - in the schematic, put a net class directive label on the wire, or give a net label a `Netclass` field, then
     run **Tools > Update PCB from Schematic**.
3. Run the plugin. The window's rules line lists the widths it found.

A wide track narrows only where its full width cannot fit: beside fine-pitch pins, for the short length it needs to
get clear of them. Everywhere else it keeps its class's width, including the short stubs from supply pads to their
vias. The narrow width is the board's minimum track width (**Board Setup > Design Rules > Constraints**), or the
Default class's track width if that is smaller.

### Clearance and via size per net class

Each net also gets its class's **clearance**, **via size** and **via hole**. Between two nets the larger clearance
counts, as in KiCad's own rule check. There is no via setting in the plugin's window: set the via in the net
class (**Board Setup > Design Rules > Net Classes**), and the board's smallest clearance under **Constraints**.

### Wide tracks that change layer: vias in parallel

One via carries far less than a wide track: its copper is only the thin plated wall of the hole. So where a wide
track changes layer, the router places a **group of vias** side by side, enough to match the track:

    vias needed = track width x copper thickness / (pi x via hole x plating thickness), rounded up, 8 at most

| Track | Via 0.45 / 0.2 | Via 0.6 / 0.3 | Via 0.8 / 0.4 |
|---|---|---|---|
| up to 0.35 mm | 1 | 1 | 1 |
| 0.6 mm | 2 | 2 | 1 |
| 1.0 mm | 3 | 2 | 2 |
| 2.0 mm | 6 | 4 | 3 |

(35 um copper, 20 um plating.) There is no width setting for this: the rule gives one via for ordinary tracks and
more only when the width calls for it.

- **Copper thickness** comes from the board's stackup (**Board Setup > Physical Stackup**); the thickest copper
  layer counts. **Plating** is KiCad's hole plating thickness for the board (0.02 mm unless changed).
- The router keeps a clear disc for the whole group while it routes, so the vias always fit: a layer change of a
  wide track is only made where all its vias have room, with hole spacing kept. Each via is joined to the track
  on both layers.
- A bigger via for the class means fewer vias; give a power class its own via size if you want smaller groups.
- A group takes room. On a tight board, wide nets may stay open where single vias would have fitted; the loop
  then moves parts or keeps the larger size, as for any other fault.
- A through-hole pin also carries current between layers, and the router uses one where the net has one. It does
  not count on pins, because they are not where the track needs to change layer.
- The stubs from supply pads to a plane or the ground pour keep one via each: many of them work in parallel.
- `test/via_groups.py routed.kicad_pcb` counts the vias at every layer change against this rule.

## Shrinking

With **Shrink** set to `both`, `x` or `y`, each perfect route is followed by a smaller board. **Perfect** means
KiCad's check finds nothing unconnected and no rule finding that routing can cause: clearance, shorts, crossings,
dangling tracks, hole and edge clearance, track width. Starved thermals, silkscreen findings and footprints that
differ from the library are shown but do not count.

The loop goes in this order:

1. **Scale.** The board gets smaller by the step. The parts keep their places relative to each other. The size
   difference is taken mostly from the emptiest columns and rows of the board, so the crowded middle keeps its
   room. Held parts follow their corner or edge. If the parts no longer fit, the clear lanes get shallower first,
   and only then are the parts compacted.
2. **Route** and check.
3. **On faults, perturb.** In turn: route again from the kept tracks; lift and re-route the tracks near the
   faults; let small parts within 4, 6, 9 and 13 mm of the faults move. Tracks away from the faults are kept, so
   these routes are quick. A size is given up after 3 perturbations in a row without fewer faults, or at once if
   its first route is far off.
4. **Push edges.** When scaling stops, the edges are pushed in one at a time. For each edge the plugin works out
   the largest push that needs only a few nets routed again, and the edge that gains the most area goes first.
   Parts in the edge's way are pushed in, or step aside to a free spot first, whichever disturbs fewer pins;
   every other part and its tracks stay put. A push that fails is halved, down to **Smallest edge push**.
5. The run ends when nothing smaller routes. The last perfect board is in KiCad.

If the board's own size does not route (Shrink not `none`), the loop grows it a step at a time in the allowed
directions, at most 8 times, until it does.

The finishing step's search for leftover nets stops after 150 s on a single route. A size whose last few nets take
longer than that rarely ends perfect.

## Reading the result

- Each perfect board goes into KiCad as its own undo step, named for example "Place and route: perfect at
  76.7 x 72.0 mm". Use **Edit > Undo** to step back to a larger size.
- Zones are refilled after each update.
- Each run keeps its files in a work folder, `/tmp/routeralg_*/`. `run.log` there has every message of the run
  with the time. After every route it also has `[diag]` lines: how the conflicts fell, the nets left open with
  where they were contested, and each fault with the parts round it. Start there when a size fails.
- Run KiCad's own DRC on the result before you order a board, and look at it.

## Command line

The same steps run without the KiCad window, on board files. They use the system Python (which has `pcbnew`), in
`plugin/` of the source tree or of the installed plugin:

```bash
# place the parts (as the Place action does); placed.kicad_pcb gets the positions, outline and zones
python3 plugin/place_board.py board.kicad_pcb placed.kicad_pcb

# route a placed board once
python3 plugin/route_board.py board.kicad_pcb routed.kicad_pcb

# the plugin's window on a board file, without a running KiCad; results are written to out.kicad_pcb
python3 plugin/route_action.py --file board.kicad_pcb out.kicad_pcb

# route and shrink a placed board (parts as placed); out.kicad_pcb is the smallest perfect board
python3 plugin/shrink_board.py board.kicad_pcb out.kicad_pcb shrink=both
```

Run any of them with no arguments to see its options.

## Limits of this version

- **Tested on Linux x86-64 only.** The package also holds programs for Linux ARM64, macOS and Windows (x86-64
  and ARM64), built by the release workflow, but the plugin has not been run on them yet. On macOS the programs
  are not signed, so macOS may refuse to run them until they are allowed in System Settings > Privacy & Security.
- **Digital boards.** Nothing special is done for analog signals (see "Made for digital logic" above).
- **No manual routing.** The plugin routes every net itself and removes the tracks that are on the board first.
  It cannot keep tracks you laid by hand, route only some nets, or route round existing tracks. The reason is the
  way it works: it shrinks the board to the smallest size that routes, moving parts and routing the whole board
  again at every step.
- **High-current nets** get their width, their clearance and enough vias, and no more: nothing keeps them on one
  layer, on an outer layer or short.
- **Wide tracks need room.** A group of vias is much larger than one via. On a tight board a wide net can stay
  open where a narrow one would route (seen with 1.0 mm tracks and three vias per layer change in front of
  fine-pitch chips).
- **One side.** Parts are placed on the front only. A part on the back is treated as if it were on the front.
- **Quarter turns only.** A part at another angle is turned to the nearest quarter turn.
- Blind and buried vias, cut-outs inside the outline and differential pairs are not handled.
- Shrinking handles outlines made of lines, arcs and rectangles.
- Reading the board uses KiCad's `pcbnew` Python module on a saved copy. KiCad plans to remove that module in
  version 11, so a later version of this plugin will have to read the board through the KiCad API instead.
- The window uses tkinter (`python3-tk`).
- The placer's thresholds and the shrink loop's limits were tuned on a few test circuits. Other boards may want
  other values.

## Building from source

You need Rust (stable, 2021 edition) and the requirements under [Install](#install).

```bash
git clone https://github.com/rschiefarch/place-route-kicad
cd place-route-kicad
cargo build --release      # the programs: routeralg, finish, place, adjust
cargo test --release       # the placer's tests
plugin/build_zip.sh        # a package for this machine: plugin/dist/place-route-kicad-0.3.0-<system>-<cpu>.zip
```

The release package with all six platforms is built by the GitHub workflow in `.github/workflows/release.yml`
when a `v*` tag is pushed: Linux on musl (static programs that run on any distribution), macOS for Intel and
Apple silicon, and Windows with the C runtime built in.

To check a change, run the test boards before and after it and compare the reports (`test/run.sh single`,
`test/run_all.sh`; see [test/README.md](test/README.md)).

For development, `plugin/install_dev.sh FOLDER` builds the programs and copies them with the scripts straight into
a plugin folder, for example `~/.local/share/kicad/10.0/plugins/place-route`, so scripts and programs never get
out of step. Uninstall the packaged plugin first, or KiCad shows two buttons.

Layout:

| Path | What it is |
|---|---|
| `src/` | The Rust engine: `router.rs` (grid router), `finish.rs` (gridless finishing step), `place.rs` (placer), shared geometry and JSON. |
| `src/main.rs`, `src/bin/` | The programs the plugin runs: `routeralg` (route), `finish`, `place`, `adjust` (compaction, perturbation, edge pushes). |
| `plugin/` | The KiCad plugin: window, board reading and writing, the shrink loop. |
| `examples/demo/` | A demo board to try, and a routed result. |
| `test/` | The test bench: three test boards (86, 165 and 283 parts), scripts that run them and report times, cycles and results, and a check of the vias of a routed board. No reference reports are stored yet. See [test/README.md](test/README.md). |
| `docs/` | [How it works](docs/how-it-works.md), [decisions and assumptions](docs/decisions.md), and pictures. |

## Licence

Copyright (C) 2026 rschiefarch.

This program is free software: you can redistribute it and/or modify it under the terms of the GNU General Public
License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any
later version. It is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the
implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See [LICENSE](LICENSE) for the full text.
