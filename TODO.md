# To do

Planned work, most important first. Items are not started unless stated. Decisions already taken, and the
measurements behind them, are in [docs/decisions.md](docs/decisions.md).

## Placement

1. **Components on both sides of the board.** At present every component is placed on the front. An option, off
   by default, to place components on the back as well, at least surface-mount components.
   - First stage: decoupling capacitors under their own integrated circuit. On the four-copy test board about 100
     of the 283 components are decoupling capacitors.
   - Required in the placer: a side per component, overlap checked per side, mirrored footprints, clear lanes
     per side, and a cost that weighs front-side room gained against back-layer routing room lost.
   - The router already reads the layer of each pad, so components placed on the back by hand are expected to
     route; this is untested.
   - Assembly cost: two-sided assembly is usually a dearer service than one-sided.
2. Components at angles other than quarter turns.
3. A distance limit for `Colocate`, in addition to the present attraction.

## Routing

4. **Manual routing retained.** Tracks routed by hand, or locked in KiCad, kept as fixed copper while the rest of
   the board is routed. This conflicts with shrinking, which moves components; a first version would apply to
   the Route action only, and to nets whose components are all held.
5. **High-current nets.** Kept on one layer where possible, preferred on an outer layer, kept short, and given
   more weight in placement according to their width.
6. **Wide nets beside fine-pitch pins.** A single via inside the narrow stretch next to the net's own pin, where
   the track is at its narrow width anyway. With 1.0 mm tracks and three vias per layer change, 3 of 18 bus nets
   stay open on a placement that routes with single vias.
7. Differential pairs, length matching, and other provisions for analog and high-speed signals.
8. Blind and buried vias.
9. Cut-outs inside the board outline.

## Shrink loop

10. **Scale steps that keep the previous route.** Two options exist in outline: the present guide (the previous
    route as a preference, off by default), and moving the tracks with the components and repairing them. To
    decide the guide's default, a full loop with and without it must be compared for final board size; a weaker
    guide (15% instead of 30%) should be tried as well.
11. Use of more than one processor core, for example several perturbations tried at once.

## Platforms and release

12. **A release with the changes since 0.3.0**: vias in parallel, clearance and via size per net class,
    `Colocate`, the guide option.
13. **Tests on macOS and Windows.** The programs are built for both but have not been run.
14. Signed programs for macOS.
15. Registration in the KiCad Plugin and Content Manager repository.
16. Reading the board through the KiCad API instead of the `pcbnew` module, which KiCad plans to remove in
    version 11.

## Testing

17. Reference reports for the three test boards in `test/reference/`, so that a change can be compared with a
    known result.
18. A two-layer test board in `test/boards/`; the present test boards all have four copper layers.
19. A test board with a wide net class, with `test/via_groups.py` run as part of the test bench.
20. A run of the plugin's window inside KiCad after each change to it; recent changes to the window were checked
    from the command line only.
