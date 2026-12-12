// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
//! Placer: simulated annealing over part positions and rotations on a fixed board outline.
//!
//! Score (lower is better):
//! * net length: half the perimeter of each net's bounding box (ground excluded: it is poured);
//! * crowding: RUDY (Spindler and Johannes 2007) spreads each net's expected track length evenly over
//!   its bounding box; tiles whose expected track density exceeds a share of what two layers can carry
//!   are charged by the square of the excess, so parts are spread where tracks will need room;
//! * rule breaks, as overlapping area: courtyards overlapping each other or the board edge, the mounting
//!   holes, the DevKit's antenna keep-out, through-hole or hot parts under the DevKit, and pads of other
//!   nets inside the optos' isolation area (which follows the field-side pads wherever they go).
//!
//! Moves: shift a part or group (the shift shrinks as the temperature falls), turn a free part a quarter,
//! or swap two free parts. Edge units (the radio boards) only slide along their edge. The rule weight
//! rises during the run, and a last pass at near-zero temperature removes what overlap is left.
//! Positions stay on a 0.05 mm grid throughout.

use crate::json::{esc, J};
use std::collections::HashMap;
use std::fmt::Write as _;

#[derive(Clone)]
struct Pad {
    net: i32,
    dx: f64,
    dy: f64,
    hw: f64,
    hh: f64,
    /// Outward direction of the pad when it sits in a fine-pitch pin row (rule "side"), else (0, 0).
    out: (f64, f64),
}
struct Rot {
    cy: (f64, f64, f64, f64),
    pads: Vec<Pad>,
}
struct Part {
    name: String,
    tall: bool,   // may not go under the DevKit
    spread: bool, // keeps apart from the other spread parts (fiducials)
    rots: Vec<Rot>,
    unit: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Free,
    Left,
    Right,
}

struct Unit {
    members: Vec<(usize, f64, f64, i32)>, // part, offset, fixed rotation (-1: the unit's own)
    side: Side,
    inset: f64,
    body: Option<(f64, f64, f64, f64)>,    // relative to the anchor: low parts only underneath
    keepout: Option<(f64, f64, f64, f64)>, // relative to the anchor: nothing (written to the board)
    clear: Vec<(f64, f64, f64, f64)>,      // relative to the anchor: no other parts
}

pub struct Placer {
    w: f64,
    h: f64,
    edge: f64,
    hole: f64,
    spread_min: f64,
    iso_margin: f64,
    cap: f64,
    parts: Vec<Part>,
    units: Vec<Unit>,
    nets: Vec<String>,
    pins: Vec<Vec<(usize, usize)>>, // net -> (part, pad index)
    field: Vec<bool>,
    rudy_net: Vec<bool>,
    wired: Vec<bool>,
    // state
    ux: Vec<f64>,
    uy: Vec<f64>,
    ur: Vec<usize>,
    px: Vec<f64>,
    py: Vec<f64>,
    pr: Vec<usize>,
    bb: Vec<(f64, f64, f64, f64)>,
    // crowding map
    tile: f64,
    tx: usize,
    ty: usize,
    dens: Vec<f64>,
    // weights
    w_rule: f64,
    w_rudy: f64,
    w_side: f64,
    /// Rule "bring_home": the final pass for small parts stranded away from what they connect to.
    home: bool,
    /// Cost in mm of one crossing between the straight lines of two 2-pin nets (rule "crossing_weight").
    w_cross: f64,
    /// Rule "crossing_short" (mm, 0 = off): a crossing counts 1 + this / the shorter line's length (at least 1 mm).
    /// Two long lines that cross have room to sort it out anywhere along them; two short ones between close parts do not.
    cross_short: f64,
    /// The wired 2-pin nets, for the crossing count.
    two: Vec<usize>,
    /// The straight line of every 2-pin wired net as the parts stand (kept up to date by change, undo, rebuild).
    segc: Vec<(f64, f64, f64, f64)>,
    heat: Option<(usize, usize, Vec<f64>)>,
    w_heat: f64,
    /// How hard a warm start is shaken: scales its temperature and step (1.0 = as before; 0.25 = a nudge).
    pub gentle: f64,
    /// Start the cooling at this stage of 100 (0 = from the top). With the big parts already where they
    /// belong, a start part-way down leaves them near there while the small parts still roam.
    pub first_stage: usize,
    held_scaled: bool,
    held_w: (f64, f64), // rules held_side, held_crossing: factors on the two weights when parts are held
    /// `start` from a placement of a larger board: cut the same margin off every side instead of scaling
    /// everything (see `compact`)
    pub crop: bool,
    /// `start` from a placement of a larger board: take the size difference from the emptiest columns and
    /// rows (see `warp_map`) instead of scaling every position alike
    pub warp: bool,
    /// Warm start with one side cut off (adjust mode=slide): the parts keep their places and are shifted by this (mm).
    pub cut: Option<(f64, f64)>,
    /// moves are slides only: no swapping two parts, no turning one (set by `compact`)
    slide_only: bool,
    /// units that stay exactly where the warm start put them (see `free_near`); empty: all may move
    frozen: Vec<bool>,
    /// Parts that must not be moved by the placer (parts.json: "fixed": true, a locked footprint; or
    /// "corner": "tl" | "tr" | "bl" | "br", a part that keeps its distance from that corner of the board).
    /// name -> (x, y, rotation on the source board, corner)
    fixed: HashMap<String, (f64, f64, usize, Option<(bool, bool)>)>,
    src_size: (f64, f64), // the source board's size (parts.json "w", "h"), for corner parts
    pinned: Vec<bool>,
    /// Parts on an edge that may slide along it (parts.json "edge": "l" | "r" | "t" | "b"): the part keeps
    /// its distance from that edge and its rotation. name -> (x, y, rotation on the source board, edge 0..3)
    rails: HashMap<String, (f64, f64, usize, u8)>,
    /// per unit, after `start`: (edge: 0 left, 1 right, 2 top, 3 bottom; the anchor's held coordinate)
    rail: Vec<Option<(u8, f64)>>,
    /// Strips of board claimed by held parts that lie along an edge (rule "row_clear", after `start`): the
    /// part's depth from that edge, for the whole length of the edge. A big free part in such a strip stands
    /// in line with the held part and sets the least width (or height) the board can shrink to.
    strips: Vec<(f64, f64, f64, f64)>,
    strip_big: f64, // a free part counts as big when a courtyard side is over this (mm, 8 by default); 0: the rule is off
    strip_share: f64, // the held part claims its strip only if longer than this share of the board along that edge
    /// Nets a part belongs to besides those of its pads: the decoupling links (rule "decouple").
    extra: Vec<Vec<usize>>,
    pin: Vec<(f64, f64, usize)>, // where a pinned unit stands (anchor and rotation)
    /// parts whose overlap hardly counts for the moment (see `legalize`: making room for a big part)
    ghost: Vec<bool>,
    rng: u64,
}

