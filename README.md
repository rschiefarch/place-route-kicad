# Place and Route Plugin for KiCad

Version 0.3.0 · KiCad 10 · Linux, macOS, Windows (x86-64 and ARM64) · GPL-3.0-or-later

> This document describes the source in this repository. Parts of it are newer than the 0.3.0 package on the
> Releases page; see [What is newer than the 0.3.0 package](#what-is-newer-than-the-030-package).

The Place and Route Plugin for KiCad places the components of a printed circuit board, routes it, and optionally
reduces the board size in steps for as long as each size routes without faults. It operates on the board open in
the KiCad PCB editor. Each result is applied as a single undo step.

**Written as much as possible in RUST** &nbsp; <a href="https://www.youtube.com/watch?v=OFpMEtBTxHU"><img src="docs/images/written_in_rust.png" alt="Written as much as possible in RUST (video)" height="40" align="middle"></a>

![The four-copy test board (283 parts, 737 nets) placed, routed and shrunk to 123.9 x 109.9 mm, perfect](docs/images/quad_123.9x109.9_routed.png)

![A render of the four-copy test board at 131 x 117 mm](docs/images/render_131x117_hero.jpg)

## Overview

### Design principle

An optimally dense board can be achieved only when placement and routing are performed together and iteratively,
each informing the other. Placement alone cannot determine where tracks will require room, and routing alone
cannot move a component that obstructs a track. In this design every route is treated as evidence about the
placement:

- where a route fails, the components around the fault are shown to be badly placed; they are moved to create
  space and the board is routed again;
- where a route succeeds easily, the board has room to spare; it is made smaller and the components close up the
  empty space;
- the loop repeats until no smaller board routes without faults.

Placement and routing are therefore a single iterative process rather than two separate steps. This is the
fundamental concept of the design, and every technique described below serves it.

### Scope: digital logic

The plugin is intended for dense digital boards: integrated circuits, buses, supplies and their decoupling. The
additional requirements of analog signals are not addressed. These include short routing of sensitive nets,
separation from noisy nets, ground return paths, guard traces, star grounds, matched lengths, and separate analog
and digital grounds. The router treats all nets alike, apart from the rules of each net class (track width,
clearance, via) and the handling of ground and plane nets.

For analog or mixed-signal boards, the analog components should be placed manually and locked. The plugin still
routes every net, so the analog routing should be reviewed after the run and re-routed manually where required.

### No manual routing

Manual routing is not supported in the present version: tracks routed by hand cannot be retained by the plugin.
The normal mode of operation is the automatic reduction of the board to the smallest routable size. During that
process components move and the whole board is routed again many times, so a manually routed track would not
remain valid beyond the first step. Each run therefore removes the existing tracks and vias and routes all nets.

The user controls the result through the placement constraints (locking, the `Place` field, the `Colocate`
field) and through the rules of each net class. Any manual routing should be carried out last, on the final
board.

### Run time

Fine-grained iteration requires many complete routes. The engine runs on a single processor core, so a run can be
left for a long period without occupying the whole machine. A small board takes from minutes to about an hour.
Large boards can take many hours, and reach a good density. A run can be stopped at any time; the last
fault-free board remains in KiCad.

### Functions

- **Place.** Positions every free component near the components it connects to, keeps supply capacitors next to
  the supply pins of their integrated circuit, and reserves room for tracks in front of fine-pitch pin rows. A
  component can name another component beside which it is to be placed (`Colocate`).
- **Route.** Routes every net with the track width, clearance and via of its net class. Where a wide track
  changes layer, several vias are placed in parallel. A grid router (negotiated congestion on a 0.1 mm grid, exact
  pad shapes, push-and-shove) is followed by a gridless finishing step that tightens tracks at any angle, closes
  nets the grid router left open and optionally rounds corners into arcs.
- **Shrink.** After each fault-free route the board is made smaller, then placed and routed again, until a size
  no longer routes. The last fault-free board is retained.
- **Placement constraints.** Components can be locked, held at a distance from a corner, or held to an edge along
  which they may slide. Connectors and mounting holes thereby remain where the enclosure requires them.
- **Check.** Each result is verified with KiCad's design rule check before it is applied to the board.

Placement and routing can be used independently. **Place** alone positions the components and creates no
tracks, for a board that will be routed by other means. **Route (no part moves)** routes an existing placement,
whether made manually or by an earlier Place action, without moving any component. **Place and route** combines
them, and is the action that provides the iterative reduction described above (see [Actions](#actions)).

The engine (placer, router and finishing step) is written in Rust and is included in the package as prebuilt
programs. The plugin that drives it is written in Python.

### Status

This is an early release. It has been tested on a set of test boards with up to 283 components and 737 nets. The
test boards in this repository have four copper layers (two for tracks, two planes); the engine was also run on
two-layer boards during development. The plugin has not yet been used for a manufactured board. Every result
should be reviewed before a board is ordered.

---

## Techniques

### Placement

The Place action positions every free component in one pass of simulated annealing, followed by a clean-up pass.

- **Starting size.** A relaxed board in the proportions of the existing outline, on which component courtyards
  cover about a third of the area (or 12 mm² per pad, whichever is larger). This leaves room for the router. The
  shrink loop reduces the size later, once routes have shown that room is available.
- **Annealing.** Components move, swap and rotate in quarter turns. A move is accepted if it lowers the score,
  and occasionally if it raises it, with decreasing probability as the search cools. The score is the sum of:
  - **connection length**: the half-perimeter of each net's bounding box. Nets on a plane are excluded, since
    they receive no tracks;
  - **crowding**: many connections crossing one area;
  - **crossings**: each crossing between the straight lines of two connections costs a fixed length. A bus whose
    order is reversed between two integrated circuits is not detected by connection length alone;
  - **side**: a connection that leaves a fine-pitch pin row towards the inside of its component costs the
    distance by which its other end lies behind the row. Components are thereby placed on the side their pins
    face;
  - **decoupling**: each capacitor between a supply and ground is tied to one supply pin of an integrated circuit
    and drawn next to it. Components with the most pads are served first, one capacitor per supply pin. A
    component with a `Colocate` field is tied to the component it names instead;
  - **rule violations**: overlapping courtyards, components off the board, components in a clear lane, and large
    components in the strip of a held component.
- **Clear lanes.** In front of each fine-pitch pin row (pitch up to 1 mm, six pins or more) a lane is kept free
  of other components so that tracks can leave the pins. During Place the lane depth is 0.8 mm plus 2.4 mm
  multiplied by the fraction of the row's pins in use, with a maximum of 3.2 mm. In the shrink loop it is
  shallower (0.6 mm plus 1.8 mm multiplied by that fraction, maximum 2.4 mm), so that components may move closer
  once routes have demonstrated the room.
- **Held components.** Locked and corner components keep their distance from a corner. Edge components keep
  their distance from an edge and move only along it. When held components are present, the large free
  components are placed first, and a held component that extends along more than half an edge excludes large
  components from its strip. When held components have connections, the side and crossing weights are reduced,
  because the held components already determine much of the layout.
- **Clean-up.** Legalisation removes any remaining overlap with the smallest possible moves. A final pass then
  moves each small component (eight pads at most) to the best free position within 8 mm of the pins it connects
  to.

### Routing

Routing is performed in two stages, a grid router and a gridless finishing step, followed by KiCad's design rule
check.

- **Grid router: negotiated congestion (PathFinder).** All copper layers that are not planes are covered by a
  0.1 mm grid, with pads rasterised from their exact shapes. In each round every net is routed by an A* search in
  eight directions with vias, at the net's own track width, clearance and via size (between two nets the larger
  clearance applies). A cell used by more than one net incurs a cost that increases with every round in which it
  remains contested, so that the nets converge on a division of the board. The router also provides:
  - **push and shove**: an enclosed net may pass through another net's track at a cost, and that net is routed
    again;
  - **neck-down**: within 1 mm of its own pads a wide track may narrow to the minimum permitted width; the full
    width is restored wherever it fits;
  - **via groups**: a wide track changes layer through several vias in parallel, and room for the whole group is
    reserved during the search (see
    [Wide tracks that change layer](#wide-tracks-that-change-layer-vias-in-parallel));
  - **hole spacing**: drilled holes maintain the hole-to-hole distance;
  - **late ground**: ground is routed last. Each surface-mount ground pad receives a via to the pour, and the
    negotiation is repeated around those vias with the thermal spokes kept free. Nets with an inner plane receive
    one via per pad;
  - **termination**: the negotiation ends when no cell is shared, after 10 rounds without improvement, or when
    the conflicts are not decreasing fast enough to reach zero within the round limit;
  - **pull-tight**: each track is shortened within its corridor.
- **Finishing step (gridless).** Working on exact geometry, this step tightens track corners at any angle and
  routes any net the grid router left open with an unconstrained search, displacing other tracks where
  necessary. It also adds late vias for supply pads and rounds corners into arcs. A wide net with via groups is
  left as the grid router laid it; if it is open, the finishing step may join it on one layer only.
- **Check.** A routed copy of the board is checked with `kicad-cli pcb drc`. A result is fault-free when nothing
  is unconnected and no finding attributable to routing is reported.

#### Shrinking: scale, perturbation and edge push, and their order

With Shrink enabled, routing becomes a loop that reduces the board after every fault-free route. Three techniques
are applied, always in the following order.

1. **Scale.** The whole board is reduced by a step: 8% after an easy route, 5% after a moderate one, 3% after a
   difficult one. Components keep their positions relative to each other. The reduction is taken mainly from the
   emptiest columns and rows, so that the crowded centre retains its room. Held components follow their corner or
   edge. If the components no longer fit, the clear lanes are first made shallower by one step (factor 0.75, down
   to a lower limit of twice the Default class's via pad plus clearance), and only then are the components
   compacted. The board is then routed from an empty state and checked; on success it is scaled again.
2. **Perturbation**, applied when a route at a given size has faults. The following steps are tried in turn until
   the size is fault-free:
   1. route again from the retained tracks, with the exits of the open pins protected;
   2. remove the tracks of every net within 6 mm of a fault and route those nets again, without moving any
      component;
   3. allow small components (12 pads at most) within 4 mm, then 6, 9 and 13 mm, of the faults to move, with the
      tracks near the faults removed.

   Tracks away from the faults are retained, so these routes are fast. A size is abandoned after three
   consecutive perturbations without a reduction in faults. It is abandoned immediately when its first route is
   far from complete: more than eight separate conflict groups, or conflicts spread over a fifth of the board. A
   large scaling step that fails is not perturbed; the previous size is restored and the step is reduced to 3%.
3. **Edge push**, applied once scaling stops (the components no longer fit, or a size has been abandoned).
   Scaling preserves each component's neighbours, so a row of components from edge to edge prevents further
   scaling even when free space exists beside the row. Edge pushes move one edge at a time:
   - for each of the four edges, the largest push from 1 mm upwards is determined for which at most 15% of the
     nets must be routed again. The edge that gains the most area is processed first;
   - three methods are tried: push only (obstructing components move straight inwards, each only as far as
     necessary), step aside then push (a component at the edge moves to the best free position nearby), and a
     block of components pushed as a unit together with its tracks. The valid result that disturbs the fewest
     pins is used;
   - all other components and their tracks remain unchanged, so only the nets of the moved components are routed;
   - faults are handled by the perturbation steps above. A push that fails is halved, down to the smallest edge
     push (1 mm by default), after which that edge is complete.

The run ends when no edge can be pushed further. The last fault-free board is the one in KiCad. If the board does
not route at its initial size, the loop first enlarges it one step at a time (eight steps at most) until it does.

---

## Contents

- [Overview](#overview)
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

Requirements:

- **KiCad 10** (tested with 10.0.8).
- **Linux, macOS or Windows**, on x86-64 or ARM64. A single package contains the programs for all six
  platforms. Only Linux x86-64 has been tested; the macOS and Windows programs are built and packaged in the same
  way but have not been run. Reports from these platforms are welcome.
- A Python interpreter that provides KiCad's `pcbnew` module. On macOS and Windows this is KiCad's own Python,
  which is located automatically. On Linux it is the system Python, as provided by KiCad's Linux packages. If it
  is installed elsewhere, set `ROUTERALG_PYTHON` to its path.
- On Linux, the packages `python3-venv`, `python3-pip` and `python3-tk`. On Ubuntu or Debian:

  ```bash
  sudo apt install python3-venv python3-pip python3-tk
  ```

Procedure:

1. Download `place-route-kicad-0.3.0.zip` from the
   [Releases page](https://github.com/rschiefarch/place-route-kicad/releases).
2. In the KiCad main window, open **Plugin and Content Manager**, select **Install from File...** and choose the
   zip file.
3. Open **Preferences > Preferences > Plugins** and enable **Enable KiCad API**.
4. Restart KiCad. On the first start KiCad creates the plugin's Python environment and installs `kicad-python`
   into it, which can take one to two minutes.

The **Place and route** button then appears on the top toolbar of the PCB editor.

To remove the plugin, uninstall it in the Plugin and Content Manager.

### What is newer than the 0.3.0 package

The 0.3.0 package was built before the following changes. Until the next release they are available only from
the source (see [Building from source](#building-from-source)):

- vias in parallel where a wide track changes layer;
- clearance and via size per net class. The 0.3.0 package applies the Default class's clearance and via to every
  net, and its window contains a **Via** setting that has since been removed;
- the `Colocate` field;
- a correction for net classes wider than about 0.3 mm, which produced clearance faults beside fine-pitch pins in
  0.3.0;
- `plugin/place_board.py` and the test bench in `test/`.

## Quick start

The demo board in [`examples/demo/`](examples/demo/) is a suitable first test.

1. Open `examples/demo/demo.kicad_pro` in KiCad and open its PCB. The 86 components are scattered and overlapping
   on a 90 x 80 mm board. The four mounting holes are held to their corners. The two long headers are held to the
   top and left edges and may slide along them.
2. Select **Place and route** on the toolbar. The window opens and reads the board, which takes a few seconds.
3. Leave **Action** at *Place and route* and set **Shrink** to `both`. Leave **Place on** at the suggested size,
   which is intended for a run with shrinking.
4. Select **Start**. The components are placed and the board is routed, after which the board is reduced step by
   step. Each fault-free size is applied to the board in KiCad as a separate undo step.
5. Select **Stop** at any time. The last fault-free board remains in KiCad. Without Stop, the run ends when no
   smaller size routes.
6. Review the board, optionally run KiCad's DRC, then save. The plugin does not save the board.

[`examples/demo/routed/`](examples/demo/routed/) contains the result of one such run: fault-free at
76.7 x 72.0 mm on four copper layers.

To prepare another board: draw the outline on Edge.Cuts, ensure that all footprints are on the board (Update PCB
from Schematic), and define the net classes (track width, clearance, via) and zones. Lock or label the components
that must remain in position (see [Holding parts in place](#holding-parts-in-place)). Do not route any net
manually beforehand, because the run removes existing tracks.

## The window

The window contains a **Status** panel on the left, **Settings** on the right, a line showing the rules read from
the board, a **Log**, and the **Start / Stop** and **Close** buttons. Settings that do not apply to the selected
action are disabled, and all settings are disabled while a run is in progress.

### Settings

| Setting | Default | Description |
|---|---|---|
| **Action** | Place and route | The operation to perform; see [Actions](#actions). |
| **Shrink** | none | `none`: the board size is kept. `both`: the board is reduced in both directions. `x` or `y`: only the width or only the height is reduced. With Place, this is also the direction in which the board may be *enlarged* if the starting size does not route. |
| **step** | automatic | The reduction applied by each shrink step. *automatic* applies 8% after an easy route, 5% after a moderate one, and 3% after a difficult one and after the first size that fails. A fixed 3, 5 or 8% can be selected instead. |
| **Place on W x H mm** | calculated from the components | The board size on which Place works. The suggested value is a relaxed size intended for automatic shrinking: courtyards cover about a third of the board, in the proportions of the existing outline. For a run without shrinking it is too large and should be reduced to the intended board size. **Present size** enters the size of the existing outline. See [Board size for Place](#board-size-for-place). |
| **Clear lanes get shallower when the parts stop fitting** | on | Place reserves a clear lane in front of fine-pitch pin rows for the tracks that leave them. When the board is reduced and the components no longer fit, these lanes are made shallower in steps, down to a lower limit derived from the via and clearance rules. |
| **Shrink steps follow the previous route (faster)** | off | By default each scale step routes the board from an empty state, which gives the shortest tracks. With this option each scale step uses the route of the previous size as a preference: every net tends to follow its earlier path. In one measurement a step took less than half the time, with about 6% more track length and 9% more vias. See [Shrinking](#shrinking). |
| **Locked connectors may slide along their edge** | off | Every locked footprint that has connections may slide along its nearest edge, as if it had `Place` = `edge`. Locked footprints without connections, such as mounting holes, remain with their corner. See [Holding parts in place](#holding-parts-in-place). |
| **Smallest edge push** | 1.0 mm | When scaling stops, the loop pushes one edge at a time inwards. A push smaller than this value is not attempted, and that edge is complete. |
| **Finishing step** | on | Runs the gridless finishing step after the grid router. It should remain enabled except to inspect the grid router's result alone. |
| **Round corners up to** | 1.0 mm | The finishing step rounds track corners into arcs up to this radius. `0` keeps 45° corners. |
| **Most routing rounds** | 60 | The maximum number of negotiation rounds for one route. The router usually stops earlier: after 10 rounds without improvement, or when the conflicts are not decreasing fast enough. |
| **Ground stitching vias** | on | Adds stitching vias between ground pours on different layers. Applies only when the board has a ground zone. |
| **Remove existing tracks and vias** | on | Removes the existing tracks and vias before routing. The plugin routes the whole board and cannot retain manually routed tracks, so a run does not start with this option disabled if the board has tracks. Disabling it serves only as a safeguard against removing tracks unintentionally. |
| **Show every routed cycle in the board, not only perfect ones** | off | Also applies routes that still have faults to the board, each as a separate undo step, for inspection. |

### Status panel

| Line | Meaning |
|---|---|
| Width, Height | The board size currently being processed. |
| Cycle | The number of the current attempt and its type: first route, shrink step, perturbation (components near faults moved), edge push. |
| Phase | READ, PLACE, GROW, SHRINK, PERTURBATION, ROUTE, FINISH, CHECK, UPDATE BOARD, then DONE, STOPPED or CANCELLED. |
| Round | The router's negotiation round within ROUTE. |
| Cycle progress | During routing: the proportion of nets no longer in conflict. Afterwards: the proportion of nets routed. |
| Info | The current activity. |
| Elapsed | Time since Start. |
| Tracks, Track length, Vias | Totals for the signal nets of the latest route. |
| Nets routed, Nets left | During ROUTE, "left" is the number of nets still in conflict. |
| Stragglers | Nets that required additional work in the finishing step. |
| KiCad check | Unconnected items and rule findings from KiCad's check of the routed board. |
| Assessment | A summary of the result at this size, for example "easy: a smaller board will most likely route" or "nearly: a local perturbation would probably clear it". |

## Actions

### Place

Places every free component on a board of the size given in **Place on**, and writes only the component
positions, the outline and the zones to the board, as one undo step. No tracks are created.

#### Board size for Place

The size on which Place works is set in **Place on W x H mm** and can be chosen freely.

- **The suggested size is a relaxed size.** When the window reads the board it enters a size on which the
  component courtyards cover about a third of the area (or 12 mm² per pad, whichever is larger), in the
  proportions of the existing outline. This size is intended as the starting point for automatic shrinking: it
  is large enough for the first route to succeed easily, and the shrink loop then reduces it.
- **Without shrinking, the suggested size is too large and should be reduced.** If the board is to be placed and
  routed once at a fixed size (**Shrink** = `none`), or placed only, the relaxed size leaves far more room than
  the finished board requires. Enter the intended board size instead. **Present size** enters the size of the
  existing outline.
- A smaller size is harder to route. If a size entered manually does not route, the board is enlarged
  automatically only when **Shrink** is not `none`; with `none` the faults are reported and the size is kept.

Placement follows these rules:

- Components are drawn towards the components they connect to, and crossings between straight-line connections
  are minimised.
- A capacitor between a supply and ground is tied to one supply pin of an integrated circuit and placed next to
  it. Components with the most pads are served first, one capacitor per supply pin.
- A component with a `Colocate` field is drawn beside the component it names.
- A connection that leaves a fine-pitch pin row towards the inside of the component incurs an additional cost, so
  that components are placed on the side their pins face.
- Clear lanes are reserved in front of fine-pitch pin rows so that tracks can leave the pins.
- A final pass moves each small component to the best free position near the pins it connects to.
- Held components remain as specified (see [Holding parts in place](#holding-parts-in-place)).
- Components are rotated in quarter turns only.

### Route (no part moves)

Routes the board as placed. No component moves and the board size does not change. The placement may come from
an earlier Place action or may have been made manually; this action does not depend on Place. If the first route has
faults, further attempts are made: first from the retained tracks, with the exits of the open pins protected;
then with the tracks near each fault removed and routed again.

### Place and route

Performs Place, then Route, then (with **Shrink** other than `none`) the shrink loop. This is the principal
action. If a route has faults, the components near the faults are moved slightly (a *perturbation*) and the board
is routed again. See [Shrinking](#shrinking).

### Route and shrink (parts as placed)

Identical to Place and route, except that it starts from the existing placement. It is intended for boards that
have been placed manually or by an earlier Place action and are to be routed and reduced from that placement.

### Start and Stop

**Start** runs the selected action. While it runs, the button is labelled **Stop**. Stop ends the run
immediately: every program the run started is terminated, and whatever has already been applied to the board
remains. **Close** closes the window. Every change to the board is a separate undo step in KiCad
(**Edit > Undo**, Ctrl+Z).

## Holding parts in place

By default every footprint is free: Place and the shrink loop may move and rotate it. Three methods hold a
component in position, and a further field, `Colocate`, keeps a component beside another.

### 1. Lock it: fixed distance from its nearest corner

Lock the footprint in KiCad: select it, then choose **Locking > Lock** from the context menu. A padlock is
displayed on it.

A locked footprint is not moved by Place or by perturbations. While the board keeps its size the footprint
remains exactly where it is. When the board is reduced, the footprint keeps its distance from its nearest corner
and moves with that corner. The nearest corner is determined from the centre of the footprint's courtyard. The
rotation is preserved.

This method is intended for mounting holes and for connectors whose position is fixed relative to a corner.

### 2. A `Place` field: hold it to a corner or an edge

Add a field named `Place` to the footprint:

1. Select the footprint and open its properties (press **E**, or double-click it).
2. In the fields table select **+** (Add field). Enter `Place` as the name and one of the values below as the
   value.
3. Disable **Show** so that the field is not printed on the board, and select **OK**.

The field can also be added to the symbol in the schematic; **Tools > Update PCB from Schematic** then copies it
to the footprint.

| `Place` value | Behaviour |
|---|---|
| `corner` | Keeps its distance from its nearest corner, as a locked footprint does. |
| `corner-top-left`, `corner-top-right`, `corner-bottom-left`, `corner-bottom-right` | Keeps its distance from the named corner. |
| `edge` | Held to its nearest edge: keeps its distance from that edge and its rotation, and may **slide along the edge** to the position that suits placement and routing best. |
| `edge-top`, `edge-bottom`, `edge-left`, `edge-right` | As `edge`, held to the named edge. |

A footprint with a `Place` field need not be locked. It may be locked as well, to prevent manual movement in
KiCad; the `Place` field then determines the plugin's behaviour.

An edge component must be positioned before the run: at the required distance from the edge and in the required
orientation. The plugin preserves that distance and rotation and selects only the position along the edge.

### 3. The tick box: locked connectors slide

With **Locked connectors may slide along their edge** enabled, every *locked* footprint that has electrical
connections behaves as `Place` = `edge` for its nearest edge. Locked footprints without connections (mounting
holes, fiducials) remain with their corner. This specifies that connectors must be on a board edge, at any
position along it, without editing fields. The log lists every held component and its behaviour, for example
"J22 (slides along the top edge)".

### A `Colocate` field: put a part beside another

Add a field named `Colocate` to a footprint, with another component's reference as its value (for example
`U3`), in the same way as the `Place` field above. Place then draws the component next to the one it names: its
pad on a net the two components share is tied to the other component's pad on that net.

The principal use is a **bypass capacitor for a specific integrated circuit**. Without the field, Place already
assigns every supply-to-ground capacitor to a supply pin of an integrated circuit, one capacitor per pin, which
distributes the capacitors over the board. With `Colocate` = `U3` on a capacitor, that capacitor is assigned to a
supply pin of U3 and the remaining capacitors are distributed around it. The field applies to any component, for
example a crystal or a termination resistor beside its integrated circuit.

The field expresses an attraction, not a fixed distance: the component is placed as close as the other
components and the clear lanes permit.

KiCad does not validate the field, which is free text. The plugin does: a `Colocate` value that names a component
not present on the board stops Place with a message identifying the footprint.

### Big parts keep out of a held part's strip

A held component (locked, corner or edge) that lies along an edge reserves a strip of the board when both of the
following apply:

- it lies within 3 mm of that edge;
- it is longer than half the board along that edge. This condition is evaluated again at every board size.

The strip has the depth of the component and extends along the whole edge. A free component with a courtyard
side longer than 8 mm may not be placed in the strip. Otherwise it would lie in line with the held component,
and the two together would determine the smallest size to which the board could be reduced. Small components may
use the strip.

### Rule areas travel with their part

A rule area (keep-out) is assigned to the component inside it that is nearest its centre, for example the clear
area of a fiducial or a keep-out around a module. Otherwise it is assigned to the component whose reference
appears as a word in the area's name; for example `FIDUCIAL_CLEAR_FID3` is assigned to FID3. The area moves and
rotates with its component, and the placer keeps other components out of it. A rule area assigned to no
component keeps its position on the sheet.

## Rules taken from your board

All rules are read from the board and its project file. The plugin requires no separate configuration.

| Source | Use |
|---|---|
| Board outline (Edge.Cuts) | The routing area. It must be closed. Outlines made of lines, arcs and rectangles can be reduced. |
| Copper layer count | All copper layers are used for routing, except inner layers that are planes (below). |
| Net classes | Track width, clearance, via size and via hole of each net. A value not set in a class is taken from the Default class. |
| Board design rules | Edge clearance, hole clearance, minimum clearance, minimum track width. |
| Physical stackup | Copper thickness, for the number of vias a wide track requires (below). 0.035 mm if the board has no stackup. |
| Footprint fields | `Place` holds a component to a corner or an edge; `Colocate` places a component beside another (see [Holding parts in place](#holding-parts-in-place)). |
| Zones | A zone on an inner layer that covers most of the board makes its net a plane on that layer: its pads receive a via to the plane instead of tracks. Zones on outer layers are refilled after routing. |
| Ground net | A net named `GND`, or a ground-like net with a zone. Each surface-mount pad receives a via beside it to the ground pour, and stitching vias are added. This applies only if the board has a ground zone; otherwise ground is routed like any other net. |
| Rule areas | Kept clear, and moved with their component (above). |

### Track widths: wider tracks for some nets

Each net is routed at the track width of its **net class**. Wider tracks are therefore configured in KiCad:

1. In the PCB editor open **File > Board Setup > Design Rules > Net Classes** and add a class, for example
   `Power` with a track width of 0.5 mm.
2. Assign nets to the class by either method:
   - on the same page, add a pattern under the net class assignments (`+5V`, `VBUS`, `*PWR*` ...);
   - in the schematic, place a net class directive label on the wire, or give a net label a `Netclass` field,
     then run **Tools > Update PCB from Schematic**.
3. Run the plugin. The rules line in the window lists the widths found.

A wide track narrows only where its full width does not fit: beside fine-pitch pins, for the short length
required to clear them. Elsewhere it keeps the width of its class, including the short stubs from supply pads to
their vias. The narrow width is the board's minimum track width (**Board Setup > Design Rules > Constraints**),
or the Default class's track width if that is smaller.

### Clearance and via size per net class

Each net also receives the **clearance**, **via size** and **via hole** of its class. Between two nets the larger
clearance applies, as in KiCad's design rule check. The window has no via setting: the via is defined in the net
class (**Board Setup > Design Rules > Net Classes**), and the board's minimum clearance under **Constraints**.

### Wide tracks that change layer: vias in parallel

A single via carries considerably less current than a wide track, because its conductor is only the thin plated
wall of the hole. Where a wide track changes layer, the router therefore places a **group of vias** in parallel,
sufficient to match the track:

    vias required = track width x copper thickness / (pi x via hole x plating thickness), rounded up, 8 at most

| Track | Via 0.45 / 0.2 | Via 0.6 / 0.3 | Via 0.8 / 0.4 |
|---|---|---|---|
| up to 0.35 mm | 1 | 1 | 1 |
| 0.6 mm | 2 | 2 | 1 |
| 1.0 mm | 3 | 2 | 2 |
| 2.0 mm | 6 | 4 | 3 |

(35 µm copper, 20 µm plating.) No width threshold is configured: the rule yields one via for ordinary tracks and
more only where the width requires it.

- **Copper thickness** is taken from the board's stackup (**Board Setup > Physical Stackup**); the thickest
  copper layer applies. **Plating** is KiCad's hole plating thickness for the board (0.02 mm unless changed).
- The router reserves a clear disc for the whole group during routing, so the vias always fit: a wide track
  changes layer only where all its vias have room and hole spacing is maintained. Each via is connected to the
  track on both layers.
- A larger via in the class reduces the number of vias. A power class can be given its own via size to obtain
  smaller groups.
- A group occupies more room than a single via. On a dense board, wide nets may remain open where single vias
  would have fitted; the loop then moves components or retains the larger size, as for any other fault.
- A through-hole pin also conducts between layers, and the router uses one where the net has one. Pins are not
  relied upon, because they are not located where the track needs to change layer.
- The stubs from supply pads to a plane or to the ground pour keep one via each, since many of them act in
  parallel.
- `test/via_groups.py routed.kicad_pcb` counts the vias at every layer change against this rule.

## Shrinking

With **Shrink** set to `both`, `x` or `y`, each fault-free route is followed by a smaller board. **Fault-free**
(reported as *perfect* in the window and the log) means that KiCad's check finds nothing unconnected and no rule
finding attributable to routing: clearance, shorts, crossings, dangling tracks, hole and edge clearance, track
width. Starved thermals, silkscreen findings and footprints that differ from the library are reported but not
counted.

The loop proceeds in this order:

1. **Scale.** The board is reduced by the step. Components keep their positions relative to each other. The
   reduction is taken mainly from the emptiest columns and rows of the board, so that the crowded centre retains
   its room. Held components follow their corner or edge. If the components no longer fit, the clear lanes are
   made shallower first, and only then are the components compacted.
2. **Route** and check. After a scale step the board is routed from an empty state. This is the default because
   it gives the shortest tracks and fewest vias at each size. Optionally (**Shrink steps follow the previous
   route** in the window, `guide=1` on the command line) the route of the previous size is used as a preference:
   each earlier track is carried to the new positions of its net's pads, and the search favours cells near it.
   The board is still routed completely; steps are faster, and tracks somewhat longer.
3. **On faults, perturb.** In turn: route again from the retained tracks; remove and re-route the tracks near the
   faults; allow small components within 4, 6, 9 and 13 mm of the faults to move. Tracks away from the faults
   are retained, so these routes are fast. A size is abandoned after three consecutive perturbations without a
   reduction in faults, or immediately if its first route is far from complete.
4. **Push edges.** When scaling stops, the edges are pushed inwards one at a time. For each edge the largest push
   is determined that requires only a small number of nets to be routed again, and the edge that gains the most
   area is processed first. Components obstructing the edge are pushed inwards, or first moved aside to a free
   position, whichever disturbs fewer pins; all other components and their tracks remain unchanged. A push that
   fails is halved, down to **Smallest edge push**.
5. The run ends when no smaller board routes. The last fault-free board is in KiCad.

If the board does not route at its initial size (Shrink other than `none`), the loop enlarges it one step at a
time in the permitted directions, eight times at most, until it does.

The finishing step's search for remaining open nets stops after 150 s on a single route. A size whose last nets
require longer than this rarely becomes fault-free.

## Reading the result

- Each fault-free board is applied to KiCad as a separate undo step, named for example "Place and route: perfect
  at 76.7 x 72.0 mm". **Edit > Undo** returns to a larger size.
- Zones are refilled after each update.
- Each run keeps its files in a work folder, `/tmp/routeralg_*/`. The file `run.log` in that folder contains
  every message of the run with its time. After every route it also contains `[diag]` lines: the progress of the
  conflicts, the nets left open and where they were contested, and each fault with the components around it.
  This is the first place to consult when a size fails.
- KiCad's DRC should be run on the result, and the result reviewed, before a board is ordered.

## Command line

The same operations are available without the KiCad window, on board files. They use the system Python (which
provides `pcbnew`), from `plugin/` in the source tree or in the installed plugin:

```bash
# place the components (as the Place action does); placed.kicad_pcb receives the positions, outline and zones
python3 plugin/place_board.py board.kicad_pcb placed.kicad_pcb

# route a placed board once
python3 plugin/route_board.py board.kicad_pcb routed.kicad_pcb

# the plugin's window on a board file, without a running KiCad; results are written to out.kicad_pcb
python3 plugin/route_action.py --file board.kicad_pcb out.kicad_pcb

# route and shrink a placed board (components as placed); out.kicad_pcb is the smallest fault-free board
python3 plugin/shrink_board.py board.kicad_pcb out.kicad_pcb shrink=both

# the same, with each scale step following the route of the previous size (faster, somewhat longer tracks)
python3 plugin/shrink_board.py board.kicad_pcb out.kicad_pcb shrink=both guide=1
```

Each script prints its options when run without arguments. `route_action.py --file` accepts `--guide` to preset
the same option in the window, and `test/run.sh BOARD loop guide=1` passes it to the test bench.

## Limits of this version

- **Tested on Linux x86-64 only.** The package also contains programs for Linux ARM64, macOS and Windows (x86-64
  and ARM64), built by the release workflow, but the plugin has not been run on those platforms. On macOS the
  programs are not signed, so macOS may refuse to run them until they are permitted in System Settings > Privacy
  & Security.
- **Digital boards.** No specific provision is made for analog signals (see
  [Scope: digital logic](#scope-digital-logic)).
- **No manual routing.** The plugin routes every net and first removes the tracks present on the board. It
  cannot retain manually routed tracks, route a subset of the nets, or route around existing tracks. This follows
  from its mode of operation: the board is reduced to the smallest routable size, with components moved and the
  board routed again at each step (see [No manual routing](#no-manual-routing)).
- **High-current nets** receive their width, their clearance and a sufficient number of vias, and nothing
  further: they are not confined to one layer, preferred on an outer layer, or kept short.
- **Wide tracks require room.** A group of vias is considerably larger than a single via. On a dense board a wide
  net can remain open where a narrow one would route (observed with 1.0 mm tracks and three vias per layer change
  in front of fine-pitch components).
- **One side.** Components are placed on the front only. A component on the back is treated as if it were on the
  front.
- **Quarter turns only.** A component at any other angle is rotated to the nearest quarter turn.
- Blind and buried vias, cut-outs inside the outline and differential pairs are not supported.
- Shrinking supports outlines made of lines, arcs and rectangles.
- The board is read with KiCad's `pcbnew` Python module from a saved copy. KiCad plans to remove that module in
  version 11, so a later version of this plugin will need to read the board through the KiCad API.
- The window uses tkinter (`python3-tk`).
- The placer's thresholds and the limits of the shrink loop were tuned on a small number of test circuits. Other
  boards may require other values.

Planned work is listed in [TODO.md](TODO.md).

## Building from source

Rust (stable, 2021 edition) is required, together with the requirements listed under [Install](#install).

```bash
git clone https://github.com/rschiefarch/place-route-kicad
cd place-route-kicad
cargo build --release      # the programs: routeralg, finish, place, adjust
cargo test --release       # the placer's tests
plugin/build_zip.sh        # a package for this machine: plugin/dist/place-route-kicad-0.3.0-<system>-<cpu>.zip
```

The release package for all six platforms is built by the GitHub workflow in `.github/workflows/release.yml`
when a `v*` tag is pushed: Linux on musl (static programs that run on any distribution), macOS for Intel and
Apple silicon, and Windows with the C runtime linked statically.

To verify a change, run the test boards before and after it and compare the reports (`test/run.sh single`,
`test/run_all.sh`; see [test/README.md](test/README.md)).

For development, `plugin/install_dev.sh FOLDER` builds the programs and copies them together with the scripts
directly into a plugin folder, for example `~/.local/share/kicad/10.0/plugins/place-route`, so that scripts and
programs remain consistent. The packaged plugin must be uninstalled first; otherwise KiCad shows two buttons.

Repository layout:

| Path | Contents |
|---|---|
| `src/` | The Rust engine: `router.rs` (grid router), `finish.rs` (gridless finishing step), `place.rs` (placer), shared geometry and JSON. |
| `src/main.rs`, `src/bin/` | The programs the plugin runs: `routeralg` (route), `finish`, `place`, `adjust` (compaction, perturbation, edge pushes). |
| `plugin/` | The KiCad plugin: window, board reading and writing, the shrink loop. |
| `examples/demo/` | A demo board and a routed result. |
| `test/` | The test bench: three test boards (86, 165 and 283 components), scripts that run them and report times, cycles and results, and a check of the vias of a routed board. No reference reports are stored yet. See [test/README.md](test/README.md). |
| `docs/` | [How it works](docs/how-it-works.md), [decisions and assumptions](docs/decisions.md), and images. |

## Licence

Copyright (C) 2026 rschiefarch.

This program is free software: you can redistribute it and/or modify it under the terms of the GNU General Public
License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any
later version. It is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the
implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See [LICENSE](LICENSE) for the full text.
