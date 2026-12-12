// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
//! routeralg: the grid router of the Place and Route Plugin for KiCad.
//! Usage: routeralg problem.json result.json mask.bin [key=value ...]
//! problem.json comes from plugin/board_export.py; result.json and mask.bin go to plugin/apply_file.py. See docs/how-it-works.md.

use routeralg::{json, router};

use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: routeralg problem.json result.json mask.bin [key=value ...]");
        std::process::exit(2);
    }
    let mut p = router::Params::default();
    for a in &args[4..] {
        let (k, v) = a.split_once('=').unwrap_or_else(|| panic!("expected key=value, got {a}"));
        p.set(k, v);
    }
    let t0 = Instant::now();
    let text = std::fs::read_to_string(&args[1]).expect("read problem file");
    let prob = json::parse(&text);
    let mut r = router::R::new(&prob, p);
    r.run(t0);
    r.write(&args[2], &args[3]);
}
