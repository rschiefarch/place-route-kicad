// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
//! finish: the gridless finishing step on a grid-routed board.
//! Usage: finish problem.json result.json mask.bin out.json out_mask.bin [key=value ...]
//!   h=0.025      lattice the search may bend on, mm (clearances are exact whatever this is)
//!   pull=1       pull every track tight at any angle (0: leave the grid router's tracks as they are)
//!   soft=1       let a leftover net push other nets' tracks out of its way
//!   depth=4      how many levels deep that pushing may go
//!   max_exp=6000000   search effort per attempt
//!   secs=0       time limit in seconds for joining leftover nets (0: none); a net not joined by then stays
//!                open (the vias that pour nets' pads need are given afterwards without a limit)
//!   arcs=0       largest corner radius in mm: corners are rounded into arcs as the last step (0: off)
//! out.json and out_mask.bin go to plugin/apply_file.py in place of the router's files. See docs/how-it-works.md.

use routeralg::finish::F;
use routeralg::json::{self, esc, J};
use std::time::Instant;

fn ser(j: &J, s: &mut String) {
    match j {
        J::Null => s.push_str("null"),
        J::Bool(b) => s.push_str(if *b { "true" } else { "false" }),
        J::Num(x) => s.push_str(&format!("{x}")),
        J::Str(t) => s.push_str(&esc(t)),
        J::Arr(v) => {
            s.push('[');
            for (i, x) in v.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                ser(x, s);
            }
            s.push(']');
        }
        J::Obj(v) => {
            s.push('{');
            for (i, (k, x)) in v.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&esc(k));
                s.push(':');
                ser(x, s);
            }
            s.push('}');
        }
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 6 {
        eprintln!("usage: finish problem.json result.json mask.bin out.json out_mask.bin [h=0.025] [pull=1] [soft=1] [max_exp=N]");
        std::process::exit(2);
    }
    let (mut h, mut pull, mut soft, mut max_exp, mut depth, mut arcs) = (0.025, true, true, 6_000_000usize, 4usize, 0.0f64);
    let mut secs = 0.0f64;
    let mut tries = 8usize; // ways through other nets tried per leftover net (1: as before)
    for x in &a[6..] {
        match x.split_once('=') {
            Some(("h", v)) => h = v.parse().unwrap(),
            Some(("pull", v)) => pull = v != "0",
            Some(("soft", v)) => soft = v != "0",
            Some(("max_exp", v)) => max_exp = v.parse().unwrap(),
            Some(("depth", v)) => depth = v.parse().unwrap(),
            Some(("tries", v)) => tries = v.parse().unwrap(),
            Some(("arcs", v)) => arcs = v.parse().unwrap(),
            Some(("secs", v)) => secs = v.parse().unwrap(),
            _ => panic!("unknown argument {x}"),
        }
    }
    let t0 = Instant::now();
    let rd = |p: &str| json::parse(&std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{p}: {e}")));
    let (prob, res) = (rd(&a[1]), rd(&a[2]));
    let mut f = F::new(&prob, &res, h);
    f.max_exp = max_exp;
    f.tries = tries;
    if secs > 0.0 {
        f.deadline = Some(t0 + std::time::Duration::from_secs_f64(secs));
    }
    let name = |f: &F, v: &[usize]| v.iter().map(|&n| f.nets[n].name.clone()).collect::<Vec<_>>();
    let open0 = f.open_nets();
    let (l0, s0, v0) = f.totals();
    println!("in: {:.0} mm of signal track in {} segments, {} vias, {} net(s) open {:?}", l0, s0, v0, open0.len(), name(&f, &open0));

    let stage = |f: &mut F, depth: usize, what: &str| {
        let mut open = f.open_nets();
        open.sort_by_key(|&n| f.nets[n].name.clone());
        for n in open {
            if f.deadline.is_some_and(|d| Instant::now() > d) {
                println!("  {} {}: still open (time limit)  {:.1}s", what, f.nets[n].name, t0.elapsed().as_secs_f64());
                continue;
            }
            let ok = f.connect(n, depth);
            println!("  {} {}: {}  {:.1}s", what, f.nets[n].name, if ok { "joined" } else { "still open" }, t0.elapsed().as_secs_f64());
        }
    };
    stage(&mut f, 0, "free path");
    if pull {
        for _ in 0..2 {
            f.pull_all();
        }
        let (l1, s1, _) = f.totals();
        println!("pulled tight: {:.0} mm in {} segments  {:.1}s", l1, s1, t0.elapsed().as_secs_f64());
        stage(&mut f, 0, "free path after pulling");
    }
    if soft {
        for _ in 0..2 {
            stage(&mut f, depth, "making room");
        }
        if pull {
            f.pull_all();
        }
    }
    f.deadline = None; // pour nets' pads must get their vias whatever the time
    for n in 0..f.nets.len() {
        if f.nets[n].pour {
            let (need, done) = f.fan_out(n, if soft { depth } else { 0 });
            if need > 0 {
                println!("  {}: {} surface pad(s) had no via, {} given one  {:.1}s", f.nets[n].name, need, done, t0.elapsed().as_secs_f64());
            }
        }
    }
    if arcs > 0.0 {
        let (c, d) = f.round_all(arcs);
        println!("rounded {} of {} corners into arcs (up to {} mm radius)  {:.1}s", d, c, arcs, t0.elapsed().as_secs_f64());
    }
    let open1 = f.open_nets();
    let (l1, s1, v1) = f.totals();
    println!(
        "out: {:.0} mm of signal track in {} segments, {} vias, {} net(s) open {:?}, {:.1}s",
        l1, s1, v1, open1.len(), name(&f, &open1), t0.elapsed().as_secs_f64()
    );

    // the result file: every top-level field as it was, the signal nets replaced
    let J::Obj(top) = &res else { panic!("result file") };
    let mut nets_out: Vec<J> = vec![];
    let mut seen = std::collections::HashSet::new();
    let net_j = |f: &F, n: usize, open: bool| {
        let net = &f.nets[n];
        let tracks: Vec<J> = net.tracks.iter().filter_map(|t| {
            // straight pieces under 5 um (left where two cuts or an arc and a corner nearly meet) are
            // dropped: KiCad would report each as a dangling stub. The neighbour takes over its end point.
            let (mut tp, mut tm): (Vec<(f64, f64)>, Vec<Option<(f64, f64)>>) = (vec![t.pts[0]], vec![]);
            for i in 1..t.pts.len() {
                let m = t.mid.get(i - 1).copied().flatten();
                let last = *tp.last().unwrap();
                if m.is_none() && (t.pts[i].0 - last.0).hypot(t.pts[i].1 - last.1) < 0.005 {
                    if i + 1 == t.pts.len() && tp.len() > 1 {
                        *tp.last_mut().unwrap() = t.pts[i]; // the track's end point stays exact
                    }
                    continue;
                }
                tp.push(t.pts[i]);
                tm.push(m);
            }
            if tp.len() < 2 {
                return None;
            }
            let pts = tp.iter().map(|p| J::Arr(vec![J::Num((p.0 * 1e4).round() / 1e4), J::Num((p.1 * 1e4).round() / 1e4)])).collect();
            let mut o = vec![("layer".into(), J::Num(t.l as f64)), ("w".into(), J::Num(t.w)), ("pts".into(), J::Arr(pts))];
            if !t.mid.is_empty() {
                let mid = tm.iter().map(|m| match m {
                    Some(q) => J::Arr(vec![J::Num((q.0 * 1e4).round() / 1e4), J::Num((q.1 * 1e4).round() / 1e4)]),
                    None => J::Null,
                }).collect();
                o.push(("mid".into(), J::Arr(mid)));
            }
            Some(J::Obj(o))
        }).collect();
        let vias: Vec<J> = net.vias.iter().map(|p| J::Arr(vec![J::Num((p.0 * 1e4).round() / 1e4), J::Num((p.1 * 1e4).round() / 1e4)])).collect();
        J::Obj(vec![
            ("name".into(), J::Str(net.name.clone())),
            ("width".into(), J::Num(net.w)),
            ("via_d".into(), J::Num(2.0 * net.via_r)),
            ("via_drill".into(), J::Num(net.via_drill)),
            ("failed".into(), J::Bool(open)),
            ("tracks".into(), J::Arr(tracks)),
            ("vias".into(), J::Arr(vias)),
        ])
    };
    let idx: std::collections::HashMap<String, usize> = f.nets.iter().enumerate().map(|(i, n)| (n.name.clone(), i)).collect();
    for nj in res.get("nets").a() {
        match idx.get(nj.get("name").s()) {
            Some(&n) if f.nets[n].rip || f.nets[n].pour && f.nets[n].changed => {
                seen.insert(n);
                nets_out.push(net_j(&f, n, open1.contains(&n)));
            }
            _ => nets_out.push(nj.clone()),
        }
    }
    for n in 0..f.nets.len() {
        if f.nets[n].rip && !seen.contains(&n) && !f.nets[n].tracks.is_empty() {
            nets_out.push(net_j(&f, n, open1.contains(&n)));
        }
    }
    let mut out: Vec<(String, J)> = vec![];
    for (k, v) in top {
        if k == "nets" {
            out.push((k.clone(), J::Arr(std::mem::take(&mut nets_out))));
        } else if k == "stats" {
            let J::Obj(st) = v else { panic!("stats") };
            let mut st: Vec<(String, J)> = st.iter().filter(|(k, _)| !k.starts_with("finish_")).cloned().collect();
            st.push(("finish_open".into(), J::Arr(name(&f, &open1).into_iter().map(J::Str).collect())));
            st.push(("finish_mm".into(), J::Num((l1 * 10.0).round() / 10.0)));
            st.push(("finish_segments".into(), J::Num(s1 as f64)));
            st.push(("finish_vias".into(), J::Num(v1 as f64)));
            st.push(("finish_seconds".into(), J::Num((t0.elapsed().as_secs_f64() * 10.0).round() / 10.0)));
            out.push((k.clone(), J::Obj(st)));
        } else {
            out.push((k.clone(), v.clone()));
        }
    }
    let mut s = String::new();
    ser(&J::Obj(out), &mut s);
    s.push('\n');
    std::fs::write(&a[4], s).expect("write result");
    let mut mask = std::fs::read(&a[3]).expect("read mask");
    let (g, mnx, mny) = (res.get("grid").f(), res.get("nx").f() as usize, res.get("ny").f() as usize);
    f.clear_mask(&mut mask, g, mnx, mny);
    std::fs::write(&a[5], mask).expect("write mask");
}
