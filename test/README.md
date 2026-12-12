# Test bench

Three test boards and scripts that run them through the plugin's own steps without KiCad's window. Use them to see
whether a change to the placer, router or loop makes results better or worse. Each run ends with a report:
- total time, and time by stage;
- a table of every cycle with its size, router rounds, nets left, track, vias, time and result;
- the smallest perfect board;
- a comparison with the reference run.

## The boards

All three are the same invented test circuit, a routing test rather than a product: a 144-pin "FPGA", a 100-pin
"MCU", a 64-pin and a 48-pin QFP (all 0.5 mm pitch), a 44-pin memory (0.8 mm), a 32-pin QFN, a flash chip,
regulators, crystals, headers and about 70 small 0402/0805 parts. All have four copper layers: In1 is a GND plane
and In2 a +3V3 plane. Rules: 0.15 mm track and clearance, 0.45 / 0.2 mm vias, and a "Power" net class with 0.3 mm
tracks.

| Board | Parts | Nets to route | Start | Held parts |
|---|---|---|---|---|
| `single` | 86 | 242 | scattered on 90 x 80 mm | four mounting holes held to their corners; the two 40-pin headers J22 and J21 held to the top and left edges, free to slide along them |
| `double` | 165 | 509 | scattered on 150 x 134 mm | four mounting holes held to their corners |
| `quad` | 283 | 737 | scattered on 184 x 163 mm | four mounting holes held to their corners; no 40-pin headers |

In `double` every part is there twice, the halves sharing the supplies and linked by 30 nets. In `quad` there
are four copies, each linked to the next round a ring by 14 nets. Open a board in KiCad to look at it.

## Running

You need what the plugin needs (see the main README's Install section), plus Rust to build the programs. No KiCad
window is used, but KiCad must be installed: the board is read with its `pcbnew` module and checked with
`kicad-cli`.

```bash
test/run.sh single               # Place, then route at that size (about 5 minutes)
test/run.sh double quick         # the same on the double board
test/run.sh quad loop            # Place, then the full shrink loop: this takes hours
test/run_all.sh                  # the placer's tests, then all three boards one after another (quick)
```

- `quick`: Place on the relaxed starting size, then route. Faults are perturbed (parts near them moved, tracks
  near them lifted) until the size is perfect or given up. The size does not change.
- `loop`: Place, then shrink after every perfect route until no smaller size routes, as Place and route with
  Shrink `both` does in KiCad.

Extra `key=value` options go to the loop (`plugin/shrink_board.py`), for example `rounds=80`, `step=0.95`,
`shrink=x` or `max_cycles=20`. Options for Place go in `PLACE_ARGS`, for example `PLACE_ARGS="seed=2"` for another
arrangement or `PLACE_ARGS="slide=1"` to let locked connectors slide. Any other board works too:
`test/run.sh path/to/board.kicad_pcb quick`.

The engine runs on one core, so a run leaves the rest of the machine free. Still, run one test at a time when you
compare times: two runs side by side share memory bandwidth and caches, which makes the times less comparable.

## Results

Each run gets a folder `test/results/BOARD-MODE-DATE-TIME/` (not in git):

| File | What it is |
|---|---|
| `report.txt` | The report, as printed at the end. |
| `placed.kicad_pcb` | The board after Place. |
| `routed.kicad_pcb` | The smallest perfect board, if any. Open it in KiCad. |
| `place/`, `route/` | The work folders, with `run.log` (every step, with the time, and `[diag]` lines on faults) and one folder per cycle (`route.log` with every router round, `drc.rpt`). |

`python3 test/report.py RESULT_FOLDER [REFERENCE]` prints the report again, for example for a run that was
stopped.

`/usr/bin/python3 test/via_groups.py ROUTED.kicad_pcb` checks a routed board's vias against its track widths:
every layer change of a wide track must have enough vias in parallel (see the README, "Wide tracks that change
layer"). Give a net class a wide track in a copy of a test board to try it.

## Reference results

`test/reference/` is for reference reports, `BOARD-MODE.txt`; `run.sh` compares each new run with the matching
one when it is there. None are checked in yet: make your own first (below). Times depend on the machine, which the report names. The other figures should
match closely on any machine: connection length, cycles, router rounds, the smallest perfect board, track and
vias. The placer and router use fixed seeds and one thread, so the same code gives the same result on the same
platform; another CPU or compiler may round differently and change it a little.

When you change the code, run the boards before and after, and compare the reports. To make a new reference,
copy a run's `report.txt` over the matching file.
