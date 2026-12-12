# Decisions and assumptions

Choices made when the plugin was moved into its own repository (2026-12-12). Each says what was decided and why.

- **Licence: GPL-3.0-or-later** (owner's choice). Every source file carries an SPDX line. KiCad's Plugin and
  Content Manager schema only knows `GPL-3.0`, so `plugin/metadata.json` says that; the files and `Cargo.toml` say
  `GPL-3.0-or-later`.
- **Plugin identifier `com.github.rschiefarch.place-route`** (owner's choice), name "Place and Route Plugin for
  KiCad", version 0.3.0. The identifier changed from the development one (`com.github.rschiefarch.routeralg`), so
  KiCad treats this as a new plugin: a development install under the old name must be removed by hand.
- **No history.** The code was committed as it stood, without the development history (owner's choice).
- **The engine keeps its name.** The Rust crate and the router program are still called `routeralg`, the
  environment variables `ROUTERALG_BIN`, `ROUTERALG_PYTHON` and `ROUTERALG_LOCK_SLIDE` keep their names, and run
  folders are still `/tmp/routeralg_*`. Renaming them would touch every script for no gain to users.
- **Left out:** the development bench (the squeeze and shrink test programs, the hard test board generator and the
  scripts that only serve the original development board), and the results archive. They depend on that board's
  own files. The plugin does not use them.
- **All platforms in one package.** The release workflow builds the programs on GitHub's own runners for Linux
  (musl, static), macOS and Windows, each on x86-64 and ARM64, and packs them into one zip; `pipeline.bin_dir`
  picks the folder for the machine it runs on. One download is simpler than six, and the programs are small
  (under 1 MB each). Only Linux x86-64 has been run; the others are marked untested in the README.
- **Wide tracks narrow only where they must (2026-12-12).** A net is routed narrow near its pads and then given
  its full width back wherever a full-width track fits. This was already so for routed tracks; the stubs from
  supply pads to their vias were left out and stayed narrow for their whole length, and were written to the result
  at full width, which broke clearance for classes wider than about 0.3 mm. Both are fixed. Tried and dropped: a
  rule that narrows only beside pads with a close neighbour; it worked against the widen-where-it-fits step and
  gained little (13 mm of 85 mm at full width, against 64 mm with the fix). Checked on the single test board
  with a 0.6 mm supply class and 1.0 mm on 18 bus nets: perfect, was 93 faults.
- **Example:** `examples/demo/` is a scattered start board of the test circuit (86 parts, four copper layers) with
  the holes held to the corners and two headers held to the top and left edges, plus a routed result from a
  Place and route run (76.7 x 72.0 mm). Re-routing that result from this repository was checked: 0 unconnected,
  0 routing faults.
- **Vias in parallel for wide tracks (2026-12-12, owner: "we are auto routing - we must ensure that if a wide
  track switches sides sufficient vias must be put in").** Count = track width x copper thickness / (pi x via
  hole x plating), rounded up, at most 8. No separate "wide" threshold: the rule gives 1 for ordinary tracks.
  Copper thickness is read from the stackup in the board file (the thickest copper layer, so the count is never
  too low; KiCad's Python does not give the stackup, so the file text is read), plating from the board's hole
  plating thickness. The grid router treats the group as one fat via: a disc that holds all the vias must be
  clear on every layer, and each hole keeps its spacing, so the group fits by construction. The vias sit on a
  regular polygon moved to the grid; each is joined to the track's end on both layers by a short piece as wide as
  a via pad. The price of a layer change in the search grows with the number of vias.
  - Stubs from pads to a plane or the ground pour, and stitching vias, stay single (many in parallel already).
  - The finishing step leaves such a net's copper as the grid router laid it (no pull-tight, no rounding, not
    pushed aside), and may join its open pieces on one layer only, because it makes single vias.
  - Assumption: sharing of current between the vias is taken as even, and through-hole pins are not counted.
  - Measured on the single test board with 18 bus nets at 1.0 mm (3 vias of 0.45/0.2 each): every group placed,
    0 rule faults, but 3 of the 18 nets stay open on the placement that was perfect with single vias (60 and 150
    rounds). The groups need more room in front of the chips. Not done: letting a wide net use one via inside
    its narrow stretch beside its own pin.
- **Clearance and via size per net class (2026-12-12, owner: "if kicad conveniently provides the data in their
  class def we should include it").** Each net carries its class's clearance, via pad and hole. Between two nets
  the larger clearance counts (KiCad's rule); the grid router keeps one occupancy map per (half width, clearance)
  pair in use. Drilled-hole spacing is kept per pair of hole sizes. The via choice in the window was removed
  (owner: "ensure its not there"); the command line and the window both read the board's project file.
- **`Colocate` field (2026-12-12, owner: "generalise the bypass field with a colocate field pointing to another
  component").** A footprint field `Colocate` = another part's reference. The placer adds one link, counted as a
  two-pin net like the decoupling links: from the part's pad on a net the two share (a signal or wired supply
  before a plane supply before ground) to the other part's least used pad on that net; first pad to first pad
  if they share none. A named capacitor is left out of the automatic handing out, and the pin it takes counts as
  used. No net tag for "spread these capacitors": that is already automatic for every supply net. It is a pull,
  not a distance limit. An unknown reference stops the run with a message (owner asked for an error; KiCad itself does not check a free field).
- **Checks of the three changes above (2026-12-12), single test board at 99.7 x 88.7 mm, four layers:**
  - Standard board, no wide class: routes exactly as before (38 rounds, 5330 mm, 284 vias, 0 unconnected, 0
    routing faults).
  - Wide class of 0.5 mm with its own clearance (0.2 mm) and via (0.5/0.25) on 18 bus nets, supply class 0.6 mm:
    perfect in 58 rounds; 16 layer changes with 2 vias each, none short (`test/via_groups.py`); smallest gap
    from a wide net to other tracks 0.22 mm; KiCad's check with the class clearance finds nothing.
  - Wide class of 1.0 mm (3 vias of 0.45/0.2): see above, 3 of 18 nets open on this placement.
  - `Colocate` on five capacitors: 1.4 to 4.3 mm from the named chip's body after Place, against 8 to 56 mm
    without the field. A wrong reference stops with a message.
  - Not checked: the window inside KiCad after the via box was removed (the code compiles; the command line
    path is what was run).
- **Scale steps route from nothing; an optional guide from the route before (2026-12-12).** After a scale step
  every component has moved relative to the others, so the old tracks do not fit and the board is routed from an
  empty state (owner: retained for the initial release, as the simplest). Perturbations and edge pushes keep
  tracks. Added as an option, off by default (`guide=1` for `shrink_board.py`, router `guide=FILE`): each track
  of the route before is carried to where its net's pads now stand (each node moves by the 1/distance-squared
  weighted move of the net's own pads) and cells within 0.3 mm of it on the same layer cost that net 30% less.
  The route is still made from nothing; the old route is a preference only.
  - One measurement, single test board, four cycles, first route identical in both runs:

    | | without guide | with guide |
    |---|---|---|
    | cycle 2, 94.7 x 84.3 mm | 43 rounds, 160 s, 4988 mm, 265 vias | 30 rounds, 73 s, 5270 mm, 288 vias |
    | cycle 3 | 90.0 x 80.1: 23 rounds, 72 s | 87.1 x 77.6: 26 rounds, 91 s |
    | cycle 4 | 82.8 x 73.7: 52 rounds, 139 s, 4816 mm, 293 vias | 80.1 x 71.4: 53 rounds, 86 s, 5298 mm, 338 vias |
    | four cycles | 539 s, perfect at 82.8 x 73.7 | 451 s, perfect at 80.1 x 71.4 |

  - Reading: at the one size both runs share (cycle 2) the guide halves the time. Later cycles are at different
    sizes, because the guided run was judged easier and took a larger step, so they do not compare directly.
    The guided routes are longer and have more vias (about 6% and 9% at the shared size), and the gap grows
    with each step: the detours of a larger board are carried along. Whether that costs board size at the end
    of a full loop is not measured. Off by default until a full loop has been compared.
  - Owner's decision (2026-12-12): from scratch stays the default; the guide can be turned on in the window
    (tick box "Shrink steps follow the previous route (faster)"), with `guide=1` on `shrink_board.py` and
    `test/run.sh`, and with `--guide` on `route_action.py`.
- **KiCad package registry (2026-12-12).** KiCad's addon rules (dev-docs.kicad.org/en/addons, read 2026-12-12)
  say nothing about compiled programs in a package: neither allowed nor forbidden. They require an open-source
  licence compatible with the GPL, a public download address, a checksum, source hosted where issues can be
  reported, and no files unrelated to the addon. New packages should use metadata schema v2; the package's
  metadata was moved to v2 for 0.4.0. The registry entry generated from release 0.4.0 is in `registry/`; it is
  not submitted. The package keeps its prebuilt programs: the Plugin and Content Manager only unpacks a zip and
  runs no build step, so a package without them would not work after installation.
