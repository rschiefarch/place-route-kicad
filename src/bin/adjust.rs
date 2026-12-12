// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
//! adjust: change an existing placement a little, for the KiCad plugin's shrink loop (the same two moves the
//! squeeze loop makes inside its own program).
//! Usage: adjust parts.json rules.json in.json out.json W H seed mode=compact|local [key=value ...]
//!   mode=compact  in.json is the placement of a larger board. The margin is cut off every side in `steps`
//!                 (4) small cuts; after each, parts that stick out are pushed inwards and every part may
//!                 slide a little (Placer::compact). `heat=file` is where the last route's tracks were
//!                 dense. If a cut ends with a rule break, the scaled-down placement is the start instead.
//!                 First (the gentle shrink) every part keeps its place, with the size difference taken from
//!                 the emptiest columns and rows (warp=0: every position scaled alike).
//!                 Then a gentle anneal (gentle=0.25, effort=1).
//!   mode=local    a local perturbation: only parts with at most `max_pads` (12) pads within `r` (4) mm of
//!                 one of `pts=x:y,x:y,...` may move; all others stay exactly in place (gentle=1, effort=2).
//!   mode=slide    one edge slides in: `cut=fx:fy` says from which side the size difference is taken
//!                 (0: right / bottom, 1: left / top, 0.5: both). Every part keeps its place; only what
//!                 then sticks out or overlaps is pushed (Placer::settle). Nothing else moves, so the
//!                 router can keep the tracks of every net whose parts stayed (warm= with warm_shift=).
//!                 Prints "moved N" (parts that are not where they were, after the shift).
//! W and H may differ from in.json's on one axis only (shrinking in x or in y alone).
//! Exit code 0: out.json is a legal placement. 3: no legal placement found (out.json holds the last try).
//! 4: mode=local found no part near the points that may move.

