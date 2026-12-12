// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
//! place: one placement of the parts on a board of a given size.
//! Usage: place parts.json rules.json out.json W H seed [warm=placement.json] [effort=1.0] [heat=heat.json] [score=1]
//! parts.json and rules.json come from plugin/parts_export.py; out.json goes to plugin/apply_placement.py.

use routeralg::{json, place::Placer};
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 7 {
        eprintln!("usage: place parts.json rules.json out.json W H seed [warm=placement.json] [effort=1.0] [heat=heat.json] [score=1]");
        std::process::exit(2);
    }
    let t0 = Instant::now();
    let rd = |p: &str| json::parse(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{p}: {e}")));
    let (parts, rules) = (rd(&a[1]), rd(&a[2]));
    let (w, h, seed): (f64, f64, u64) = (a[4].parse().unwrap(), a[5].parse().unwrap(), a[6].parse().unwrap());
    let mut warm = None;
    let mut effort = 1.0;
    let mut heat = None;
    let mut score_only = false; // score=1: no search, only the cost terms of the warm placement as it stands
    for x in &a[7..] {
        match x.split_once('=') {
            Some(("warm", f)) => warm = Some(rd(f)),
            Some(("effort", v)) => effort = v.parse().unwrap(),
            Some(("heat", f)) => heat = Some(rd(f)),
            Some(("score", "1")) => score_only = true,
            _ => panic!("unknown argument {x}"),
        }
    }
    let mut p = Placer::new(&parts, &rules, w, h, seed);
    if let Some(hj) = &heat {
        p.set_heat(hj, 20.0);
    }
    p.start(warm.as_ref());
    // Parts held in place that have connections (a locked connector, say): the big parts are placed by
    // themselves first. In the full search a chip with a hundred connections stops moving while the
    // temperature is still high, wherever it then happens to be; a free connector walks over to it, a held one
    // cannot. With only a dozen big parts the search can try several arrangements cheaply (on the plugin's test
    // board with two locked headers, 2026-12-11, the full score came out about a fifth better this way);
    // the best of several is the start for the full search, which then begins part-way down the cooling so
    // the big parts stay near where they were put while the small ones still roam.
    let big_first = warm.is_none() && !score_only && p.held_with_nets() && !matches!(rules.get("big_first"), json::J::Bool(false));
    if big_first {
        let big = routeralg::place::big_only(&parts, 8);
        let tmp = format!("{}.big", a[3]);
        let mut best: Option<(f64, u64)> = None;
        for i in 0..4u64 {
            let mut q = Placer::new(&big, &rules, w, h, seed * 1000 + i);
            q.start(None);
            q.anneal(false, 1.5);
            let t = q.total_score();
            if best.map_or(true, |b| t < b.0) {
                best = Some((t, i));
                q.write(&tmp, seed);
            }
        }
        let bj = rd(&tmp);
        let _ = std::fs::remove_file(&tmp);
        println!("big parts first: {} of them placed 4 times, arrangement {} kept (score {:.0})", bj.get("parts").a().len(), best.unwrap().1 + 1, best.unwrap().0);
        p.start(Some(&bj));
        p.first_stage = 30;
    }
    if !score_only {
        p.anneal(warm.is_some(), effort);
    }
    let s = p.write(&a[3], seed);
    if score_only || std::env::var("PLACE_DEBUG").is_ok() {
        println!("cost terms: net length {:.0}, crowding {:.1}, facing {:.1}, crossings {:.0}, rule breaks {:.3}", s.hpwl, s.rudy, s.side, s.cross, s.rules);
    }
    println!(
        "placed {w} x {h} seed {seed}: net length {:.0} mm, crowding {:.2}, rule breaks {:.4} mm2 ({}), {:.1}s",
        s.hpwl, s.rudy, s.rules, if s.rules < 1e-6 { "legal" } else { "NOT legal" }, t0.elapsed().as_secs_f64()
    );
}