fn inter(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> f64 {
    let w = a.2.min(b.2) - a.0.max(b.0);
    let h = a.3.min(b.3) - a.1.max(b.1);
    if w > 0.0 && h > 0.0 {
        w * h
    } else {
        0.0
    }
}
fn area(a: (f64, f64, f64, f64)) -> f64 {
    (a.2 - a.0).max(0.0) * (a.3 - a.1).max(0.0)
}
fn snap(v: f64) -> f64 {
    (v / 0.05).round() * 0.05
}
fn r4(v: &J) -> (f64, f64, f64, f64) {
    let a = v.a();
    (a[0].f(), a[1].f(), a[2].f(), a[3].f())
}

pub struct Score {
    pub side: f64,
    pub cross: f64,
    pub hpwl: f64,
    pub rudy: f64,
    pub rules: f64,
}

impl Placer {
    pub fn new(parts_j: &J, rules: &J, w: f64, h: f64, seed: u64) -> Placer {
        let field_names: Vec<String> = parts_j.get("field").a().iter().map(|v| v.s().to_string()).collect();
        let mut nets: Vec<String> = vec![];
        let mut netidx: HashMap<String, usize> = HashMap::new();
        let mut parts = vec![];
        let mut pidx = HashMap::new();
        let mut near: Vec<Option<String>> = vec![]; // per part: the chip it names (footprint field Colocate)
        for pj in parts_j.get("parts").a() {
            let rots = pj
                .get("rots")
                .a()
                .iter()
                .map(|rj| Rot {
                    cy: r4(rj.get("cy")),
                    pads: rj
                        .get("pads")
                        .a()
                        .iter()
                        .map(|q| {
                            let q = q.a();
                            let name = q[0].s();
                            let net = if name.is_empty() {
                                -1
                            } else {
                                *netidx.entry(name.to_string()).or_insert_with(|| {
                                    nets.push(name.to_string());
                                    nets.len() - 1
                                }) as i32
                            };
                            Pad { net, dx: q[1].f(), dy: q[2].f(), hw: q[3].f(), hh: q[4].f(), out: (0.0, 0.0) }
                        })
                        .collect(),
                })
                .collect();
            pidx.insert(pj.get("ref").s().to_string(), parts.len());
            near.push(match pj.get("near") { J::Str(s) if !s.is_empty() => Some(s.clone()), _ => None });
            parts.push(Part {
                name: pj.get("ref").s().to_string(),
                tall: pj.get("tht").b(),
                spread: false,
                rots,
                unit: usize::MAX,
            });
        }
        // Pin sides (rule "side": weight, absent or 0: off). A track cannot leave a fine-pitch pin row inwards,
        // under the chip: a connection whose other end lies behind the row has to go round the chip, which the
        // bounding-box length does not see. Each pad of such a row (6 pins or more at 1.0 mm pitch or finer)
        // gets its outward direction here; `net_wrong` charges the distance the other end lies behind it.
        let w_side = if let J::Num(v) = rules.get("side") { *v } else { 0.0 };
        if w_side > 0.0 {
            for part in parts.iter_mut() {
                for rot in part.rots.iter_mut() {
                    let c = rot.cy;
                    let lim = 0.3 * (c.2 - c.0).min(c.3 - c.1);
                    let mut rows: [Vec<(usize, f64)>; 4] = [vec![], vec![], vec![], vec![]];
                    for (i, q) in rot.pads.iter().enumerate() {
                        let d = [q.dx - c.0, q.dy - c.1, c.2 - q.dx, c.3 - q.dy];
                        let side = (0..4).min_by(|&a, &b| d[a].partial_cmp(&d[b]).unwrap()).unwrap();
                        if d[side] < lim {
                            rows[side].push((i, if side % 2 == 0 { q.dy } else { q.dx }));
                        }
                    }
                    for side in 0..4 {
                        let r = &mut rows[side];
                        if r.len() < 6 {
                            continue;
                        }
                        r.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
                        let mut gaps: Vec<f64> = r.windows(2).map(|w| w[1].1 - w[0].1).collect();
                        gaps.sort_by(|a, b| a.partial_cmp(b).unwrap());
                        let pitch = gaps[gaps.len() / 2];
                        if pitch > 1.0 || pitch <= 0.0 {
                            continue;
                        }
                        let out = [(-1.0, 0.0), (0.0, -1.0), (1.0, 0.0), (0.0, 1.0)][side];
                        for &(i, _) in r.iter() {
                            rot.pads[i].out = out;
                        }
                    }
                }
            }
        }
        // Escape room: a row of fine-pitch pins needs board next to it for its tracks to fan out and for the
        // vias that take half of them to the other side. The courtyard is widened on each such side, so
        // neither another part nor the board edge can close the row in. Rule "escape" (absent: off):
        // base + per_pin * pins in the row, at most max; rows under min_pins or over max_pitch get none;
        // a coarser pitch needs less (scaled by 0.65 mm / pitch, at most 1).
        if let J::Obj(_) = rules.get("escape") {
            let ej = rules.get("escape");
            let (base, maxh) = (ej.get("base").f(), ej.get("max").f());
            let per = if let J::Num(v) = ej.get("per_pin") { *v } else { 0.0 };
            let (minp, maxp) = (ej.get("min_pins").f() as usize, ej.get("max_pitch").f());
            // "used_room" (optional): the room then depends on how much of the row is in use, not on its
            // length: base + used_room * (pins of the row that have a net / pins of the row). A short row with
            // every pin in use needs as deep a lane as a long one (its tracks must drop through staggered
            // vias or turn aside in front of whatever stands there); a row with few pins in use needs little.
            let used_room = match ej.get("used_room") {
                J::Num(v) => Some(*v),
                _ => None,
            };
            for part in parts.iter_mut() {
                for rot in part.rots.iter_mut() {
                    let c = rot.cy;
                    let lim = 0.3 * (c.2 - c.0).min(c.3 - c.1);
                    // pads of each side (left, top, right, bottom), as their position along that side
                    let mut rows: [Vec<f64>; 4] = [vec![], vec![], vec![], vec![]];
                    let mut used = [0usize; 4];
                    for q in &rot.pads {
                        let d = [q.dx - c.0, q.dy - c.1, c.2 - q.dx, c.3 - q.dy];
                        let side = (0..4).min_by(|&a, &b| d[a].partial_cmp(&d[b]).unwrap()).unwrap();
                        if d[side] < lim {
                            rows[side].push(if side % 2 == 0 { q.dy } else { q.dx });
                            if q.net >= 0 {
                                used[side] += 1;
                            }
                        }
                    }
                    let mut halo = [0.0f64; 4];
                    for side in 0..4 {
                        let r = &mut rows[side];
                        if r.len() < minp.max(2) {
                            continue;
                        }
                        r.sort_by(|a, b| a.partial_cmp(b).unwrap());
                        let mut gaps: Vec<f64> = r.windows(2).map(|w| w[1] - w[0]).collect();
                        gaps.sort_by(|a, b| a.partial_cmp(b).unwrap());
                        let pitch = gaps[gaps.len() / 2];
                        if pitch > maxp || pitch <= 0.0 {
                            continue;
                        }
                        let room = match used_room {
                            Some(u) => base + u * used[side] as f64 / r.len() as f64,
                            None => base + per * r.len() as f64,
                        };
                        halo[side] = (room * (0.65 / pitch).min(1.0)).min(maxh);
                    }
                    rot.cy = (c.0 - halo[0], c.1 - halo[1], c.2 + halo[2], c.3 + halo[3]);
                }
            }
        }
        let mut spread_min = 0.0;
        if let J::Obj(_) = rules.get("spread") {
            spread_min = rules.get("spread").get("min_share").f() * w.min(h);
            for v in rules.get("spread").get("parts").a() {
                if let Some(&k) = pidx.get(v.s()) {
                    parts[k].spread = true;
                }
            }
        }
        for v in rules.get("not_under_body").a() {
            if let Some(&k) = pidx.get(v.s()) {
                parts[k].tall = true;
            }
        }
        let mut units = vec![];
        let mut mk = |parts: &mut Vec<Part>, uj: &J, side: Side| {
            let u = units.len();
            let members: Vec<(usize, f64, f64, i32)> = uj
                .get("parts")
                .a()
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let k = pidx[n.s()];
                    parts[k].unit = u;
                    let o = uj.get("offsets").a()[i].a();
                    (k, o[0].f(), o[1].f(), uj.get("rots").a()[i].f() as i32)
                })
                .collect();
            let opt = |k: &str| match uj.get(k) {
                J::Arr(_) => Some(r4(uj.get(k))),
                _ => None,
            };
            units.push(Unit {
                members,
                side,
                inset: match uj.get("inset") {
                    J::Num(x) => *x,
                    _ => 0.0,
                },
                body: opt("body"),
                keepout: opt("keepout"),
                clear: match uj.get("clear") {
                    J::Arr(v) => v.iter().map(r4).collect(),
                    _ => vec![],
                },
            });
        };
        for uj in rules.get("edge_units").a() {
            let side = if uj.get("side").s() == "left" { Side::Left } else { Side::Right };
            mk(&mut parts, uj, side);
        }
        for uj in rules.get("groups").a() {
            mk(&mut parts, uj, Side::Free);
        }
        for k in 0..parts.len() {
            if parts[k].unit == usize::MAX {
                parts[k].unit = units.len();
                units.push(Unit { members: vec![(k, 0.0, 0.0, -1)], side: Side::Free, inset: 0.0, body: None, keepout: None, clear: vec![] });
            }
        }
        let mut pins = vec![vec![]; nets.len()];
        for (k, p) in parts.iter().enumerate() {
            for (i, q) in p.rots[0].pads.iter().enumerate() {
                if q.net >= 0 {
                    pins[q.net as usize].push((k, i));
                }
            }
        }
        // Decoupling links (rule "decouple": true). A capacitor between a supply and ground has nothing that
        // pulls it to the chip it serves: on a plane net it has no track at all, and on a wired supply net of
        // many pins the bounding box is already spanned by the regulator and the chip, so the capacitor may sit
        // anywhere inside it. Each such capacitor (two pads, one on ground or a plane, the other on a plane
        // supply or on a wired net of 4 pins or more) is tied to one pin of that supply on a chip (8 pads or
        // more) by a link that counts as a two-pin net: chips with the most pads first, one capacitor per
        // supply pin, then round again while capacitors are left.
        let planes0: Vec<&str> = rules.get("plane_nets").a().iter().map(|v| v.s()).collect();
        let on_plane = |n: i32| n >= 0 && (nets[n as usize] == "GND" || planes0.contains(&nets[n as usize].as_str()));
        let supply = |n: i32| n >= 0 && nets[n as usize] != "GND" && (planes0.contains(&nets[n as usize].as_str()) || pins[n as usize].len() >= 4);
        let mut links: Vec<((usize, usize), (usize, usize))> = vec![];
        // A part that names another part (key "near": that part's reference, from the footprint field
        // `Colocate`) is tied to it by such a link, whatever the rule "decouple" says: from its pad on a net the
        // two share (a signal or wired supply before a plane supply before ground) to the other part's least
        // used pad on that net, or first pad to first pad if they share no net. A bypass capacitor that names its
        // chip so ends up beside one of that chip's supply pins.
        let mut named: Vec<(usize, usize, usize, usize)> = vec![]; // part, its pad, the part it names, that part's pad
        for c in 0..parts.len() {
            let Some(&k) = near[c].as_ref().and_then(|r| pidx.get(r)) else { continue };
            let p = &parts[c].rots[0].pads;
            if p.is_empty() || k == c || parts[k].rots[0].pads.is_empty() {
                continue;
            }
            let has = |n: i32| n >= 0 && parts[k].rots[0].pads.iter().any(|q| q.net == n);
            let np = p.len();
            let ci = (0..np).find(|&i| has(p[i].net) && !on_plane(p[i].net)).or((0..np).find(|&i| has(p[i].net) && nets[p[i].net as usize] != "GND")).or((0..np).find(|&i| has(p[i].net))).unwrap_or(0);
            let net = p[ci].net;
            let count = |i: usize| named.iter().filter(|e| e.2 == k && e.3 == i).count();
            let pi = (0..parts[k].rots[0].pads.len()).filter(|&i| has(net) && parts[k].rots[0].pads[i].net == net).min_by_key(|&i| (count(i), i)).unwrap_or(0);
            named.push((c, ci, k, pi));
            links.push(((c, ci), (k, pi)));
        }
        if matches!(rules.get("decouple"), J::Bool(true)) {
            // (capacitor, its supply pad)
            let caps: Vec<(usize, usize)> = (0..parts.len())
                .filter_map(|k| {
                    let p = &parts[k].rots[0].pads;
                    if p.len() != 2 || p[0].net == p[1].net || named.iter().any(|e| e.0 == k) {
                        return None;
                    }
                    if on_plane(p[1].net) && supply(p[0].net) {
                        Some((k, 0))
                    } else if on_plane(p[0].net) && supply(p[1].net) {
                        Some((k, 1))
                    } else {
                        None
                    }
                })
                .collect();
            let mut chips: Vec<usize> = (0..parts.len()).filter(|&k| parts[k].rots[0].pads.len() >= 8).collect();
            chips.sort_by_key(|&k| (std::cmp::Reverse(parts[k].rots[0].pads.len()), k));
            let mut spots: Vec<(usize, usize, i32)> = vec![];
            for &k in &chips {
                for (i, q) in parts[k].rots[0].pads.iter().enumerate() {
                    if supply(q.net) {
                        spots.push((k, i, q.net));
                    }
                }
            }
            // pins already taken by a capacitor that names its chip count as used
            let mut used: Vec<usize> = spots.iter().map(|s| named.iter().filter(|e| e.2 == s.0 && e.3 == s.1).count()).collect();
            for &(c, ci) in &caps {
                let net = parts[c].rots[0].pads[ci].net;
                // the least used pin of the capacitor's own supply, in chip order
                if let Some(si) = (0..spots.len()).filter(|&si| spots[si].2 == net).min_by_key(|&si| (used[si], si)) {
                    used[si] += 1;
                    links.push(((c, ci), (spots[si].0, spots[si].1)));
                }
            }
        }
        let mut extra: Vec<Vec<usize>> = vec![vec![]; parts.len()];
        for (li, &(a, b)) in links.iter().enumerate() {
            let n = nets.len();
            nets.push(format!("decouple#{li}"));
            pins.push(vec![a, b]);
            extra[a.0].push(n);
            extra[b.0].push(n);
        }
        let field = nets.iter().map(|n| field_names.contains(n)).collect();
        // nets that need tracks: not ground, and not a net with its own plane (rule "plane_nets")
        let planes: Vec<&str> = rules.get("plane_nets").a().iter().map(|v| v.s()).collect();
        let wired: Vec<bool> = nets.iter().map(|n| n != "GND" && !planes.contains(&n.as_str())).collect();
        let rudy_net = (0..nets.len()).map(|i| wired[i] && pins[i].len() >= 2 && pins[i].len() <= 16).collect();
        let tile = 2.0;
        let (tx, ty) = ((w / tile).ceil() as usize, (h / tile).ceil() as usize);
        let (np, nu, nn) = (parts.len(), units.len(), nets.len());
        let two: Vec<usize> = (0..nn).filter(|&n| wired[n] && pins[n].len() == 2).collect();
        Placer {
            w,
            h,
            edge: rules.get("edge").f(),
            spread_min,
            hole: rules.get("hole_keep").f(),
            iso_margin: rules.get("iso_margin").f(),
            cap: rules.get("rudy_cap").f(),
            parts,
            units,
            nets,
            pins,
            field,
            rudy_net,
            wired,
            ux: vec![0.0; nu],
            uy: vec![0.0; nu],
            ur: vec![0; nu],
            px: vec![0.0; np],
            py: vec![0.0; np],
            pr: vec![0; np],
            bb: vec![(0.0, 0.0, 0.0, 0.0); nn],
            tile,
            tx,
            ty,
            dens: vec![0.0; tx * ty],
            w_rule: 2.0,
            w_rudy: if let J::Num(v) = rules.get("crowding_weight") { *v } else { 30.0 },
            w_side,
            home: matches!(rules.get("bring_home"), J::Bool(true)),
            w_cross: if let J::Num(v) = rules.get("crossing_weight") { *v } else { 0.0 },
            cross_short: if let J::Num(v) = rules.get("crossing_short") { *v } else { 0.0 },
            two,
            segc: vec![],
            heat: None,
            w_heat: 0.0,
            gentle: 1.0,
            first_stage: 0,
            warp: false,
            held_scaled: false,
            held_w: (if let J::Num(v) = rules.get("held_side") { *v } else { 0.3 }, if let J::Num(v) = rules.get("held_crossing") { *v } else { 1.0 / 3.0 }),
            crop: false,
            cut: None,
            slide_only: false,
            frozen: vec![],
            fixed: parts_j
                .get("parts")
                .a()
                .iter()
                .filter_map(|pj| {
                    let corner = match pj.get("corner") {
                        J::Str(c) if c.len() == 2 => Some((c.ends_with('r'), c.starts_with('b'))),
                        _ => None,
                    };
                    if corner.is_some() || matches!(pj.get("fixed"), J::Bool(true)) {
                        Some((pj.get("ref").s().to_string(), (pj.get("x").f(), pj.get("y").f(), pj.get("rot").f() as usize, corner)))
                    } else {
                        None
                    }
                })
                .collect(),
            src_size: match (parts_j.get("w"), parts_j.get("h")) {
                (J::Num(a), J::Num(b)) => (*a, *b),
                _ => (w, h),
            },
            pinned: vec![false; nu],
            rails: parts_j
                .get("parts")
                .a()
                .iter()
                .filter_map(|pj| match pj.get("edge") {
                    J::Str(c) if "lrtb".contains(c.as_str()) && c.len() == 1 && !matches!(pj.get("corner"), J::Str(_)) => {
                        Some((pj.get("ref").s().to_string(), (pj.get("x").f(), pj.get("y").f(), pj.get("rot").f() as usize, "lrtb".find(c.as_str()).unwrap() as u8)))
                    }
                    _ => None,
                })
                .collect(),
            rail: vec![None; nu],
            strips: vec![],
            strip_share: if let J::Num(v) = rules.get("row_clear_share") { *v } else { 0.5 },
            strip_big: if matches!(rules.get("row_clear"), J::Bool(false)) { 0.0 } else if let J::Num(v) = rules.get("row_clear_big") { *v } else { 8.0 },
            extra,
            pin: vec![(0.0, 0.0, 0); nu],
            ghost: vec![false; np],
            rng: seed.wrapping_mul(0x9E3779B97F4A7C15) | 1,
        }
    }

    fn rand(&mut self) -> f64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 11) as f64 / (1u64 << 53) as f64
    }

    // ------------------------------------------------------------ geometry
    fn anchor_ok(&self, u: usize, x: f64, y: f64) -> (f64, f64) {
        if self.pinned[u] {
            return (self.pin[u].0, self.pin[u].1);
        }
        if let Some((e, c)) = self.rail[u] {
            return if e < 2 { (c, snap(y.clamp(0.0, self.h))) } else { (snap(x.clamp(0.0, self.w)), c) };
        }
        let un = &self.units[u];
        let x = match un.side {
            Side::Free => x,
            Side::Left => un.inset,
            Side::Right => self.w - un.inset,
        };
        (snap(x.clamp(0.0, self.w)), snap(y.clamp(0.0, self.h)))
    }
    fn set_unit(&mut self, u: usize) {
        for m in 0..self.units[u].members.len() {
            let (k, dx, dy, r) = self.units[u].members[m];
            self.px[k] = self.ux[u] + dx;
            self.py[k] = self.uy[u] + dy;
            self.pr[k] = if r >= 0 { r as usize } else { self.ur[u] };
        }
    }
    fn cy(&self, k: usize) -> (f64, f64, f64, f64) {
        let c = self.parts[k].rots[self.pr[k]].cy;
        (self.px[k] + c.0 - 0.025, self.py[k] + c.1 - 0.025, self.px[k] + c.2 + 0.025, self.py[k] + c.3 + 0.025)
    }
    fn pad_rect(&self, k: usize, i: usize) -> (f64, f64, f64, f64) {
        let q = &self.parts[k].rots[self.pr[k]].pads[i];
        let (x, y) = (self.px[k] + q.dx, self.py[k] + q.dy);
        (x - q.hw, y - q.hh, x + q.hw, y + q.hh)
    }
    fn net_bb(&self, n: usize) -> (f64, f64, f64, f64) {
        let mut b = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &(k, i) in &self.pins[n] {
            let q = &self.parts[k].rots[self.pr[k]].pads[i];
            let (x, y) = (self.px[k] + q.dx, self.py[k] + q.dy);
            b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
        }
        b
    }
    /// Wrong-way distance of net n (rule "side"): for each of its pads in a fine-pitch pin row, how far the
    /// middle of the net's other pins lies behind that row. Nets of 2 to 4 pins only.
    fn net_wrong(&self, n: usize) -> f64 {
        let p = &self.pins[n];
        if self.w_side <= 0.0 || !self.wired[n] || p.len() < 2 || p.len() > 4 {
            return 0.0;
        }
        let mut pos = [(0.0, 0.0, (0.0, 0.0)); 4];
        let (mut sx, mut sy, mut any) = (0.0, 0.0, false);
        for (j, &(k, i)) in p.iter().enumerate() {
            let q = &self.parts[k].rots[self.pr[k]].pads[i];
            pos[j] = (self.px[k] + q.dx, self.py[k] + q.dy, q.out);
            sx += pos[j].0;
            sy += pos[j].1;
            any |= q.out != (0.0, 0.0);
        }
        if !any {
            return 0.0;
        }
        let m = (p.len() - 1) as f64;
        let mut c = 0.0;
        for &(x, y, o) in &pos[..p.len()] {
            if o != (0.0, 0.0) {
                let ahead = ((sx - x) / m - x) * o.0 + ((sy - y) / m - y) * o.1;
                c += (-ahead).max(0.0);
            }
        }
        c
    }
    /// The two ends of 2-pin net n.
    fn seg(&self, n: usize) -> (f64, f64, f64, f64) {
        let e = |j: usize| {
            let (k, i) = self.pins[n][j];
            let q = &self.parts[k].rots[self.pr[k]].pads[i];
            (self.px[k] + q.dx, self.py[k] + q.dy)
        };
        let (a, b) = (e(0), e(1));
        (a.0, a.1, b.0, b.1)
    }
    /// Crossings (rule "crossing_weight") that involve the given nets: straight lines of 2-pin nets that
    /// cross. On two layers every crossing costs a via pair or a way round, and a bus whose order is
    /// reversed between two chips is a knot of them; the bounding-box length sees none of it.
    fn crossings(&self, nets: &[usize]) -> f64 {
        if self.w_cross <= 0.0 {
            return 0.0;
        }
        let ccw = |a: (f64, f64), b: (f64, f64), c: (f64, f64)| (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
        let mut c = 0.0f64;
        let l0 = self.cross_short;
        let len = |a: (f64, f64), b: (f64, f64)| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();
        for &n in nets {
            if !self.wired[n] || self.pins[n].len() != 2 {
                continue;
            }
            let s = self.seg(n);
            let (a, b) = ((s.0, s.1), (s.2, s.3));
            let la = len(a, b);
            for &m in &self.two {
                // a pair inside `nets` is counted once, by its lower net
                if m == n || (m < n && nets.binary_search(&m).is_ok()) {
                    continue;
                }
                // nets being moved are measured afresh; all others stand where the cache has them
                let t = if nets.binary_search(&m).is_ok() || self.segc.len() != self.nets.len() { self.seg(m) } else { self.segc[m] };
                let (p, q) = ((t.0, t.1), (t.2, t.3));
                if ccw(a, b, p) * ccw(a, b, q) < 0.0 && ccw(p, q, a) * ccw(p, q, b) < 0.0 {
                    c += if l0 > 0.0 { 1.0 + l0 / la.min(len(p, q)).max(1.0) } else { 1.0 };
                }
            }
        }
        c
    }
    /// (body, keep-out, clear areas) of unit u on the board
    fn unit_rects(&self, u: usize) -> (Vec<(f64, f64, f64, f64)>, Vec<(f64, f64, f64, f64)>, Vec<(f64, f64, f64, f64)>) {
        let un = &self.units[u];
        let a = |r: (f64, f64, f64, f64)| (self.ux[u] + r.0, self.uy[u] + r.1, self.ux[u] + r.2, self.uy[u] + r.3);
        (un.body.map(a).into_iter().collect(), un.keepout.map(a).into_iter().collect(), un.clear.iter().map(|&r| a(r)).collect())
    }

    /// Rule-break area of part k against the board and the fixed areas, plus its overlap with every part
    /// not in `skip` (pairs inside the moving set are counted by the lower index only).
    /// Area of a big free part inside the strips claimed by held parts along an edge (see `strips`).
    fn strip_hit(&self, k: usize, c: (f64, f64, f64, f64)) -> f64 {
        if self.strips.is_empty() || self.pinned[self.parts[k].unit] || (c.2 - c.0).max(c.3 - c.1) <= self.strip_big {
            return 0.0;
        }
        self.strips.iter().map(|&r| inter(c, r)).sum()
    }
    fn part_rules(&self, k: usize, moving: &[usize]) -> f64 {
        let c = self.cy(k);
        let (w, h, e, hk) = (self.w, self.h, self.edge, self.hole);
        // Over the edge: how far out, times the part's length along that edge. This equals the area outside
        // for a part partly out, and keeps growing once it is wholly out, so there is always a way back (a
        // plain area would level off there, and a unit could drift off the board for good).
        let ox = (e - c.0).max(0.0) + (c.2 - (w - e)).max(0.0);
        let oy = (e - c.1).max(0.0) + (c.3 - (h - e)).max(0.0);
        let mut s = ox * (c.3 - c.1) + oy * (c.2 - c.0);
        match self.rail[self.parts[k].unit] {
            // a part on a rail cannot answer for its distance from its own edge (nor from the one opposite)
            Some((e, _)) => s = if e < 2 { oy * (c.2 - c.0) } else { ox * (c.3 - c.1) },
            None => s += self.strip_hit(k, c),
        }
        if self.pinned[self.parts[k].unit] {
            // A pinned part cannot answer for where it stands. A corner part travels with its corner: no
            // charge. A locked part is charged only for sticking out over the edge itself by more than it
            // did on the source board (a connector that overhangs on purpose is fine; a board shrunk past a
            // locked part is not: that is what stops the shrinking there).
            s = match self.fixed.get(&self.parts[k].name) {
                Some(&(fx, fy, fr, None)) => {
                    let over = |c: (f64, f64, f64, f64), w: f64, h: f64| {
                        ((0.0 - c.0).max(0.0) + (c.2 - w).max(0.0)) * (c.3 - c.1) + ((0.0 - c.1).max(0.0) + (c.3 - h).max(0.0)) * (c.2 - c.0)
                    };
                    let r0 = self.parts[k].rots[fr % 4].cy;
                    (over(c, w, h) - over((r0.0 + fx, r0.1 + fy, r0.2 + fx, r0.3 + fy), self.src_size.0, self.src_size.1)).max(0.0)
                }
                _ => 0.0,
            };
        }
        for hr in [(0.0, 0.0, hk, hk), (w - hk, 0.0, w, hk), (0.0, h - hk, hk, h), (w - hk, h - hk, w, h)] {
            s += inter(c, hr);
        }
        let own = self.parts[k].unit;
        for u in 0..self.units.len() {
            if u == own || (self.units[u].body.is_none() && self.units[u].keepout.is_none() && self.units[u].clear.is_empty()) {
                continue;
            }
            let (body, ko, cl) = self.unit_rects(u);
            for r in ko.into_iter().chain(cl) {
                s += inter(c, r);
            }
            if self.parts[k].tall {
                for r in body {
                    s += inter(c, r);
                }
            }
        }
        for j in 0..self.parts.len() {
            if j == k || self.parts[j].unit == own {
                continue;
            }
            if moving.contains(&j) && j < k {
                continue;
            }
            s += inter(c, self.cy(j)) * if self.ghost[j] || self.ghost[k] { 0.02 } else { 1.0 };
            if self.parts[k].spread && self.parts[j].spread {
                let d = ((self.px[k] - self.px[j]).powi(2) + (self.py[k] - self.py[j]).powi(2)).sqrt();
                s += (self.spread_min - d).max(0.0);
            }
        }
        s
    }

    /// A unit's own clear areas (copper it brings along, such as the shunt's heat-sink islands) must lie on
    /// the board, half a millimetre further in than parts: how far over, times the length along that edge.
    fn own_rules(&self, u: usize) -> f64 {
        if self.units[u].clear.is_empty() {
            return 0.0;
        }
        let m = self.edge + 0.5;
        let mut s = 0.0;
        for r in self.unit_rects(u).2 {
            let ox = (m - r.0).max(0.0) + (r.2 - (self.w - m)).max(0.0);
            let oy = (m - r.1).max(0.0) + (r.3 - (self.h - m)).max(0.0);
            s += ox * (r.3 - r.1) + oy * (r.2 - r.0);
        }
        s
    }

    /// Rule-break area of the parts NOT in the moving units against the reserved areas (body, keep-out,
    /// clear) those units carry. `part_rules` charges a moving part for sitting in another unit's area; this
    /// is the other half: the parts a moving unit's areas come to lie on.
    fn areas_over_others(&self, moved: &[usize]) -> f64 {
        let mut s = 0.0;
        for &u in moved {
            let un = &self.units[u];
            if un.body.is_none() && un.keepout.is_none() && un.clear.is_empty() {
                continue;
            }
            let (body, ko, cl) = self.unit_rects(u);
            for k in 0..self.parts.len() {
                if moved.contains(&self.parts[k].unit) {
                    continue;
                }
                let c = self.cy(k);
                for &r in ko.iter().chain(cl.iter()) {
                    s += inter(c, r);
                }
                if self.parts[k].tall {
                    for &r in &body {
                        s += inter(c, r);
                    }
                }
            }
        }
        s
    }

    /// Pads of other nets inside the isolation area (the field-side pads' box, grown by the margin).
    fn iso(&self) -> (f64, (f64, f64, f64, f64)) {
        let mut b = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for n in 0..self.nets.len() {
            if !self.field[n] {
                continue;
            }
            for &(k, i) in &self.pins[n] {
                let r = self.pad_rect(k, i);
                b = (b.0.min(r.0), b.1.min(r.1), b.2.max(r.2), b.3.max(r.3));
            }
        }
        if b.0 > b.2 {
            return (0.0, (0.0, 0.0, 0.0, 0.0));
        }
        let m = self.iso_margin;
        let b = (b.0 - m, b.1 - m, b.2 + m, b.3 + m);
        let mut s = 0.0;
        for k in 0..self.parts.len() {
            let c = self.cy(k);
            if inter(c, b) == 0.0 {
                continue;
            }
            for (i, q) in self.parts[k].rots[self.pr[k]].pads.iter().enumerate() {
                if q.net >= 0 && self.field[q.net as usize] {
                    continue;
                }
                let r = self.pad_rect(k, i);
                s += inter((r.0 - 0.5, r.1 - 0.5, r.2 + 0.5, r.3 + 0.5), b);
            }
        }
        (s, b)
    }

    // ------------------------------------------------------------ crowding
    fn rudy_add(&mut self, n: usize, b: (f64, f64, f64, f64), sign: f64) -> f64 {
        if !self.rudy_net[n] {
            return 0.0;
        }
        let (x0, y0, x1, y1) = (b.0 - 0.5, b.1 - 0.5, b.2 + 0.5, b.3 + 0.5);
        let np = self.pins[n].len() as f64;
        let q = if np > 3.0 { 1.0 + 0.08 * (np - 3.0) } else { 1.0 };
        let d = ((x1 - x0) + (y1 - y0)) * q / ((x1 - x0) * (y1 - y0));
        let t = self.tile;
        let ta = t * t;
        let mut delta = 0.0;
        let i0 = ((x0 / t).floor().max(0.0) as usize).min(self.tx - 1);
        let i1 = ((x1 / t).floor().max(0.0) as usize).min(self.tx - 1);
        let j0 = ((y0 / t).floor().max(0.0) as usize).min(self.ty - 1);
        let j1 = ((y1 / t).floor().max(0.0) as usize).min(self.ty - 1);
        for j in j0..=j1 {
            for i in i0..=i1 {
                let a = inter((x0, y0, x1, y1), (i as f64 * t, j as f64 * t, (i + 1) as f64 * t, (j + 1) as f64 * t));
                if a == 0.0 {
                    continue;
                }
                let c = j * self.tx + i;
                let old = (self.dens[c] - self.cap).max(0.0).powi(2);
                self.dens[c] += sign * d * a / ta;
                let new = (self.dens[c] - self.cap).max(0.0).powi(2);
                delta += (new - old) * ta;
            }
        }
        delta
    }

    // ------------------------------------------------------------ whole score
    pub fn score(&self) -> Score {
        let mut hp = 0.0;
        for n in 0..self.nets.len() {
            if self.wired[n] && self.pins[n].len() >= 2 {
                let b = self.bb[n];
                hp += (b.2 - b.0) + (b.3 - b.1);
            }
        }
        let ta = self.tile * self.tile;
        let ru: f64 = self.dens.iter().map(|&d| (d - self.cap).max(0.0).powi(2) * ta).sum();
        let all: Vec<usize> = (0..self.parts.len()).collect();
        let mut rules: f64 = (0..self.parts.len()).map(|k| self.part_rules(k, &all)).sum();
        rules += self.iso().0;
        rules += (0..self.units.len()).map(|u| self.own_rules(u)).sum::<f64>();
        let side = (0..self.nets.len()).map(|n| self.net_wrong(n)).sum();
        let cross = self.crossings(&self.two);
        Score { hpwl: hp, rudy: ru, rules, side, cross }
    }
    fn refresh_segs(&mut self) {
        let mut v = vec![(0.0, 0.0, 0.0, 0.0); self.nets.len()];
        for &n in &self.two {
            v[n] = self.seg(n);
        }
        self.segc = v;
    }
    fn rebuild(&mut self) {
        for u in 0..self.units.len() {
            self.set_unit(u);
        }
        self.refresh_segs();
        self.dens.iter_mut().for_each(|d| *d = 0.0);
        for n in 0..self.nets.len() {
            self.bb[n] = self.net_bb(n);
            let b = self.bb[n];
            self.rudy_add(n, b, 1.0);
        }
    }

    // ------------------------------------------------------------ start
    /// Random start (warm = None), or a previous placement scaled to this board.
    pub fn start(&mut self, warm: Option<&J>) {
        let (w, h) = (self.w, self.h);
        let mut from: HashMap<String, (f64, f64, usize)> = HashMap::new();
        let mut sc = (1.0, 1.0);
        let mut sh = (0.0, 0.0);
        if let Some(wj) = warm {
            sc = (w / wj.get("w").f(), h / wj.get("h").f());
            if self.crop {
                sh = ((w - wj.get("w").f()) / 2.0, (h - wj.get("h").f()) / 2.0);
                sc = (1.0, 1.0);
            }
            if let Some(c) = self.cut {
                sh = c;
                sc = (1.0, 1.0);
            }
            for pj in wj.get("parts").a() {
                from.insert(pj.get("ref").s().to_string(), (pj.get("x").f(), pj.get("y").f(), pj.get("rot").f() as usize));
            }
        }
        // the map from the warm placement's board to this one, per axis: plain scaling, or the warp
        let maps: Option<(Vec<f64>, Vec<f64>)> = match warm {
            Some(wj) if self.warp && !self.crop && self.cut.is_none() => self.warp_map(wj),
            _ => None,
        };
        let map = |x: f64, y: f64| -> (f64, f64) {
            match &maps {
                Some((mx, my)) => (warp_at(mx, x), warp_at(my, y)),
                None => (x * sc.0 + sh.0, y * sc.1 + sh.1),
            }
        };
        self.rail = vec![None; self.units.len()];
        for u in 0..self.units.len() {
            let (k0, dx, dy, _) = self.units[u].members[0];
            if let Some(&(fx, fy, fr, e)) = self.rails.get(&self.parts[k0].name) {
                // the held coordinate: the part's distance from its edge, as on the source board
                let c = match e {
                    0 => fx - dx,
                    1 => w - (self.src_size.0 - fx) - dx,
                    2 => fy - dy,
                    _ => h - (self.src_size.1 - fy) - dy,
                };
                self.rail[u] = Some((e, c));
                self.pin[u].2 = fr;
                // along the edge: where the warm start has it, else anywhere
                let (x, y) = match from.get(&self.parts[k0].name) {
                    Some(&(x, y, _)) => map(x - dx, y - dy),
                    None => (self.edge + self.rand() * (w - 2.0 * self.edge), self.edge + self.rand() * (h - 2.0 * self.edge)),
                };
                let (x, y) = self.anchor_ok(u, x, y);
                self.ux[u] = x;
                self.uy[u] = y;
                self.ur[u] = fr;
                continue;
            }
            if let Some(&(fx, fy, fr, corner)) = self.fixed.get(&self.parts[k0].name) {
                let (x, y, r) = match (corner, warm, from.get(&self.parts[k0].name)) {
                    // a corner part keeps its distance from its corner, whatever the board's size
                    (Some((right, bottom)), ..) => {
                        (if right { w - (self.src_size.0 - fx) } else { fx } - dx, if bottom { h - (self.src_size.1 - fy) } else { fy } - dy, fr)
                    }
                    // a locked part keeps its place on the sheet: on a board cut down on every side it shifts by the margin
                    (None, Some(wj), Some(&(x, y, r))) => (x - dx + (w - wj.get("w").f()) / 2.0, y - dy + (h - wj.get("h").f()) / 2.0, r),
                    // a fresh placement on a board of another size: the outline grows or shrinks equally on every side
                    _ => (fx - dx + (w - self.src_size.0) / 2.0, fy - dy + (h - self.src_size.1) / 2.0, fr),
                };
                self.pinned[u] = true;
                self.pin[u] = (x, y, r);
                self.ux[u] = x;
                self.uy[u] = y;
                self.ur[u] = r;
                continue;
            }
            let (x, y, r) = match from.get(&self.parts[k0].name) {
                Some(&(x, y, r)) => {
                    let (x, y) = map(x - dx, y - dy);
                    (x, y, r)
                }
                None => {
                    let r = (self.rand() * 4.0) as usize % 4;
                    (self.edge + self.rand() * (w - 2.0 * self.edge), self.edge + self.rand() * (h - 2.0 * self.edge), r)
                }
            };
            let (x, y) = self.anchor_ok(u, x, y);
            self.ux[u] = x;
            self.uy[u] = y;
            self.ur[u] = r;
        }
        // Held parts with connections: the weights on pin rows facing their partners and on crossings come
        // down against plain connection length. With connectors held, those two cannot all be satisfied, and
        // at full weight they kept chips far from the held parts. Measured 2026-12-11 on the plugin's test
        // board with two locked 40-pin headers, three arrangements: 31, 25, 24 routing rounds against 60, 40,
        // 60, and 13 to 25% less track. On the four-copy board (nothing held with connections) the lower
        // weights were worse (20815 against 18469 mm of connection length), so there they stay as they are.
        // Strips claimed by held parts that lie along an edge: a part longer than half the board along that
        // edge (owner, 2026-12-11; rule "row_clear_share"), its long side within 3 mm of the edge. A shorter
        // held part leaves room beside it, so a big part in line with it does not set the board's size.
        self.strips.clear();
        if self.strip_big > 0.0 {
            for u in 0..self.units.len() {
                if !self.pinned[u] && self.rail[u].is_none() {
                    continue;
                }
                self.set_unit(u);
                for m in 0..self.units[u].members.len() {
                    let c = self.cy(self.units[u].members[m].0);
                    let (lx, ly) = (c.2 - c.0, c.3 - c.1);
                    if lx > ly && lx > self.strip_share * w {
                        if c.1 <= 3.0 && c.1 <= h - c.3 {
                            self.strips.push((0.0, 0.0, w, c.3));
                        } else if h - c.3 <= 3.0 {
                            self.strips.push((0.0, c.1, w, h));
                        }
                    } else if ly > lx && ly > self.strip_share * h {
                        if c.0 <= 3.0 && c.0 <= w - c.2 {
                            self.strips.push((0.0, 0.0, c.2, h));
                        } else if w - c.2 <= 3.0 {
                            self.strips.push((c.0, 0.0, w, h));
                        }
                    }
                }
            }
        }
        if !self.held_scaled && self.held_with_nets() {
            self.held_scaled = true;
            self.w_side *= self.held_w.0;
            self.w_cross *= self.held_w.1;
        }
        self.rebuild();
    }

    /// Local re-placement: after `start`, freeze every unit except those with a part whose courtyard is
    /// within `r` mm of one of the points and that has at most `max_pads` pads. Frozen units are never
    /// moved, so every net that only touches frozen parts can keep its tracks. Returns how many units
    /// stay free.
    pub fn free_near(&mut self, pts: &[(f64, f64)], r: f64, max_pads: usize) -> usize {
        let nu = self.units.len();
        self.frozen = vec![true; nu];
        for u in 0..nu {
            let near = self.units[u].members.iter().any(|m| {
                let k = m.0;
                let c = self.cy(k);
                self.parts[k].rots[0].pads.len() <= max_pads
                    && pts.iter().any(|&(x, y)| {
                        let dx = (c.0 - x).max(x - c.2).max(0.0);
                        let dy = (c.1 - y).max(y - c.3).max(0.0);
                        dx * dx + dy * dy < r * r
                    })
            });
            if near && self.units[u].side == Side::Free && !self.pinned[u] {
                self.frozen[u] = false;
            }
        }
        self.frozen.iter().filter(|&&f| !f).count()
    }
    fn n_free(&self) -> usize {
        (0..self.units.len()).filter(|&u| !self.pinned[u] && (self.frozen.is_empty() || !self.frozen[u])).count()
    }
    fn pick(&mut self) -> usize {
        let nu = self.units.len();
        if self.n_free() == 0 {
            return 0; // nothing may move: `change` leaves a pinned unit where it is
        }
        loop {
            let u = (self.rand() * nu as f64) as usize % nu;
            if !self.pinned[u] && (self.frozen.is_empty() || !self.frozen[u]) {
                return u;
            }
        }
    }

    // ------------------------------------------------------------ moves
    /// Try one move; returns the cost change, with the move applied. `undo` restores it.
    fn try_move(&mut self, step: f64) -> (f64, Vec<(usize, f64, f64, usize)>, Vec<(usize, (f64, f64, f64, f64))>) {
        let nu = self.units.len();
        let u = self.pick();
        let free1 = |s: &Placer, u: usize| {
            s.units[u].side == Side::Free && s.rail[u].is_none() && s.units[u].members.len() == 1 && !s.pinned[u] && (s.frozen.is_empty() || !s.frozen[u])
        };
        let kind = if self.slide_only { 1.0 } else { self.rand() };
        if kind < 0.12 && free1(self, u) {
            let v = (self.rand() * nu as f64) as usize % nu;
            if v != u && free1(self, v) {
                let new = [(u, self.ux[v], self.uy[v], self.ur[u]), (v, self.ux[u], self.uy[u], self.ur[v])];
                return self.change(&new);
            }
        }
        let mut r = self.ur[u];
        if kind < 0.27 && free1(self, u) {
            r = (r + 1 + (self.rand() * 3.0) as usize % 3) % 4;
        }
        let (dx, dy) = ((self.rand() * 2.0 - 1.0) * step, (self.rand() * 2.0 - 1.0) * step);
        let (x, y) = self.anchor_ok(u, self.ux[u] + dx, self.uy[u] + dy);
        self.change(&[(u, x, y, r)])
    }

    /// The warp for a shrink step (owner, 2026-12-11: the board shrank slowly with a large empty corner, because
    /// scaling squeezed the crowded middle as much as the empty part, and the crowded middle is what fails to
    /// route). Per axis, how much of each 0.5 mm column (row) of the warm placement is covered by parts; the
    /// size difference is taken from the columns in proportion to how empty they are, so a full column keeps
    /// its width and an empty one gives up the most. Returns, per axis, the new position of every column
    /// boundary (0, 0.5, 1, ... on the old board); None if the old board is not larger on either axis or the
    /// cut is more than the empty columns can give (plain scaling is used then).
    fn warp_map(&self, wj: &J) -> Option<(Vec<f64>, Vec<f64>)> {
        let (w0, h0) = (wj.get("w").f(), wj.get("h").f());
        let step = 0.5;
        let (nx, ny) = ((w0 / step).ceil() as usize, (h0 / step).ceil() as usize);
        let (mut ox, mut oy) = (vec![0.0; nx], vec![0.0; ny]);
        let idx: HashMap<&str, usize> = self.parts.iter().enumerate().map(|(k, p)| (p.name.as_str(), k)).collect();
        for pj in wj.get("parts").a() {
            let Some(&k) = idx.get(pj.get("ref").s()) else { continue };
            let c = self.parts[k].rots[pj.get("rot").f() as usize % 4].cy;
            let (x0, y0, x1, y1) = (pj.get("x").f() + c.0, pj.get("y").f() + c.1, pj.get("x").f() + c.2, pj.get("y").f() + c.3);
            let add = |o: &mut Vec<f64>, a: f64, b: f64, share: f64| {
                for (i, v) in o.iter_mut().enumerate() {
                    let (l, r) = (i as f64 * step, (i + 1) as f64 * step);
                    let cover = (b.min(r) - a.max(l)).max(0.0) / step;
                    *v += cover * share;
                }
            };
            add(&mut ox, x0, x1, (y1 - y0) / h0);
            add(&mut oy, y0, y1, (x1 - x0) / w0);
        }
        let axis = |o: &Vec<f64>, size0: f64, size: f64| -> Option<Vec<f64>> {
            let free: Vec<f64> = o.iter().map(|v| (1.0 - v).clamp(0.0, 1.0)).collect();
            let total: f64 = free.iter().sum::<f64>() * step;
            let cut = size0 - size;
            if cut.abs() < 1e-9 {
                return Some((0..=o.len()).map(|i| (i as f64 * step).min(size0)).collect());
            }
            // a column gives up at most 70% of its width, and only shrinking is warped
            if cut < 0.0 || total <= 1e-9 || cut * free.iter().cloned().fold(0.0, f64::max) / total > 0.7 {
                return None;
            }
            let mut b = vec![0.0];
            for (i, f) in free.iter().enumerate() {
                let width = ((i + 1) as f64 * step).min(size0) - i as f64 * step;
                b.push(b[i] + width * (1.0 - cut * f / total));
            }
            // rounding: the last boundary is the new size exactly
            let k = size / b[o.len()];
            Some(b.iter().map(|v| v * k).collect())
        };
        let mx = axis(&ox, w0, self.w)?;
        let my = axis(&oy, h0, self.h)?;
        Some((mx, my))
    }

    /// Whether a part is held in place and has connections that need tracks (after `start`).
    pub fn held_with_nets(&self) -> bool {
        (0..self.units.len()).any(|u| {
            (self.pinned[u] || self.rail[u].is_some()) && self.units[u].members.iter().any(|m| self.parts[m.0].rots[0].pads.iter().any(|q| q.net >= 0 && self.wired[q.net as usize]))
        })
    }

    /// The whole score as the search sees it (rule breaks weighted hard), for comparing finished placements.
    pub fn total_score(&self) -> f64 {
        let s = self.score();
        s.hpwl + self.w_rudy * s.rudy + self.w_side * s.side + self.w_cross * s.cross + 5000.0 * s.rules
    }

    /// Final pass (rule "bring_home"). Late in the annealing the steps are small, so a small part that ended
    /// on the far side of a big one stays there: the way home is blocked by a wall of rule breaks. Here every
    /// free single part of up to 8 pads is tried on a grid of spots (0.5 mm apart, out to 8 mm, all four
    /// rotations) around the place where its connected pads would sit on the middle of the pins they connect
    /// to, and takes the spot with the best score if that is better than where it is and breaks no rule.
    /// Nothing else moves. Two sweeps, parts with the fewest pads first.
    fn bring_home(&mut self) {
        let wr = self.w_rule;
        self.w_rule = 5000.0;
        let mut order: Vec<usize> = (0..self.units.len())
            .filter(|&u| {
                self.units[u].side == Side::Free
                    && self.rail[u].is_none()
                    && self.units[u].members.len() == 1
                    && !self.pinned[u]
                    && (self.frozen.is_empty() || !self.frozen[u])
                    && self.parts[self.units[u].members[0].0].rots[0].pads.len() <= 8
            })
            .collect();
        order.sort_by_key(|&u| (self.parts[self.units[u].members[0].0].rots[0].pads.len(), u));
        for _sweep in 0..2 {
            let mut moved = false;
            for &u in &order {
                let k = self.units[u].members[0].0;
                // where each connected pad would like to be: the middle of the other pins of its net
                let mut tgt: Vec<(usize, f64, f64)> = vec![];
                for i in 0..self.parts[k].rots[0].pads.len() {
                    let net = self.parts[k].rots[0].pads[i].net;
                    let mut ns: Vec<usize> = self.extra[k].iter().copied().filter(|&n| self.pins[n].contains(&(k, i))).collect();
                    if net >= 0 && self.wired[net as usize] {
                        ns.push(net as usize);
                    }
                    let (mut sx, mut sy, mut c) = (0.0, 0.0, 0.0);
                    for n in ns {
                        for &(k2, i2) in &self.pins[n] {
                            if k2 != k {
                                let r = self.pad_rect(k2, i2);
                                sx += (r.0 + r.2) / 2.0;
                                sy += (r.1 + r.3) / 2.0;
                                c += 1.0;
                            }
                        }
                    }
                    if c > 0.0 {
                        tgt.push((i, sx / c, sy / c));
                    }
                }
                if tgt.is_empty() {
                    continue;
                }
                let n = tgt.len() as f64;
                let mut best: (f64, Option<(usize, f64, f64, usize)>) = (-0.5, None); // worth it from 0.5 mm of gain
                for r in 0..self.parts[k].rots.len() {
                    let (mut ax, mut ay) = (0.0, 0.0);
                    for &(i, x, y) in &tgt {
                        let q = &self.parts[k].rots[r].pads[i];
                        ax += x - q.dx;
                        ay += y - q.dy;
                    }
                    let (ax, ay) = (ax / n, ay / n);
                    for jy in -16i32..=16 {
                        for jx in -16i32..=16 {
                            let (x, y) = self.anchor_ok(u, ax + 0.5 * jx as f64, ay + 0.5 * jy as f64);
                            let (d, s, o) = self.change(&[(u, x, y, r)]);
                            self.undo(&s, &o);
                            if d < best.0 {
                                best = (d, Some((u, x, y, r)));
                            }
                        }
                    }
                }
                if let Some(b) = best.1 {
                    self.change(&[b]);
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        self.w_rule = wr;
    }

    /// Move the given units to new (anchor, rotation); returns the cost change, with the move applied.
    fn change(&mut self, new: &[(usize, f64, f64, usize)]) -> (f64, Vec<(usize, f64, f64, usize)>, Vec<(usize, (f64, f64, f64, f64))>) {
        // a pinned unit stays where it is, whatever asked for the move
        let kept: Vec<(usize, f64, f64, usize)> =
            new.iter()
                .map(|&(q, x, y, r)| match (self.pinned[q], self.rail[q]) {
                    (true, _) => (q, self.pin[q].0, self.pin[q].1, self.pin[q].2),
                    // a part on a rail keeps its distance from its edge and its rotation
                    (_, Some((e, c))) => (q, if e < 2 { c } else { x }, if e < 2 { y } else { c }, self.pin[q].2),
                    _ => (q, x, y, r),
                })
                .collect();
        let new = &kept[..];
        let parts: Vec<usize> = new.iter().flat_map(|&(q, ..)| self.units[q].members.iter().map(|m| m.0)).collect();
        let nets: Vec<usize> = {
            let mut v: Vec<usize> =
                parts.iter().flat_map(|&k| self.parts[k].rots[0].pads.iter().filter(|q| q.net >= 0).map(|q| q.net as usize).chain(self.extra[k].iter().copied())).collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        let moved: Vec<usize> = new.iter().map(|m| m.0).collect();
        let own = |s: &Placer| -> f64 { moved.iter().map(|&u| s.own_rules(u)).sum() };
        let before: f64 = parts.iter().map(|&k| self.part_rules(k, &parts)).sum::<f64>() + self.areas_over_others(&moved) + own(self);
        let heat0: f64 = parts.iter().map(|&k| self.part_heat(k)).sum::<f64>();
        let iso0 = self.iso().0;
        let saved: Vec<(usize, f64, f64, usize)> = new.iter().map(|&(q, ..)| (q, self.ux[q], self.uy[q], self.ur[q])).collect();
        let wrong0: f64 = if self.w_side > 0.0 { nets.iter().map(|&n| self.net_wrong(n)).sum() } else { 0.0 };
        let cross0 = self.crossings(&nets);
        for &(q, x, y, r) in new {
            self.ux[q] = x;
            self.uy[q] = y;
            self.ur[q] = r;
            self.set_unit(q);
        }
        let after: f64 = parts.iter().map(|&k| self.part_rules(k, &parts)).sum::<f64>() + self.areas_over_others(&moved) + own(self);
        let heat1: f64 = parts.iter().map(|&k| self.part_heat(k)).sum::<f64>();
        let iso1 = self.iso().0;
        let mut d = self.w_rule * (after - before + iso1 - iso0) + self.w_heat * (heat1 - heat0);
        if self.w_side > 0.0 {
            d += self.w_side * (nets.iter().map(|&n| self.net_wrong(n)).sum::<f64>() - wrong0);
        }
        d += self.w_cross * (self.crossings(&nets) - cross0);
        let mut oldbb = vec![];
        for &n in &nets {
            if self.segc.len() == self.nets.len() && self.wired[n] && self.pins[n].len() == 2 {
                self.segc[n] = self.seg(n);
            }
            if !self.wired[n] && !self.rudy_net[n] {
                continue; // a plane net: its box is never read (hundreds of pins, on every move of a part with a ground pin)
            }
            let ob = self.bb[n];
            let nb = self.net_bb(n);
            if self.wired[n] && self.pins[n].len() >= 2 {
                d += (nb.2 - nb.0) + (nb.3 - nb.1) - (ob.2 - ob.0) - (ob.3 - ob.1);
            }
            let r = self.rudy_add(n, ob, -1.0) + self.rudy_add(n, nb, 1.0);
            d += self.w_rudy * r;
            self.bb[n] = nb;
            oldbb.push((n, ob));
        }
        (d, saved, oldbb)
    }

    /// Courtyard area of part k over routing hot spots from earlier rounds (see set_heat).
    fn part_heat(&self, k: usize) -> f64 {
        let Some((hx, hy, ref v)) = self.heat else { return 0.0 };
        let c = self.cy(k);
        let (cw, ch) = (self.w / hx as f64, self.h / hy as f64);
        let i0 = ((c.0 / cw).floor().max(0.0) as usize).min(hx - 1);
        let i1 = ((c.2 / cw).floor().max(0.0) as usize).min(hx - 1);
        let j0 = ((c.1 / ch).floor().max(0.0) as usize).min(hy - 1);
        let j1 = ((c.3 / ch).floor().max(0.0) as usize).min(hy - 1);
        let mut s = 0.0;
        for j in j0..=j1 {
            for i in i0..=i1 {
                let val = v[j * hx + i];
                if val > 0.0 {
                    s += val * inter(c, (i as f64 * cw, j as f64 * ch, (i + 1) as f64 * cw, (j + 1) as f64 * ch));
                }
            }
        }
        s
    }

    /// Routing hot spots from earlier rounds: a grid of hx x hy cells over the whole board (so it scales
    /// with the board), each with a heat value; parts pay `weight` per mm2 of courtyard per unit of heat,
    /// so they drift out of where tracks were crowded while their nets keep pulling them back.
    pub fn set_heat(&mut self, hj: &J, weight: f64) {
        let (hx, hy) = (hj.get("nx").f() as usize, hj.get("ny").f() as usize);
        let v: Vec<f64> = hj.get("v").a().iter().map(|x| x.f()).collect();
        assert_eq!(v.len(), hx * hy);
        self.heat = Some((hx, hy, v));
        self.w_heat = weight;
    }

    /// Push-apart: overlapping parts shove each other just far enough to clear, along the shorter way out,
    /// the smaller one moving more; parts over the edge, a hole corner or another unit's reserved area are
    /// pushed out of it. Units tied to an edge only move along it. Repeats until nothing overlaps or the
    /// sweeps run out (a jam it cannot undo is left to `legalize`). Net length is ignored here: the moves
    /// are small, and the improving pass afterwards pulls things back where there is room.
    fn relax(&mut self) {
        let nu = self.units.len();
        let uarea: Vec<f64> = (0..nu).map(|u| self.units[u].members.iter().map(|m| area(self.parts[m.0].rots[0].cy)).sum()).collect();
        // shortest way for box c out of box r: (dx, dy), one of them zero
        let out = |c: (f64, f64, f64, f64), r: (f64, f64, f64, f64)| -> (f64, f64) {
            let opts = [(r.2 - c.0, 0.0), (r.0 - c.2, 0.0), (0.0, r.3 - c.1), (0.0, r.1 - c.3)];
            let mut b = opts[0];
            for o in opts {
                if o.0.abs() + o.1.abs() < b.0.abs() + b.1.abs() {
                    b = o;
                }
            }
            b
        };
        for sweep in 0..300 {
            let mut d = vec![(0.0f64, 0.0f64); nu];
            let mut any = false;
            let (w, h, e, hk) = (self.w, self.h, self.edge, self.hole);
            let np = self.parts.len();
            let cys: Vec<(f64, f64, f64, f64)> = (0..np).map(|k| self.cy(k)).collect();
            let rects: Vec<_> = (0..nu).map(|u| self.unit_rects(u)).collect();
            for (u, (_, _, cl)) in rects.iter().enumerate() {
                let m = e + 0.5;
                for r in cl {
                    let (px, py) = ((m - r.0).max(0.0) - (r.2 - (w - m)).max(0.0), (m - r.1).max(0.0) - (r.3 - (h - m)).max(0.0));
                    if px != 0.0 || py != 0.0 {
                        d[u].0 += px;
                        d[u].1 += py;
                        any = true;
                    }
                }
            }
            for k in 0..np {
                let (c, u) = (cys[k], self.parts[k].unit);
                // board edge
                if c.0 < e {
                    d[u].0 += e - c.0;
                    any = true;
                }
                if c.2 > w - e {
                    d[u].0 -= c.2 - (w - e);
                    any = true;
                }
                if c.1 < e {
                    d[u].1 += e - c.1;
                    any = true;
                }
                if c.3 > h - e {
                    d[u].1 -= c.3 - (h - e);
                    any = true;
                }
                // hole corners and other units' reserved areas: this part gives way
                let mut fixed: Vec<(f64, f64, f64, f64)> =
                    vec![(0.0, 0.0, hk, hk), (w - hk, 0.0, w, hk), (0.0, h - hk, hk, h), (w - hk, h - hk, w, h)];
                for (v, (body, ko, cl)) in rects.iter().enumerate() {
                    if v == u {
                        continue;
                    }
                    fixed.extend(ko.iter().chain(cl.iter()));
                    if self.parts[k].tall {
                        fixed.extend(body.iter());
                    }
                }
                for r in fixed {
                    if inter(c, r) > 0.0 {
                        let (dx, dy) = out(c, r);
                        d[u].0 += dx;
                        d[u].1 += dy;
                        any = true;
                    }
                }
                // other parts: share the push by size
                for j in k + 1..np {
                    let v = self.parts[j].unit;
                    if v == u || inter(c, cys[j]) <= 0.0 {
                        continue;
                    }
                    any = true;
                    let (dx, dy) = out(c, cys[j]);
                    let (fu, fv) = (self.units[u].side == Side::Free, self.units[v].side == Side::Free);
                    // an edge unit cannot move across the board: the other one takes all of a sideways push
                    let mut share = uarea[v] / (uarea[u] + uarea[v]);
                    let across = |s: &Placer, q: usize, horiz: bool| matches!(s.rail[q], Some((e, _)) if (e < 2) == horiz);
                    if (dx != 0.0 && (!fu || across(self, u, true))) || (dy != 0.0 && across(self, u, false)) {
                        share = 0.0;
                    } else if (dx != 0.0 && (!fv || across(self, v, true))) || (dy != 0.0 && across(self, v, false)) {
                        share = 1.0;
                    }
                    d[u].0 += dx * share;
                    d[u].1 += dy * share;
                    d[v].0 -= dx * (1.0 - share);
                    d[v].1 -= dy * (1.0 - share);
                }
            }
            if !any {
                break;
            }
            // a little over the exact distance (positions snap to 0.05 mm); later sweeps jitter to break ties
            let jit = if sweep > 100 { 0.2 } else { 0.0 };
            for u in 0..nu {
                if d[u] == (0.0, 0.0) {
                    continue;
                }
                let pad = |v: f64| if v == 0.0 { 0.0 } else { v + 0.03 * v.signum() };
                let (jx, jy) = ((self.rand() - 0.5) * jit, (self.rand() - 0.5) * jit);
                let (x, y) = self.anchor_ok(u, self.ux[u] + pad(d[u].0) + jx, self.uy[u] + pad(d[u].1) + jy);
                self.ux[u] = x;
                self.uy[u] = y;
                self.set_unit(u);
            }
        }
        self.rebuild();
    }

    /// Parts still breaking a rule get moved to the best of many spots across the board (and rotations),
    /// judged by the whole score with rules weighted hard. Repeats while it helps.
    fn legalize(&mut self) {
        let wr = self.w_rule;
        self.w_rule = 5000.0;
        let (mut least, mut stale) = (f64::MAX, 0);
        for _ in 0..25 {
            // four passes in a row with nothing gained: stop (each pass is hundreds of thousands of trials)
            let now = self.score().rules;
            if now < least - 1e-6 {
                least = now;
                stale = 0;
            } else {
                stale += 1;
                if stale >= 4 {
                    break;
                }
            }
            // every part of an overlapping pair counts as bad (an empty moving set), not only the first in the list
            let mut bad: Vec<usize> =
                (0..self.parts.len()).filter(|&k| self.part_rules(k, &[]) > 1e-6).map(|k| self.parts[k].unit).collect();
            if self.iso().0 > 1e-6 {
                // pads of other nets in the isolation area: those parts are bad too
                let (_, b) = self.iso();
                for k in 0..self.parts.len() {
                    if inter(self.cy(k), b) > 0.0 {
                        bad.push(self.parts[k].unit);
                    }
                }
            }
            bad.extend((0..self.units.len()).filter(|&u| self.own_rules(u) > 1e-6));
            bad.sort_unstable();
            bad.dedup();
            if bad.is_empty() {
                break;
            }
            // biggest first: a big part needs a big gap, the small ones then fit around it
            let ua = |s: &Placer, u: usize| -> f64 { s.units[u].members.iter().map(|m| area(s.cy(m.0))).sum() };
            bad.sort_by(|&a, &b| ua(self, b).total_cmp(&ua(self, a)).then(a.cmp(&b)));
            for u in bad {
                let free = self.units[u].side == Side::Free && self.rail[u].is_none() && self.units[u].members.len() == 1;
                let best = self.best_spot(u, free);
                if best.0 < 0.0 {
                    self.change(&[best.1]);
                    continue;
                }
                // No spot helps as things stand. Make room, as a person would: look again with the much
                // smaller free parts hardly counting, put the unit on the best such spot, and let the parts it
                // lands on find new places (they are bad now, so the next pass moves them).
                let my_area: f64 = self.units[u].members.iter().map(|m| area(self.cy(m.0))).sum();
                for j in 0..self.parts.len() {
                    let v = self.parts[j].unit;
                    self.ghost[j] = v != u
                        && self.units[v].side == Side::Free
                        && self.units[v].members.len() == 1
                        && area(self.cy(j)) < 0.5 * my_area;
                }
                let best = self.best_spot(u, free);
                if best.0 < 0.0 {
                    self.change(&[best.1]);
                }
                self.ghost.iter_mut().for_each(|g| *g = false);
            }
        }
        self.w_rule = wr;
    }
    /// Best of 600 spots for unit u (100 near where it is, 500 anywhere, all four turns for a free part):
    /// (cost change, the move). Nothing is changed.
    fn best_spot(&mut self, u: usize, free: bool) -> (f64, (usize, f64, f64, usize)) {
        let mut best = (f64::MAX, (u, self.ux[u], self.uy[u], self.ur[u]));
        for t in 0..600 {
            let r = if free { t % 4 } else { self.ur[u] };
            let (x, y) = if t < 100 {
                (self.ux[u] + (self.rand() * 2.0 - 1.0) * 3.0, self.uy[u] + (self.rand() * 2.0 - 1.0) * 3.0)
            } else {
                (self.rand() * self.w, self.rand() * self.h)
            };
            let (x, y) = self.anchor_ok(u, x, y);
            let (d, s, o) = self.change(&[(u, x, y, r)]);
            self.undo(&s, &o);
            if d < best.0 {
                best = (d, (u, x, y, r));
            }
        }
        best
    }
    /// After a scaled `start` (every part kept its place in proportion to the board): push apart only what
    /// now overlaps or sticks out, and move nothing else. Returns the rule-break area left (0: legal).
    pub fn settle(&mut self) -> f64 {
        let mut left = self.score().rules;
        for _ in 0..4 {
            if left <= 1e-6 {
                break;
            }
            let before = self.snapshot();
            self.relax();
            let now = self.score().rules;
            if now >= left {
                self.restore(&before);
                break;
            }
            left = now;
        }
        self.rebuild();
        left
    }

    /// Rule-break area between two units as they stand (courtyards, keep-outs, clear areas, tall parts under bodies).
    fn pair_hit(&self, u: usize, v: usize) -> f64 {
        let mut s = 0.0;
        for (a, b) in [(u, v), (v, u)] {
            let (body, ko, cl) = self.unit_rects(b);
            for m in &self.units[a].members {
                let c = self.cy(m.0);
                for r in ko.iter().chain(cl.iter()) {
                    s += inter(c, *r);
                }
                if self.parts[m.0].tall {
                    for r in &body {
                        s += inter(c, *r);
                    }
                }
            }
        }
        for m in &self.units[u].members {
            for q in &self.units[v].members {
                s += inter(self.cy(m.0), self.cy(q.0));
            }
        }
        s
    }
    /// Rule-break area of a unit against the board's edge and corner hole areas.
    fn edge_hit(&self, u: usize) -> f64 {
        let (w, h, e, hk) = (self.w, self.h, self.edge, self.hole);
        let mut s = self.own_rules(u);
        for m in &self.units[u].members {
            let c = self.cy(m.0);
            let (ox, oy) = ((e - c.0).max(0.0) + (c.2 - (w - e)).max(0.0), (e - c.1).max(0.0) + (c.3 - (h - e)).max(0.0));
            s += match self.rail[u] {
                Some((e, _)) => if e < 2 { oy * (c.2 - c.0) } else { ox * (c.3 - c.1) },
                None => ox * (c.3 - c.1) + oy * (c.2 - c.0) + self.strip_hit(m.0, c),
            };
            for hr in [(0.0, 0.0, hk, hk), (w - hk, 0.0, w, hk), (0.0, h - hk, hk, h), (w - hk, h - hk, w, h)] {
                s += inter(c, hr);
            }
        }
        s
    }
    /// All rule breaks of unit u as it stands: edge, corner areas and every other unit.
    fn unit_hit(&self, u: usize) -> f64 {
        self.edge_hit(u) + (0..self.units.len()).filter(|&v| v != u).map(|v| self.pair_hit(u, v)).sum::<f64>()
    }
    /// An edge slides in, first choice (after a `cut` start): each part that now sticks out over the edge,
    /// or sits on a corner part that moved with it, steps aside to the best free spot within `radius` mm
    /// (any turn), with every other part left exactly where it is. Best = the placer's own score (connection
    /// length, crossings, pin sides). Parts for which no free spot exists are left for `push_in`.
    /// Returns how many stepped aside.
    pub fn step_aside(&mut self, radius: f64) -> usize {
        let wr = self.w_rule;
        self.w_rule = 5000.0;
        let ua = |s: &Placer, u: usize| -> f64 { s.units[u].members.iter().map(|m| area(s.cy(m.0))).sum() };
        let mut front: Vec<usize> = (0..self.units.len()).filter(|&u| !self.pinned[u] && self.unit_hit(u) > 1e-6).collect();
        front.sort_by(|&a, &b| ua(self, b).total_cmp(&ua(self, a)).then(a.cmp(&b)));
        let mut n = 0;
        for u in front {
            if self.unit_hit(u) <= 1e-6 {
                continue; // an earlier step made room
            }
            let free = self.units[u].side == Side::Free && self.rail[u].is_none() && self.units[u].members.len() == 1;
            let (x0, y0, r0) = (self.ux[u], self.uy[u], self.ur[u]);
            let k = (radius / 0.5) as i32;
            let mut best: (f64, Option<(f64, f64, usize)>) = (f64::MAX, None);
            for r in 0..4usize {
                if !free && r != r0 {
                    continue;
                }
                for jy in -k..=k {
                    for jx in -k..=k {
                        let (x, y) = self.anchor_ok(u, x0 + 0.5 * jx as f64, y0 + 0.5 * jy as f64);
                        // quick reject: the unit's middle must be on the board
                        if x < 0.0 || y < 0.0 || x > self.w || y > self.h {
                            continue;
                        }
                        let (d, s, o) = self.change(&[(u, x, y, r)]);
                        let ok = d < best.0 && self.unit_hit(u) <= 1e-6;
                        self.undo(&s, &o);
                        if ok {
                            best = (d, Some((x, y, r)));
                        }
                    }
                }
            }
            if let (_, Some((x, y, r))) = best {
                self.change(&[(u, x, y, r)]);
                n += 1;
            }
        }
        self.w_rule = wr;
        self.rebuild();
        n
    }
    /// An edge slides in (adjust mode=slide), after a `cut` start: the parts are pushed in direction `dir`
    /// (one of (-1,0), (1,0), (0,-1), (0,1): away from the edge that moved), each only as far as it must to
    /// clear the edge and the parts between it and that edge, and never sideways. Parts that are in nobody's
    /// way stay exactly where they are, so the router keeps their tracks. No part moves further than `reach`.
    /// Returns the rule-break area left (0: legal).
    /// An edge came in by `d`: push a block of parts as one. Every part that sticks out moves by the full
    /// `d` in direction `dir`, and so does every part one of them then runs into, and so on; nothing else
    /// moves. The block keeps its shape, so tracks between its parts can move with it, and the squeeze lands
    /// in the gaps behind it. Returns the rule-break area left (0: legal) and the block's size; a block that
    /// reaches a pinned part or the opposite edge leaves a rule break.
    pub fn push_block(&mut self, dir: (f64, f64), d: f64) -> (f64, usize) {
        let nu = self.units.len();
        let mut moved = vec![false; nu];
        let mut todo: Vec<usize> = (0..nu).filter(|&u| !self.pinned[u] && self.edge_hit(u) > 1e-6).collect();
        for &u in &todo {
            moved[u] = true;
        }
        let mut n = 0;
        while let Some(u) = todo.pop() {
            self.ux[u] = snap(self.ux[u] + dir.0 * d);
            self.uy[u] = snap(self.uy[u] + dir.1 * d);
            self.set_unit(u);
            n += 1;
            for v in 0..nu {
                if !moved[v] && !self.pinned[v] && self.pair_hit(u, v) > 1e-6 {
                    moved[v] = true;
                    todo.push(v);
                }
            }
        }
        self.rebuild();
        (self.score().rules, n)
    }

    pub fn push_in(&mut self, dir: (f64, f64), reach: f64, relocate: bool) -> f64 {
        let nu = self.units.len();
        // how far each unit reaches towards the edge that moved (largest first)
        let front = |s: &Placer, u: usize| -> f64 {
            s.units[u].members.iter().map(|m| { let c = s.cy(m.0); if dir.0 < 0.0 { c.2 } else if dir.0 > 0.0 { -c.0 } else if dir.1 < 0.0 { c.3 } else { -c.1 } }).fold(f64::MIN, f64::max)
        };
        let mut order: Vec<usize> = (0..nu).filter(|&u| !self.pinned[u]).collect();
        order.sort_by(|&a, &b| front(self, b).total_cmp(&front(self, a)).then(a.cmp(&b)));
        let mut done: Vec<usize> = (0..nu).filter(|&u| self.pinned[u]).collect();
        let step = 0.05;
        for u in order {
            let (x0, y0) = (self.ux[u], self.uy[u]);
            let mut k = 0;
            loop {
                let hit = self.edge_hit(u) > 1e-6 || done.iter().any(|&v| self.pair_hit(u, v) > 1e-6);
                if !hit || (k as f64) * step > reach + 1e-9 {
                    break;
                }
                k += 1;
                self.ux[u] = snap(x0 + dir.0 * step * k as f64);
                self.uy[u] = snap(y0 + dir.1 * step * k as f64);
                self.set_unit(u);
            }
            done.push(u);
        }
        self.rebuild();
        let mut left = self.score().rules;
        // A row of parts that fills the board from edge to edge cannot be pushed any shorter: the parts
        // still squeezed step aside to the best free spot (legalize: only parts that break a rule move).
        if left > 1e-6 && relocate {
            let before = self.snapshot();
            self.legalize();
            self.rebuild();
            let now = self.score().rules;
            if now < left {
                left = now;
            } else {
                self.restore(&before);
            }
        }
        left
    }

    /// One step of compaction, after a cropped `start` (the board lost a little on every side, the parts
    /// kept their places): whatever now sticks out over the edge or sits on an edge part is pushed inwards
    /// just far enough, shoving its neighbours along, and then every part may make small moves that pay:
    /// shorter nets, less crowding, and out of the hot areas of the heat map (where the last route's tracks
    /// were dense). So the parts at the rim slide into the emptier areas and the dense middle stays as it
    /// was routed. Returns the rule-break area left (0: legal).
    pub fn compact(&mut self) -> f64 {
        let nu = self.units.len();
        self.slide_only = true; // a part far from where it was routed would undo what the route found
        let mut left = self.score().rules;
        for round in 0..5 {
            // push apart whatever overlaps or sticks out; from the third round on, relocate what is stuck
            if left > 1e-6 {
                let before = self.snapshot();
                if round < 2 {
                    self.relax();
                    self.refresh_segs();
                } else {
                    self.legalize();
                }
                if self.score().rules > left {
                    self.restore(&before);
                }
            }
            self.w_rule = 5000.0;
            for _ in 0..(if round == 0 { 40 } else { 15 } * nu) {
                let (d, s, o) = self.try_move(if round == 0 { 1.0 } else { 0.5 });
                if d > 0.0 {
                    self.undo(&s, &o);
                }
            }
            self.rebuild();
            left = self.score().rules;
            if left <= 1e-6 {
                break;
            }
        }
        self.slide_only = false;
        self.w_rule = 200.0;
        left
    }

    fn snapshot(&self) -> (Vec<f64>, Vec<f64>, Vec<usize>) {
        (self.ux.clone(), self.uy.clone(), self.ur.clone())
    }
    fn restore(&mut self, s: &(Vec<f64>, Vec<f64>, Vec<usize>)) {
        self.ux = s.0.clone();
        self.uy = s.1.clone();
        self.ur = s.2.clone();
        self.rebuild();
    }
    fn undo(&mut self, saved: &[(usize, f64, f64, usize)], oldbb: &[(usize, (f64, f64, f64, f64))]) {
        for &(n, ob) in oldbb {
            let nb = self.bb[n];
            self.rudy_add(n, nb, -1.0);
            self.rudy_add(n, ob, 1.0);
            self.bb[n] = ob;
        }
        for &(q, x, y, r) in saved {
            self.ux[q] = x;
            self.uy[q] = y;
            self.ur[q] = r;
            self.set_unit(q);
        }
        if self.segc.len() == self.nets.len() {
            for &(q, ..) in saved {
                for m in 0..self.units[q].members.len() {
                    let k = self.units[q].members[m].0;
                    for i in 0..self.parts[k].rots[0].pads.len() {
                        let n = self.parts[k].rots[0].pads[i].net;
                        if n >= 0 && self.wired[n as usize] && self.pins[n as usize].len() == 2 {
                            self.segc[n as usize] = self.seg(n as usize);
                        }
                    }
                    for j in 0..self.extra[k].len() {
                        let n = self.extra[k][j];
                        if self.wired[n] && self.pins[n].len() == 2 {
                            self.segc[n] = self.seg(n);
                        }
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ annealing
    pub fn anneal(&mut self, warm: bool, effort: f64) {
        let local = !self.frozen.is_empty();
        if self.n_free() == 0 {
            return;
        }
        let nu = self.n_free(); // the work is per unit that may move
        let dmax = 0.5 * self.w.max(self.h);
        // starting temperature from the typical size of a change
        // Local re-placement starts legal and must stay legal (nothing afterwards could untangle parts
        // around frozen ones): a rule break costs so much that such a move is never taken, and the
        // temperature is set from the moves that break nothing.
        const HARD: f64 = 1e6;
        if local {
            self.w_rule = HARD;
        }
        let (mut sum, mut cnt) = (0.0, 0);
        let probes = 300;
        for _ in 0..probes {
            let (d, s, o) = self.try_move(if warm { 0.1 * dmax } else { dmax });
            if !local || d.abs() < 1e3 {
                sum += d.abs();
                cnt += 1;
            }
            self.undo(&s, &o);
        }
        let t0 = (sum / cnt.max(1) as f64).max(1e-3) * if warm { 0.15 * self.gentle } else { 1.5 };
        let stages = 100;
        let per = ((30.0 * effort) as usize).max(5) * nu;
        let (wr0, wr1): (f64, f64) = (2.0, 200.0);
        let mut t = t0;
        for st in 0..stages {
            if st < self.first_stage {
                t *= 0.92;
                continue;
            }
            let f = st as f64 / (stages - 1) as f64;
            self.w_rule = if local { HARD } else { wr0 * (wr1 / wr0).powf(f) };
            let frac = (t / t0).max(1e-4);
            let step = (dmax * frac.powf(0.6) * if warm { 0.3 * self.gentle } else { 1.0 }).max(0.2);
            for _ in 0..per {
                let (d, s, o) = self.try_move(step);
                if d > 0.0 && self.rand() >= (-d / t).exp() {
                    self.undo(&s, &o);
                }
            }
            if std::env::var("PLACE_TRACE").is_ok() && st % 10 == 0 {
                let sc = self.score();
                let pos: Vec<String> = (0..self.parts.len()).filter(|&k| self.parts[k].rots[0].pads.len() >= 40).map(|k| format!("{} {:.0},{:.0} r{}", self.parts[k].name, self.px[k], self.py[k], self.pr[k])).collect();
                eprintln!("stage {st}: t {t:.2} step {step:.1} w_rule {:.0} | hpwl {:.0} rudy {:.0} side {:.0} cross {:.0} rules {:.1} | {}", self.w_rule, sc.hpwl, sc.rudy, sc.side, sc.cross, sc.rules, pos.join("  "));
            }
            t *= 0.92;
        }
        // last pass: only improvements, rules weighted hard, small steps; then relocate what still breaks a rule
        self.w_rule = 5000.0;
        for _ in 0..(60 * nu) {
            let (d, s, o) = self.try_move(0.6);
            if d > 0.0 {
                self.undo(&s, &o);
            }
        }
        // push apart, relocate what is still stuck, and again; the state with the least rule-break area is kept
        let dbg = std::env::var("PLACE_DEBUG").is_ok();
        let mut best = (self.score().rules, self.snapshot());
        if dbg {
            let sc = self.score();
            eprintln!("after anneal: rules {:.3} hpwl {:.0} rudy {:.1}", best.0, sc.hpwl, sc.rudy);
        }
        for round in 0..2 {
            if best.0 <= 1e-6 || local {
                break; // push-apart and relocation move any part: not with frozen ones
            }
            for stage in 0..2 {
                self.restore(&best.1);
                if stage == 0 {
                    self.relax();
                } else {
                    self.legalize();
                }
                let r = self.score().rules;
                if dbg {
                    eprintln!("round {round} {}: {r:.3} hpwl {:.0}", if stage == 0 { "push-apart" } else { "relocate" }, self.score().hpwl);
                }
                if r < best.0 {
                    best = (r, self.snapshot());
                }
            }
        }
        self.restore(&best.1);
        if self.home {
            self.bring_home();
        }
        for _ in 0..(30 * nu) {
            let (d, s, o) = self.try_move(0.6);
            if d > 0.0 {
                self.undo(&s, &o);
            }
        }
        self.rebuild();
        self.w_rule = 200.0;
    }

    // ------------------------------------------------------------ output
    pub fn write(&self, path: &str, seed: u64) -> Score {
        let s = self.score();
        let (iso_v, iso_b) = self.iso();
        let mut o = String::new();
        let _ = write!(
            o,
            "{{\"w\":{},\"h\":{},\"seed\":{},\"legal\":{},\"hpwl\":{:.1},\"rudy\":{:.2},\"rules\":{:.4},\"iso_breaks\":{:.4},\"side\":{:.1},\"crossings\":{:.0},",
            self.w, self.h, seed, s.rules < 1e-6, s.hpwl, s.rudy, s.rules, iso_v, s.side, s.cross
        );
        let _ = write!(o, "\"iso\":[{:.3},{:.3},{:.3},{:.3}],", iso_b.0, iso_b.1, iso_b.2, iso_b.3);
        let br: Vec<String> = self.breaks().iter().map(|b| esc(b)).collect();
        let _ = write!(o, "\"breaks\":[{}],", br.join(","));
        let mut ko = vec![];
        let mut body = vec![];
        for u in 0..self.units.len() {
            let (b, k, _) = self.unit_rects(u);
            body.extend(b);
            ko.extend(k);
        }
        let rs = |v: &[(f64, f64, f64, f64)]| -> String {
            v.iter().map(|r| format!("[{:.3},{:.3},{:.3},{:.3}]", r.0, r.1, r.2, r.3)).collect::<Vec<_>>().join(",")
        };
        let _ = write!(o, "\"keepouts\":[{}],\"bodies\":[{}],\"parts\":[", rs(&ko), rs(&body));
        let ps: Vec<String> = (0..self.parts.len())
            .map(|k| format!("{{\"ref\":{},\"x\":{:.3},\"y\":{:.3},\"rot\":{}}}", esc(&self.parts[k].name), self.px[k], self.py[k], self.pr[k]))
            .collect();
        o.push_str(&ps.join(","));
        o.push_str("]}\n");
        std::fs::write(path, o).expect("write placement");
        s
    }

    /// Parts that still break a rule, with the area, for the placement file.
    pub fn breaks(&self) -> Vec<String> {
        let mut v: Vec<String> = (0..self.parts.len())
            .filter_map(|k| {
                let r = self.part_rules(k, &[]);
                (r > 1e-6).then(|| format!("{} {:.3}", self.parts[k].name, r))
            })
            .collect();
        let iso = self.iso().0;
        if iso > 1e-6 {
            v.push(format!("isolation area {iso:.3}"));
        }
        for u in 0..self.units.len() {
            let o = self.own_rules(u);
            if o > 1e-6 {
                v.push(format!("{}'s clear area off the board {o:.3}", self.parts[self.units[u].members[0].0].name));
            }
        }
        v
    }

    /// Sum of part areas (courtyards), for a lower bound on the board size.
    pub fn part_area(&self) -> f64 {
        self.parts.iter().map(|p| area(p.rots[0].cy)).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    /// A small made-up board: two edge-free groups of parts on shared nets, one field net, a tall part.
    fn problem() -> (J, J) {
        problem_with("")
    }
    /// The same board with extra fields on part P8 (one of the 8 x 4 mm parts).
    fn problem_with(p8: &str) -> (J, J) {
        let mut parts = vec![];
        for i in 0..12 {
            let (hw, hh) = if i % 4 == 0 { (4.0, 2.0) } else { (1.5, 0.8) };
            let pad = |net: &str, dx: f64| format!("[\"{net}\",{dx},0,0.4,0.4]");
            let fld = i == 3 || i == 7;
            let (a, b) = (if fld { "FIELD".to_string() } else { format!("N{}", i % 5) }, if fld { "FIELD".to_string() } else { format!("N{}", (i + 1) % 5) });
            let mut rots = vec![];
            for r in 0..4 {
                let (w, h) = if r % 2 == 0 { (hw, hh) } else { (hh, hw) };
                let (p1, p2) = if r % 2 == 0 {
                    (pad(&a, -hw + 0.6), pad(&b, hw - 0.6))
                } else {
                    (format!("[\"{a}\",0,{},0.4,0.4]", -hw + 0.6), format!("[\"{b}\",0,{},0.4,0.4]", hw - 0.6))
                };
                rots.push(format!("{{\"cy\":[{},{},{},{}],\"pads\":[{p1},{p2}]}}", -w, -h, w, h));
            }
            parts.push(format!("{{\"ref\":\"P{i}\",\"tht\":{},{}\"rots\":[{}]}}", i == 4, if i == 8 { p8 } else { "" }, rots.join(",")));
        }
        let pj = format!("{{\"parts\":[{}],\"field\":[\"FIELD\"]}}", parts.join(","));
        let rj = r#"{"edge":0.5,"hole_keep":5.0,"iso_margin":1.0,"rudy_cap":0.2,
            "edge_units":[{"parts":["P0"],"offsets":[[0,0]],"rots":[0],"side":"right","inset":6,
                           "body":[-12,-4,4,4],"keepout":[2,-4,6,4]}],
            "groups":[{"parts":["P1","P2"],"offsets":[[0,0],[4,0]],"rots":[0,0],"clear":[[-2,1,6,3]]}],
            "not_under_body":["P5"],
            "spread":{"parts":["P10","P11"],"min_share":0.5}}"#;
        (json::parse(&pj), json::parse(rj))
    }

    fn total(p: &Placer) -> f64 {
        let s = p.score();
        let heat: f64 = (0..p.parts.len()).map(|k| p.part_heat(k)).sum();
        s.hpwl + p.w_rudy * s.rudy + p.w_side * s.side + p.w_cross * s.cross + p.w_rule * s.rules + p.w_heat * heat
    }

    /// The cost change a move reports equals the change of the full score, and undo restores the score.
    #[test]
    fn moves_report_the_true_cost_change() {
        let (pj, rj) = problem();
        let mut p = Placer::new(&pj, &rj, 40.0, 30.0, 7);
        let heat = json::parse(&format!("{{\"nx\":4,\"ny\":4,\"v\":[{}]}}", (0..16).map(|i| (i % 3).to_string()).collect::<Vec<_>>().join(",")));
        p.set_heat(&heat, 20.0);
        p.start(None);
        for i in 0..400 {
            let before = total(&p);
            let (d, s, o) = p.try_move(8.0);
            let after = total(&p);
            assert!((after - before - d).abs() < 1e-6 * (1.0 + before.abs()), "move {i}: reported {d}, real {}", after - before);
            if i % 2 == 0 {
                p.undo(&s, &o);
                assert!((total(&p) - before).abs() < 1e-6 * (1.0 + before.abs()), "move {i}: undo did not restore the score");
            }
        }
    }

    /// A chip with four fine-pitch pin rows, a part on every signal pin, and supply capacitors: the pin-side
    /// cost, the crossing cost and the decoupling links are all in play.
    fn chip_problem() -> (J, J) {
        chip_problem_near(&[])
    }

    /// The same, with parts that name their chip: (part, chip) pairs.
    fn chip_problem_near(near: &[(&str, &str)]) -> (J, J) {
        let rot = |cy: (f64, f64, f64, f64), pads: &[(String, f64, f64)], r: usize| {
            // quarter turns: (x, y) -> (-y, x)
            let t = |x: f64, y: f64| (0..r).fold((x, y), |(x, y), _| (-y, x));
            let (a, b) = (t(cy.0, cy.1), t(cy.2, cy.3));
            let ps: Vec<String> = pads.iter().map(|(n, x, y)| { let (x, y) = t(*x, *y); format!("[\"{n}\",{x},{y},0.15,0.15]") }).collect();
            format!("{{\"cy\":[{},{},{},{}],\"pads\":[{}]}}", a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1), ps.join(","))
        };
        let part = |name: &str, cy: (f64, f64, f64, f64), pads: Vec<(String, f64, f64)>| {
            format!("{{\"ref\":\"{name}\",\"tht\":false,\"rots\":[{}]}}", (0..4).map(|r| rot(cy, &pads, r)).collect::<Vec<_>>().join(","))
        };
        let mut chip = vec![];
        for side in 0..4 {
            for i in 0..6 {
                let along = -1.25 + 0.5 * i as f64;
                let (x, y) = [(-3.0, along), (along, -3.0), (3.0, along), (along, 3.0)][side];
                let net = if i == 0 { "VDD".to_string() } else if i == 5 { "+3V3".to_string() } else { format!("S{side}_{i}") };
                chip.push((net, x, y));
            }
        }
        let mut parts = vec![part("U1", (-3.5, -3.5, 3.5, 3.5), chip)];
        for side in 0..4 {
            for i in 1..5 {
                parts.push(part(&format!("R{side}{i}"), (-1.0, -0.5, 1.0, 0.5), vec![(format!("S{side}_{i}"), -0.5, 0.0), (format!("S{}_{}", (side + 1) % 4, i), 0.5, 0.0)]));
            }
        }
        for i in 0..4 {
            parts.push(part(&format!("C{i}"), (-1.0, -0.5, 1.0, 0.5), vec![(if i < 2 { "VDD" } else { "+3V3" }.to_string(), -0.5, 0.0), ("GND".to_string(), 0.5, 0.0)]));
        }
        let mut pj = format!("{{\"parts\":[{}],\"field\":[]}}", parts.join(","));
        for (r, chip) in near {
            pj = pj.replace(&format!("\"ref\":\"{r}\""), &format!("\"ref\":\"{r}\",\"near\":\"{chip}\""));
        }
        let rj = r#"{"edge":0.5,"hole_keep":0.0,"iso_margin":1.0,"rudy_cap":0.5,"edge_units":[],"groups":[],"not_under_body":[],
            "plane_nets":["+3V3"],"crowding_weight":3,"decouple":true,"side":1.0,"crossing_weight":3}"#;
        (json::parse(&pj), json::parse(rj))
    }

    /// A part that names its chip gets a link to it: a supply capacitor keeps its one link (now to the named
    /// chip), and a part the automatic rule would not take (a resistor on signal nets) gets one too.
    #[test]
    fn named_chip_links() {
        let count = |near: &[(&str, &str)]| {
            let (pj, rj) = chip_problem_near(near);
            Placer::new(&pj, &rj, 40.0, 30.0, 3).nets.iter().filter(|n| n.starts_with("decouple#")).count()
        };
        assert_eq!(count(&[]), 4);
        assert_eq!(count(&[("C0", "U1")]), 4, "a named capacitor is not handed out a second time");
        assert_eq!(count(&[("C0", "U1"), ("R01", "U1")]), 5, "a named part that is no supply capacitor is tied too");
        assert_eq!(count(&[("C0", "U9")]), 4, "an unknown part (the export stops on one; the placer alone ignores it): the automatic rule takes the capacitor");
    }

    /// With the pin-side cost, the crossing cost and the decoupling links on, a move still reports the true
    /// change of the full score; every capacitor got a link; and the placer ends with them near the chip.
    #[test]
    fn side_crossing_and_decoupling_terms_are_exact() {
        let (pj, rj) = chip_problem();
        let mut p = Placer::new(&pj, &rj, 40.0, 30.0, 3);
        assert_eq!(p.nets.iter().filter(|n| n.starts_with("decouple#")).count(), 4, "one link per supply capacitor");
        assert!(p.parts[0].rots[0].pads.iter().all(|q| q.out != (0.0, 0.0)), "every chip pad is in a fine-pitch row");
        p.start(None);
        let mut seen = (false, false);
        for i in 0..600 {
            let before = total(&p);
            let sc = p.score();
            seen = (seen.0 || sc.side > 0.0, seen.1 || sc.cross > 0.0);
            let (d, s, o) = p.try_move(8.0);
            let after = total(&p);
            assert!((after - before - d).abs() < 1e-6 * (1.0 + before.abs()), "move {i}: reported {d}, real {}", after - before);
            if i % 2 == 0 {
                p.undo(&s, &o);
                assert!((total(&p) - before).abs() < 1e-6 * (1.0 + before.abs()), "move {i}: undo did not restore the score");
            }
        }
        assert!(seen.0 && seen.1, "the random start had no wrong-side connection or no crossing: the test checks nothing");
        p.anneal(false, 2.0);
        assert!(p.score().rules < 1e-6);
        for c in 0..4 {
            let k = p.parts.len() - 4 + c;
            let d = (p.px[k] - p.px[0]).abs().max((p.py[k] - p.py[0]).abs());
            assert!(d < 9.0, "capacitor C{c} ended {d:.1} mm from the chip's middle");
        }
    }

    /// Local re-placement: units that are not near the given points stay exactly in place, and the board
    /// stays legal.
    #[test]
    fn local_replacement_moves_only_parts_near_the_points() {
        let (pj, rj) = problem();
        let mut p = Placer::new(&pj, &rj, 40.0, 30.0, 5);
        p.start(None);
        p.anneal(false, 0.5);
        assert!(p.score().rules < 1e-6);
        let before = (p.ux.clone(), p.uy.clone(), p.ur.clone());
        let at = (p.px[6], p.py[6]);
        let free = p.free_near(&[at], 5.0, 12);
        assert!(free >= 1 && free < p.units.len(), "{free} of {} units free", p.units.len());
        let frozen = p.frozen.clone();
        p.set_heat(&json::parse("{\"nx\":1,\"ny\":1,\"v\":[1]}"), 5.0);
        p.anneal(true, 1.0);
        for u in 0..p.units.len() {
            if frozen[u] {
                assert_eq!((p.ux[u], p.uy[u], p.ur[u]), (before.0[u], before.1[u], before.2[u]), "frozen unit {u} moved");
            }
        }
        assert!(p.score().rules < 1e-6, "rule breaks after the local re-placement: {}", p.score().rules);
    }

    /// Same seed, same placement; and a roomy board ends with no rule broken and every part on the grid.
    #[test]
    fn placement_is_repeatable_and_legal() {
        let (pj, rj) = problem();
        let run = |seed| {
            let mut p = Placer::new(&pj, &rj, 40.0, 30.0, seed);
            p.start(None);
            p.anneal(false, 0.5);
            (p.px.clone(), p.py.clone(), p.pr.clone(), p.score().rules)
        };
        let (a, b) = (run(3), run(3));
        assert_eq!((&a.0, &a.1, &a.2), (&b.0, &b.1, &b.2));
        assert!(a.3 < 1e-6, "rule breaks left: {}", a.3);
        assert!(a.0.iter().chain(a.1.iter()).all(|v| ((v / 0.05).round() * 0.05 - v).abs() < 1e-9));
        // nothing off the board
        assert!(a.0.iter().all(|&x| x > 0.0 && x < 40.0) && a.1.iter().all(|&y| y > 0.0 && y < 30.0));
        // the edge unit kept its place on the right edge
        assert!((a.0[0] - 34.0).abs() < 1e-9);
    }

    /// A part on an edge that may slide along it keeps its distance from that edge and its rotation, and
    /// no big free part ends in the strip of board it lies in.
    #[test]
    fn edge_part_slides_and_keeps_its_strip_clear() {
        let (pj, rj) = problem_with("\"edge\":\"t\",\"x\":20,\"y\":2.5,\"rot\":0,");
        let mut slid = false;
        for seed in 1..4 {
            let mut p = Placer::new(&pj, &rj, 40.0, 30.0, seed);
            p.strip_share = 0.15; // the 8 mm part on a 40 mm edge
            p.strip_big = 5.0;
            p.start(None);
            p.anneal(false, 0.5);
            assert!(p.score().rules < 1e-6, "rule breaks left: {}", p.score().rules);
            assert!((p.py[8] - 2.5).abs() < 1e-9 && p.pr[8] == 0, "P8 left its edge: y {} rot {}", p.py[8], p.pr[8]);
            slid |= (p.px[8] - 20.0).abs() > 0.5;
            assert_eq!(p.strips, vec![(0.0, 0.0, 40.0, 4.525)]);
            for k in [0, 4] {
                assert!(p.cy(k).1 >= 4.525 - 1e-9, "big part P{k} stands in the edge part's strip");
            }
        }
        assert!(slid, "the edge part never moved along its edge");
        // at the usual half-the-edge share this short part claims no strip
        let mut p = Placer::new(&pj, &rj, 40.0, 30.0, 1);
        p.start(None);
        assert!(p.strips.is_empty());
    }
}

/// A position on the old board through a warp map (column boundaries every 0.5 mm, see `warp_map`).
fn warp_at(m: &[f64], x: f64) -> f64 {
    let step = 0.5;
    let n = m.len() - 1;
    if x <= 0.0 {
        return x * (m[1] - m[0]) / step;
    }
    let i = ((x / step) as usize).min(n - 1);
    let t = (x - i as f64 * step) / step;
    m[i] + t * (m[i + 1] - m[i])
}

/// parts.json with only the big parts: those with at least `min_pads` pads, and every held part (locked, or
/// tied to a corner). For placing the big parts by themselves first.
pub fn big_only(parts: &J, min_pads: usize) -> J {
    let J::Obj(top) = parts else { return J::Null };
    let keep = |p: &J| p.get("rots").a().first().map_or(0, |r| r.get("pads").a().len()) >= min_pads || matches!(p.get("fixed"), J::Bool(true)) || matches!(p.get("edge"), J::Str(_)) || matches!(p.get("corner"), J::Str(_));
    J::Obj(top.iter().map(|(k, v)| (k.clone(), if k == "parts" { J::Arr(v.a().iter().filter(|p| keep(p)).cloned().collect()) } else { v.clone() })).collect())
}