use routeralg::{json, json::J, place::Placer};
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 9 {
        eprintln!("usage: adjust parts.json rules.json in.json out.json W H seed mode=compact|local [steps=4] [heat=file] [pts=x:y,...] [r=4] [max_pads=12] [effort=] [gentle=]");
        std::process::exit(2);
    }
    let t0 = Instant::now();
    let rd = |p: &str| json::parse(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{p}: {e}")));
    let (parts, rules, base) = (rd(&a[1]), rd(&a[2]), rd(&a[3]));
    let out = &a[4];
    let (w, h, seed): (f64, f64, u64) = (a[5].parse().unwrap(), a[6].parse().unwrap(), a[7].parse().unwrap());
    let (mut mode, mut steps, mut heat, mut pts, mut r, mut max_pads) = (String::new(), 4usize, None, vec![], 4.0f64, 12usize);
    let (mut effort, mut gentle): (Option<f64>, Option<f64>) = (None, None);
    let mut cut = (0.0f64, 0.0f64);
    let mut aside_r = 30.0f64; // slide: how far a part at the edge may step aside
    // slide: a way is used only if at most this share of the signal nets must be routed again and no part further than max_far mm
    // (0: no limit). An edge step is meant to disturb a band along the edge, not the board.
    let (mut max_nets, mut max_far) = (1.0f64, 0.0f64);
    let mut warp = true; // compact: the step is taken from the emptiest columns and rows (warp=0: plain scaling)
    let mut plain = false; // compact: plain scaling only; exit 3 if that leaves a rule break
    let mut only_block = false; // slide: only the block push (quick: for finding the step size)
    let mut reanneal = false; // compact: also re-anneal afterwards (reanneal=1), as the squeeze loop does
    for x in &a[8..] {
        match x.split_once('=') {
            Some(("mode", v)) => mode = v.to_string(),
            Some(("steps", v)) => steps = v.parse().unwrap(),
            Some(("heat", f)) => heat = Some(rd(f)),
            Some(("pts", v)) => {
                pts = v.split(',').filter(|s| !s.is_empty()).map(|s| {
                    let (x, y) = s.split_once(':').expect("pts=x:y,x:y");
                    (x.parse::<f64>().unwrap(), y.parse::<f64>().unwrap())
                }).collect()
            }
            Some(("r", v)) => r = v.parse().unwrap(),
            Some(("aside", v)) => aside_r = v.parse().unwrap(),
            Some(("max_nets", v)) => max_nets = v.parse().unwrap(),
            Some(("max_far", v)) => max_far = v.parse().unwrap(),
            Some(("only", "block")) => only_block = true,
            Some(("plain", "1")) => plain = true,
            Some(("warp", v)) => warp = v != "0",
            Some(("cut", v)) => {
                let (x, y) = v.split_once(':').expect("cut=fx:fy");
                cut = (x.parse().unwrap(), y.parse().unwrap());
            }
            Some(("reanneal", v)) => reanneal = v == "1",
            Some(("max_pads", v)) => max_pads = v.parse().unwrap(),
            Some(("effort", v)) => effort = Some(v.parse().unwrap()),
            Some(("gentle", v)) => gentle = Some(v.parse().unwrap()),
            _ => panic!("unknown argument {x}"),
        }
    }
    let local = mode == "local";
    if mode == "slide" {
        let (w0, h0) = (base.get("w").f(), base.get("h").f());
        let sh = (-(w0 - w) * cut.0, -(h0 - h) * cut.1);
        // one direction, one side: push away from the edge that moved; otherwise the general push-apart
        let dir = match ((w0 - w).abs() > 1e-9, (h0 - h).abs() > 1e-9) {
            (true, false) if cut.0 == 0.0 => Some((-1.0, 0.0)),
            (true, false) if cut.0 == 1.0 => Some((1.0, 0.0)),
            (false, true) if cut.1 == 0.0 => Some((0.0, -1.0)),
            (false, true) if cut.1 == 1.0 => Some((0.0, 1.0)),
            _ => None,
        };
        let reach = (w0 - w).abs().max((h0 - h).abs()) + 0.2;
        let mut was = std::collections::HashMap::new();
        for q in base.get("parts").a() {
            was.insert(q.get("ref").s().to_string(), (q.get("x").f() + sh.0, q.get("y").f() + sh.1, q.get("rot").f()));
        }
        let npads: std::collections::HashMap<String, usize> =
            parts.get("parts").a().iter().map(|q| (q.get("ref").s().to_string(), q.get("rots").a()[0].get("pads").a().len())).collect();
        // two ways: push only; or the parts at the edge step aside first and only the rest is pushed.
        // The legal one that disturbs the fewest pins wins (those pins' nets are routed again; all others keep their tracks).
        let mut best: Option<(usize, usize, f64, String, f64, usize, usize)> = None;
        // nets by part, to count what a way costs: a net whose parts did not all move alike is routed again
        let planes: Vec<String> = match rules.get("plane_nets") { J::Arr(a) => a.iter().map(|x| x.s().to_string()).collect(), _ => vec![] };
        let mut net_parts: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        for q in parts.get("parts").a() {
            for pad in q.get("rots").a()[0].get("pads").a() {
                if let J::Str(nm) = &pad.a()[0] {
                    if !nm.is_empty() && nm != "GND" && !planes.contains(nm) {
                        net_parts.entry(nm.clone()).or_default().push(q.get("ref").s().to_string());
                    }
                }
            }
        }
        let step = (w0 - w).abs().max((h0 - h).abs());
        for way in 0..3 {
            if (way == 2 && dir.is_none()) || (only_block && way != 2) {
                continue;
            }
            let mut p = Placer::new(&parts, &rules, w, h, seed);
            p.cut = Some(sh);
            p.start(Some(&base));
            let aside = if way == 1 { p.step_aside(aside_r) } else { 0 };
            let left = match dir {
                Some(d) if way == 2 => p.push_block(d, step).0,
                Some(d) => p.push_in(d, reach, way == 1),
                None => p.settle(),
            };
            let tmp = format!("{out}.way{way}");
            let s = p.write(&tmp, seed);
            let now = rd(&tmp);
            let (mut moved, mut pins, mut far) = (0, 0, 0.0f64);
            let mut mv: std::collections::HashMap<String, (i64, i64, i64)> = std::collections::HashMap::new();
            for q in now.get("parts").a() {
                if let Some(&(x, y, r)) = was.get(q.get("ref").s()) {
                    let d = (q.get("x").f() - x).abs().max((q.get("y").f() - y).abs());
                    mv.insert(q.get("ref").s().to_string(), (((q.get("x").f() - x) * 1000.0).round() as i64, ((q.get("y").f() - y) * 1000.0).round() as i64, (q.get("rot").f() - r).round() as i64));
                    if d > 1e-4 || (q.get("rot").f() - r).abs() > 0.5 {
                        moved += 1;
                        pins += npads.get(q.get("ref").s()).copied().unwrap_or(0);
                        far = far.max(d);
                    }
                }
            }
            let again = net_parts.values().filter(|ps| ps.iter().any(|a| mv.get(a) != mv.get(&ps[0]))).count();
            println!("{}: moved {moved} part(s) with {pins} pin(s), {again} net(s) to route again, furthest {far:.2} mm, {aside} stepped aside, net length {:.0} mm, rule breaks {left:.4} mm2{}",
                if way == 0 { "push only" } else if way == 1 { "step aside, then push" } else { "block pushed as one" }, s.hpwl,
                if left > 1e-6 { format!(" ({})", p.breaks().join("; ")) } else { String::new() });
            let within = again as f64 <= max_nets * net_parts.len() as f64 && (max_far <= 0.0 || far <= max_far);
            if left <= 1e-6 && !within {
                println!("  not used: it disturbs more than the limits allow ({:.0}% of the nets routed again, no part further than {:.0} mm)", max_nets * 100.0, max_far);
            }
            if left <= 1e-6 && within && best.as_ref().map_or(true, |b| again < b.1) {
                best = Some((moved, again, far, tmp, s.hpwl, pins, way));
            }
        }
        for way in 0..3 {
            let tmp = format!("{out}.way{way}");
            if best.as_ref().map_or(false, |b| b.3 == tmp) {
                std::fs::rename(&tmp, out).unwrap();
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
        }
        match best {
            Some((moved, again, far, _, hp, pins, way)) => {
                println!("slid to {w} x {h}: moved {moved} part(s) with {pins} pin(s), {again} net(s) to route again, block {}, furthest {far:.2} mm, net length {hp:.0} mm (legal)", if way == 2 { "yes" } else { "no" });
                std::process::exit(0);
            }
            None => {
                println!("slid to {w} x {h}: no legal placement within the limits");
                std::process::exit(3);
            }
        }
    }
    assert!(local || mode == "compact", "mode=compact, mode=local or mode=slide");
    let flat = J::Obj(vec![("nx".into(), J::Num(1.0)), ("ny".into(), J::Num(1.0)), ("v".into(), J::Arr(vec![J::Num(0.0)]))]);
    let hj = heat.as_ref().unwrap_or(&flat);

    // The gentle shrink (the default for mode=compact): every part keeps its place in proportion to the
    // board, and only what then overlaps or sticks out is pushed apart. A 3% step moves a part by at most
    // 3% of its distance from the middle, so the next route meets the placement the last one solved.
    if !local && !reanneal {
        let mut p = Placer::new(&parts, &rules, w, h, seed);
        p.warp = warp;
        p.start(Some(&base));
        let left = p.settle();
        if left <= 1e-6 {
            let s = p.write(out, seed);
            println!("scaled to {w} x {h}: net length {:.0} mm, crowding {:.2} (legal), {:.1}s", s.hpwl, s.rudy, t0.elapsed().as_secs_f64());
            std::process::exit(0);
        }
        if plain {
            // the caller wants to know only whether the parts fit by scaling (it may then make the clear lanes shallower)
            println!("scaling left {left:.3} mm2 of rule breaks");
            std::process::exit(3);
        }
        println!("scaling left {left:.3} mm2 of rule breaks: compacting instead");
    }
    // compaction: from the larger board to this size in small cuts (as squeeze's `attempt`)
    let mut packed: Option<J> = None;
    if !local {
        let (w0, h0) = (base.get("w").f(), base.get("h").f());
        let tmp = format!("{out}.compact");
        let mut ok = true;
        for s in 1..=steps {
            let f = s as f64 / steps as f64;
            let (ws, hs) = if s == steps { (w, h) } else { (w0 + (w - w0) * f, h0 + (h - h0) * f) };
            let mut p = Placer::new(&parts, &rules, ws, hs, seed);
            p.set_heat(hj, 20.0);
            p.crop = true;
            p.start(Some(packed.as_ref().unwrap_or(&base)));
            let left = p.compact();
            p.write(&tmp, seed);
            if left > 1e-6 {
                ok = false;
                break;
            }
            packed = Some(rd(&tmp));
        }
        if ok && !reanneal {
            // The compacted placement is the result: parts only slid as far as the cut needed. (A warm anneal
            // after it, as the squeeze loop does on a tight board, re-places nearly every part on a board with
            // room to spare: seen on the plugin's first shrink step, 73 of 86 parts moved more than 10 mm.)
            std::fs::rename(&tmp, out).unwrap();
            println!("compacted to {w} x {h}: the parts slid in, no re-placement");
            std::process::exit(0);
        }
        let _ = std::fs::remove_file(&tmp);
        if !ok {
            packed = None;
        }
        println!("{}", if ok { "compacted" } else { "compaction left a rule break: scaled start used" });
    }
    let warm = packed.as_ref().unwrap_or(&base);
    let (effort, gentle) = (effort.unwrap_or(if local { 2.0 } else { 1.0 }), gentle.unwrap_or(if local { 1.0 } else { 0.25 }));
    let mut legal = false;
    for t in 0..2u64 {
        let sd = seed + 100_000 * t;
        let mut p = Placer::new(&parts, &rules, w, h, sd);
        if heat.is_some() {
            p.set_heat(hj, 20.0);
        }
        p.gentle = gentle;
        p.start(Some(warm));
        if local {
            let free = p.free_near(&pts, r, max_pads);
            if free == 0 {
                println!("no part near the faults that may move");
                std::process::exit(4);
            }
            println!("{free} part(s) may move");
        }
        p.anneal(true, effort);
        let s = p.write(out, sd);
        println!("placed {w} x {h}: net length {:.0} mm, crowding {:.2}, rule breaks {:.4} mm2 ({}), {:.1}s",
            s.hpwl, s.rudy, s.rules, if s.rules <= 1e-6 { "legal" } else { "NOT legal" }, t0.elapsed().as_secs_f64());
        if s.rules <= 1e-6 {
            legal = true;
            break;
        }
    }
    std::process::exit(if legal { 0 } else { 3 });
}
