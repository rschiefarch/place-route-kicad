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
- **Example:** `examples/demo/` is a scattered start board of the test circuit (86 parts, four copper layers) with
  the holes held to the corners and two headers held to the top and left edges, plus a routed result from a
  Place and route run (76.7 x 72.0 mm). Re-routing that result from this repository was checked: 0 unconnected,
  0 routing faults.
