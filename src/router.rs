// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
//! Multi-layer grid router.
//!
//! * Grid of `g` mm cells on every copper layer (0 = F.Cu, last = B.Cu, inner layers between); 8-direction
//!   moves and through vias. A layer given to one net as a plane (`plane` in the problem) carries no tracks:
//!   that net's SMD pads get a via beside them instead, and its through-hole pads reach the plane directly.
//! * Every piece of copper is stamped into count maps, one map per "probe radius" (each track half-width
//!   in use, and the via radius): a cell is marked when a track or via of that radius centred there would
//!   come closer than the clearance to the copper. Counts are per distinct net, so a net can lift its own
//!   copper out (rip-up) exactly.
//!   - `hard`: pads, ground fan-out vias, finished ground copper. Never crossed.
//!   - `soft`: routed signal tracks. Crossed at a price during negotiation.
//!   - `block`: board edge, drilled holes, keep-out areas (everyone).
//! * Negotiated congestion (PathFinder, McMurchie and Ebeling 1995): all nets route, overlaps allowed but
//!   priced; each round the price of sharing rises, and cells that stay contested gather history cost,
//!   until no two nets overlap.
//! * Then a polish pass (re-route each net alone, keep it if cheaper) and pull-tight (each stretch of
//!   track between fixed points is replaced by the shortest two-segment 45-degree path that fits).
//! * Ground: a via beside every SMD ground pad first, a best-effort ground tree last, stitching vias;
//!   pours are added afterwards in KiCad (plugin/apply_file.py).

use crate::geom::*;
use crate::json::{esc, J};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fmt::Write as _;
use std::time::Instant;

pub struct Params {
    pub max_it: usize,
    pub pf0: f32,
    pub pf_mult: f32,
    pub pf_max: f32, // ceiling on the sharing price, so history cost keeps steering late rounds
    pub hf: f32,
    pub via_cost: f64, // mm of track a via is worth
    pub turn: f64,     // mm of track a change of direction is worth
    pub max_exp: usize,
    pub smooth: usize,
    pub polish: usize,
    pub gnd_tree: bool,
    pub gnd_pf: f32, // price per cell for ground pushing through a signal track
    pub hweight: f32,
    pub full_every: usize,
    pub margin: f64, // < 0: automatic (see R::new)
    pub grid: f64,    // > 0: override the problem's grid, mm
    pub vias: bool,   // a wide track gets several vias in parallel at a layer change (see R::new)
    pub neck: bool,   // allow narrowing near own pads (width from the problem's rules.neck)
    pub neck_d: f64,  // how far from its pads a track may stay narrow, mm
    pub shove: bool,  // push-and-shove for whatever negotiation leaves contested
    pub spokes: bool, // keep thermal-spoke paths of ground and plane pads free
    pub save: String, // write every net's grid paths here, for a later warm start
    pub warm: String, // start from the paths of an earlier run on the same grid (see R::load_warm)
    pub warm_shift: (f64, f64), // mm the board's parts were shifted by since the warm file was saved (a board cut on one side)
    pub warm_shift2: Option<(f64, f64)>, // the shift of a block of parts that was pushed as one (an edge step): nets wholly in it keep their tracks, moved
    // guide=FILE: the paths of an earlier route of the same circuit with the parts elsewhere (a board that was
    // scaled). Each old track is carried to where its net's pads stand now, and cells near it cost that net
    // less (guide_f per step, within guide_r mm): the search starts from a layout that worked.
    pub guide: String,
    pub guide_f: f32,
    pub guide_r: f64,
    pub warm_pf: f32, // sharing price a warm start begins negotiating at (high: kept tracks are not cut cheaply)
    // Stop negotiating after this many rounds without fewer contested cells (0: never, the default). Tried
    // at 8 for warm starts (2026-12-10): at 70.8 x 63.1 mm it stopped after 31 rounds with a net open that
    // the full 60 rounds close, so it stays off.
    pub stall: usize,
    /// Give a route up early (0: off): from round 20 on, with the sharing price at its ceiling, the fall of the
    /// conflict count over the last 10 rounds is projected to the round limit; if more than `pace` nets would
    /// still be in conflict (more than the finishing step can close), the rounds end. If the conflicts are then
    /// spread over the board (more than `give_clusters` groups of spots within `give_r` mm of each other, or
    /// circles of `give_r` round them covering more than `give_cover` of the board) the router stops with exit
    /// code 5: a local repair cannot help. If they are local, it goes on as after any last round.
    pub pace: usize,
    pub give_clusters: usize,
    pub give_cover: f64,
    pub give_r: f64,
    pub fan_neck: bool, // fan-out tracks of supply pads narrow beside fine-pitch pads
    // Rip-up and re-route for the nets negotiation and shoving leave open (after Freerouting, 2026-12-10):
    // an open net may take the room of routed ones, which are ripped and queued. Passes (0: off), the
    // sharing price of pass 1 (rises linearly per pass), and a time limit in seconds per call.
    // Off by default: on the given-up 69.0 x 61.5 mm test board it left 7 open nets at 7 at every price
    // (0.5 to 15) and rip limit (1 to 3) tried; negotiation and shoving had already taken what it finds.
    pub ripup: usize,
    pub rip_cost: f32,
    pub rip_sec: f64,
    pub rip_max: usize, // most nets one net may rip at a time
    // Warm starts: every net the earlier run could not route gets its pin exits guarded (see R::guard_exits):
    // this many mm straight out from each of its fine-pitch pads, and a via spot at the end (0: off)
    pub guard: f64,
    pub guard_at: String, // "x:y,x:y": pads at these places get a guarded exit too, whatever their net
}

impl Default for Params {
    fn default() -> Self {
        Params {
            max_it: 120,
            pf0: 0.5,
            pf_mult: 1.3,
            pf_max: 1000.0,
            hf: 0.3,
            via_cost: 3.0,
            turn: 0.1,
            max_exp: 0, // 0: twice the number of grid nodes, so a search that finds nothing has seen everything
            smooth: 2,
            polish: 2,
            gnd_tree: true,
            gnd_pf: 4.0,
            hweight: 1.0,
            full_every: 10,
            margin: -1.0,
            grid: 0.0,
            vias: true,
            neck: true,
            neck_d: 1.0,
            shove: true,
            spokes: true,
            save: String::new(),
            warm: String::new(),
            warm_shift: (0.0, 0.0),
            warm_shift2: None,
            guide: String::new(),
            guide_f: 0.7,
            guide_r: 0.3,
            warm_pf: 4.0,
            stall: 0,
            fan_neck: true,
            pace: 0,
            give_clusters: 8,
            give_cover: 0.2,
            give_r: 6.0,
            ripup: 0,
            rip_cost: 0.5,
            rip_sec: 90.0,
            rip_max: 3,
            guard: 1.0,
            guard_at: String::new(),
        }
    }
}

impl Params {
    pub fn set(&mut self, k: &str, v: &str) {
        match k {
            "save" => return self.save = v.to_string(),
            "warm" => return self.warm = v.to_string(),
            "guide" => return self.guide = v.to_string(),
            "guard_at" => return self.guard_at = v.to_string(),
            "warm_shift" => {
                let (x, y) = v.split_once(':').expect("warm_shift=dx:dy");
                return self.warm_shift = (x.parse().unwrap(), y.parse().unwrap());
            }
            "warm_shift2" => {
                let (x, y) = v.split_once(':').expect("warm_shift2=dx:dy");
                return self.warm_shift2 = Some((x.parse().unwrap(), y.parse().unwrap()));
            }
            _ => {}
        }
        let f = || v.parse::<f64>().unwrap_or_else(|_| panic!("bad value {v} for {k}"));
        match k {
            "max_it" => self.max_it = f() as usize,
            "pf0" => self.pf0 = f() as f32,
            "pf_mult" => self.pf_mult = f() as f32,
            "pf_max" => self.pf_max = f() as f32,
            "hf" => self.hf = f() as f32,
            "via_cost" => self.via_cost = f(),
            "turn" => self.turn = f(),
            "max_exp" => self.max_exp = f() as usize,
            "smooth" => self.smooth = f() as usize,
            "polish" => self.polish = f() as usize,
            "gnd_tree" => self.gnd_tree = f() != 0.0,
            "gnd_pf" => self.gnd_pf = f() as f32,
            "hweight" => self.hweight = f() as f32,
            "full_every" => self.full_every = (f() as usize).max(1),
            "margin" => self.margin = f(),
            "vias" => self.vias = f() != 0.0,
            "neck" => self.neck = f() != 0.0,
            "grid" => self.grid = f(),
            "neck_d" => self.neck_d = f(),
            "shove" => self.shove = f() != 0.0,
            "spokes" => self.spokes = f() != 0.0,
            "warm_pf" => self.warm_pf = f() as f32,
            "guide_f" => self.guide_f = f() as f32,
            "guide_r" => self.guide_r = f(),
            "stall" => self.stall = f() as usize,
            "fan_neck" => self.fan_neck = f() != 0.0,
            "pace" => self.pace = f() as usize,
            "give_clusters" => self.give_clusters = f() as usize,
            "give_cover" => self.give_cover = f(),
            "give_r" => self.give_r = f(),
            "ripup" => self.ripup = f() as usize,
            "rip_cost" => self.rip_cost = f() as f32,
            "rip_sec" => self.rip_sec = f(),
            "rip_max" => self.rip_max = f() as usize,
            "guard" => self.guard = f(),
            _ => panic!("unknown parameter {k}"),
        }
    }
}

struct Pad {
    lm: u8,
    poly: Poly,
    x: f64,
    y: f64,
    tht: bool,
    rf: String,
    targets: Vec<u32>,
    tbox: (i32, i32, i32, i32),
}

struct Net {
    name: String,
    w: f64,
    ri: usize,
    rank: i32,
    field: bool,
    skip: bool,
    pads: Vec<usize>,
    hard: Vec<Shape>,
    soft: Vec<Shape>,
    paths: Vec<Vec<u32>>,
    zone: Vec<u32>, // cells where this net may narrow to the neck width
    plane: Option<usize>, // layer this net owns as a plane
    fan: Vec<Vec<u32>>,   // fixed via stubs beside its SMD pads (ground, plane nets)
    vh: Vec<usize>, // hole cells of the placed copper's vias, stamped in the hole maps
    // this net's via (its net class's size) and, for a wide track, the group of vias a layer change gets
    via_r: f64,            // pad radius of one via
    via_drill: f64,        // its hole
    vsi: usize,            // probe radius index of one via
    hk: usize,             // index of its hole size (hole-spacing maps)
    offs: Vec<(i32, i32)>, // hole positions of a layer change, in cells from the path's cell ([(0, 0)]: one via)
    vfr: f64,              // radius of the disc that holds the whole group
    vri: usize,            // probe radius index of that disc
    clr: f64,              // this net's clearance (its net class's); between two nets the larger one counts
    nri: Option<usize>,    // probe index of its neck width, if it may narrow
    guide: Vec<u32>,       // nodes (layer, cell) near where this net ran in an earlier route (see Params::guide)
    failed: bool,
    blocked: bool,
    span: f64,
}

#[derive(PartialEq)]
struct Item {
    f: f32,
    g: f32,
    n: u32,
    d: i8,
}
impl Eq for Item {}
impl Ord for Item {
    fn cmp(&self, o: &Self) -> Ordering {
        o.f.total_cmp(&self.f).then_with(|| o.n.cmp(&self.n))
    }
}
impl PartialOrd for Item {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

const DIRS: [(i32, i32); 8] = [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)];
const SQ2: f32 = std::f32::consts::SQRT_2;

enum Fail {
    Blocked,  // no path even through other nets' tracks
    Budget,   // search gave up (expansion limit)
}

pub struct R {
    p: Params,
    g: f64,
    nx: usize,
    ny: usize,
    n2: usize,
    w: f64,
    h: f64,
    #[allow(dead_code)]
    clr: f64,
    margin: f64,
    via_r: f64,
    via_cost: f32,
    turn: f32,
    iso: (f64, f64, f64, f64),
    // probe classes: copper of half width radii[k] that needs clearance rcl[k]
    radii: Vec<f64>,
    rcl: Vec<f64>,
    cmax: f64, // the largest clearance of any net
    vr: usize,
    nl: usize,      // copper layers
    rl: Vec<usize>, // layers that carry tracks (not planes)
    allm: u8,       // layer mask of a through via
    block: Vec<Vec<Vec<bool>>>,
    isob: Vec<Vec<bool>>,
    padnear: Vec<Vec<bool>>,
    hard: Vec<Vec<Vec<u16>>>,
    soft: Vec<Vec<Vec<u16>>>,
    mark: Vec<Vec<Vec<u32>>>,
    sid: u32,
    hist: Vec<f32>,
    histv: Vec<f32>,
    gc: Vec<f32>,
    came: Vec<u32>,
    seen: Vec<u32>,
    ep: u32,
    forced: Vec<u32>,
    fep: u32,
    pads: Vec<Pad>,
    nets: Vec<Net>,
    netidx: HashMap<String, usize>,
    stitch: Vec<u32>,
    stats: Vec<(String, String)>,
    where_: Vec<String>,
    // neck-down: near its own pads a wide track may narrow to neck_w (probe radius index rn)
    neck_w: f64,
    rn: Option<usize>,
    nz: Vec<u32>,
    nzep: u32,
    cur_neck: Option<usize>,
    // guide of the net in hand: nodes marked with the present gdep cost guide_f per step
    gd: Vec<u32>,
    gdep: u32,
    // drilled-hole spacing, one map per hole size in use: cells where a new hole of that size would be too
    // close to an existing via's hole
    holes: Vec<Vec<u16>>,
    hole_d: Vec<f64>,  // the hole sizes; [0] is the board's own via
    hole_gap: f64,     // wall to wall, with the rounding margin
    via_drill: f64,
    // the via in force (set with the neck zone, see set_neck / set_via): probe index, copper radius, hole
    // cells, hole size index, price factor
    cv_ri: usize,
    cv_r: f64,
    cv_offs: Vec<(i32, i32)>,
    cv_hk: usize,
    cv_cost: f32,
    fc: Option<(usize, usize)>, // first conflict found by conflicts(): (branch, position)
    gt: Option<(usize, Vec<usize>)>, // ground tree in the hard copper: index of its first shape, its vias
    spk: Vec<(usize, usize, f64, f64)>, // spoke reservations in the hard copper: (net, shape index, pad x, y)
    walled: Vec<(f64, f64)>,            // pads a net could not reach even through other tracks
}

/// Hole positions of `n` vias in parallel, in grid cells from the cell where the track changes layer: the
/// corners of a regular polygon, each moved to the grid, no two closer than `pitch` (mm), as tight as that
/// allows. One via sits on the cell itself.
fn via_group(n: usize, pitch: f64, g: f64) -> Vec<(i32, i32)> {
    if n <= 1 {
        return vec![(0, 0)];
    }
    let pi = std::f64::consts::PI;
    let mut r = pitch / (2.0 * (pi / n as f64).sin());
    loop {
        let mut best: Option<(f64, Vec<(i32, i32)>)> = None;
        for turn in 0..8 {
            let a0 = turn as f64 * pi / (4.0 * n as f64);
            let pts: Vec<(i32, i32)> = (0..n)
                .map(|k| {
                    let a = a0 + 2.0 * pi * k as f64 / n as f64;
                    ((r * a.cos() / g).round() as i32, (r * a.sin() / g).round() as i32)
                })
                .collect();
            let apart = (0..n).all(|a| (0..a).all(|b| (((pts[a].0 - pts[b].0).pow(2) + (pts[a].1 - pts[b].1).pow(2)) as f64).sqrt() * g >= pitch - 1e-9));
            if apart {
                let far = pts.iter().map(|&(i, j)| ((i * i + j * j) as f64).sqrt()).fold(0.0, f64::max);
                if best.as_ref().map_or(true, |b| far < b.0) {
                    best = Some((far, pts));
                }
            }
        }
        if let Some((_, pts)) = best {
            return pts;
        }
        r += g / 4.0;
    }
}

fn rid(radii: &mut Vec<f64>, rcl: &mut Vec<f64>, r: f64, c: f64) -> usize {
    if let Some(k) = (0..radii.len()).find(|&k| (radii[k] - r).abs() < 1e-6 && (rcl[k] - c).abs() < 1e-6) {
        k
    } else {
        radii.push(r);
        rcl.push(c);
        radii.len() - 1
    }
}

fn poly_of(v: &J) -> Poly {
    Poly::new(v.a().iter().map(|q| (q.a()[0].f(), q.a()[1].f())).collect())
}

fn lmask(v: &J) -> u8 {
    v.a().iter().fold(0u8, |m, l| m | (1 << (l.f() as u8)))
}

impl R {
    pub fn new(pj: &J, mut p: Params) -> R {
        let t0 = Instant::now();
        let ru = pj.get("rules");
        let g = if p.grid > 0.0 { p.grid } else { ru.get("grid").f() };
        let clr = ru.get("clr").f();
        let edge = ru.get("edge").f();
        let via_r = ru.get("via_d").f() / 2.0;
        // copper to the wall of a drilled hole: the board's own rule (older problem files carry none: 0.25 mm)
        let hole_clr = match ru.get("hole_clr") {
            J::Num(v) => *v,
            _ => 0.25,
        };
        let iv: Vec<f64> = ru.get("iso").a().iter().map(|v| v.f()).collect();
        let iso = (iv[0], iv[1], iv[2], iv[3]);
        // Clearances are measured exactly from each cell centre, and every track runs from centre to centre in
        // straight or 45-degree steps. Between two centres a track can come closer to a corner than at either
        // centre by at most g*g / (4 * distance), and the distance is never under the clearance; 0.005 mm is
        // for rounding. (Until 2026-12-09 this was half a cell diagonal, 0.076 mm on the 0.1 mm grid, which
        // closed both grid lines through a 0.5 mm pitch pin that sits 0.05 mm off the grid.)
        // (with a clearance per net class, the smallest one sets this)
        let cmin = pj.get("nets").a().iter().fold(clr, |m, nj| match nj.get("clr") { J::Num(v) if *v > 0.0 => m.min(*v), _ => m });
        let margin = if p.margin >= 0.0 { p.margin } else { g * g / (4.0 * cmin) + 0.005 };
        let outline = poly_of(pj.get("outline"));
        let (w, h) = (outline.x1, outline.y1);
        let nx = (w / g).ceil() as usize + 1;
        let ny = (h / g).ceil() as usize + 1;
        let n2 = nx * ny;

        let mut radii = vec![];
        let mut rcl = vec![];
        let neck_w = if p.neck { match ru.get("neck") { J::Num(x) => *x, _ => 0.0 } } else { 0.0 };
        let via_drill = ru.get("via_drill").f();
        // Vias in parallel where a wide track changes layer: one via carries what its plated wall carries
        // (wall section = pi x hole x plating), a track what its section carries (width x copper thickness).
        // A track gets as many vias as make up its own section, 8 at most. Rules cu and plating in mm
        // (35 um copper, 20 um plating if the problem names none); vias=0 turns it off.
        let fnum = |k: &str, d: f64| match ru.get(k) { J::Num(v) => *v, _ => d };
        let (cu, plating) = (fnum("cu", 0.035), fnum("plating", 0.02));
        let mut hole_d = vec![via_drill];
        let mut nets = vec![];
        let mut netidx = HashMap::new();
        for nj in pj.get("nets").a() {
            let name = nj.get("name").s().to_string();
            let wd = nj.get("width").f();
            let nclr = match nj.get("clr") { J::Num(v) if *v > 0.0 => *v, _ => clr };
            let ri = rid(&mut radii, &mut rcl, wd / 2.0, nclr);
            let nri = if neck_w > 0.0 && wd > neck_w + 1e-9 { Some(rid(&mut radii, &mut rcl, neck_w / 2.0, nclr)) } else { None };
            // the net class's own via, if the problem gives one
            let nvr = match nj.get("via_d") { J::Num(v) if *v > 0.0 => *v / 2.0, _ => via_r };
            let nvd = match nj.get("via_drill") { J::Num(v) if *v > 0.0 => *v, _ => via_drill };
            let hk = match hole_d.iter().position(|&d| (d - nvd).abs() < 1e-6) {
                Some(k) => k,
                None => { hole_d.push(nvd); hole_d.len() - 1 }
            };
            let nv = if p.vias { ((wd * cu / (std::f64::consts::PI * nvd * plating) - 1e-6).ceil() as usize).clamp(1, 8) } else { 1 };
            let offs = via_group(nv, (nvd + 0.25 + 0.02).max(2.0 * nvr), g);
            let vfr = offs.iter().map(|&(i, j)| ((i * i + j * j) as f64).sqrt() * g).fold(0.0, f64::max) + nvr;
            let vsi = rid(&mut radii, &mut rcl, nvr, nclr);
            let vri = rid(&mut radii, &mut rcl, vfr, nclr);
            netidx.insert(name.clone(), nets.len());
            nets.push(Net {
                name,
                w: wd,
                ri,
                rank: nj.get("rank").f() as i32,
                field: nj.get("field").b(),
                skip: nj.get("skip").b(),
                pads: vec![],
                hard: vec![],
                soft: vec![],
                paths: vec![],
                zone: vec![],
                plane: match nj.get("plane") { J::Num(x) if *x >= 0.0 => Some(*x as usize), _ => None },
                fan: vec![],
                vh: vec![],
                via_r: nvr,
                via_drill: nvd,
                vsi,
                hk,
                offs,
                vfr,
                vri,
                clr: nclr,
                nri,
                guide: vec![],
                failed: false,
                blocked: false,
                span: 0.0,
            });
        }
        {
            let mut seen: Vec<(i64, i64, usize)> = vec![];
            for n in &nets {
                let key = ((n.w * 1000.0).round() as i64, (n.via_drill * 1000.0).round() as i64, n.offs.len());
                if n.offs.len() > 1 && !seen.contains(&key) {
                    seen.push(key);
                    println!("{} mm tracks: {} vias of {}/{} mm at every layer change (within {:.2} mm)", n.w, n.offs.len(), 2.0 * n.via_r, n.via_drill, n.vfr);
                }
            }
        }
        let vr = rid(&mut radii, &mut rcl, via_r, clr);
        let rn = nets.iter().find_map(|n: &Net| n.nri); // Some: at least one net may narrow
        let cmax = nets.iter().fold(clr, |m, n: &Net| m.max(n.clr));
        let nr = radii.len();
        let nl = match pj.get("layers") { J::Num(x) => *x as usize, _ => 2 };
        if p.max_exp == 0 {
            p.max_exp = 2 * nl * n2;
        }
        assert!((2..=8).contains(&nl), "2 to 8 copper layers");
        let rl: Vec<usize> = (0..nl).filter(|&l| !nets.iter().any(|n: &Net| n.plane == Some(l))).collect();
        let allm = ((1u32 << nl) - 1) as u8;

        let mut r = R {
            via_cost: (p.via_cost / g) as f32,
            turn: (p.turn / g) as f32,
            p,
            g,
            nx,
            ny,
            n2,
            w,
            h,
            clr,
            margin,
            via_r,
            iso,
            radii,
            rcl,
            cmax,
            vr,
            nl,
            rl,
            allm,
            block: (0..nr).map(|_| (0..nl).map(|_| vec![false; n2]).collect()).collect(),
            isob: (0..nr).map(|_| vec![false; n2]).collect(),
            padnear: (0..nl).map(|_| vec![false; n2]).collect(),
            hard: (0..nr).map(|_| (0..nl).map(|_| vec![0u16; n2]).collect()).collect(),
            soft: (0..nr).map(|_| (0..nl).map(|_| vec![0u16; n2]).collect()).collect(),
            mark: (0..nr).map(|_| (0..nl).map(|_| vec![0u32; n2]).collect()).collect(),
            sid: 0,
            hist: vec![0.0; nl * n2],
            histv: vec![0.0; n2],
            gc: vec![0.0; nl * n2],
            came: vec![u32::MAX; nl * n2],
            seen: vec![0; nl * n2],
            ep: 0,
            forced: vec![0; nl * n2],
            fep: 0,
            pads: vec![],
            nets,
            netidx,
            stitch: vec![],
            stats: vec![],
            where_: vec![],
            neck_w,
            rn,
            nz: vec![0; n2],
            nzep: 0,
            cur_neck: None,
            gd: vec![0; nl * n2],
            gdep: 1,
            holes: hole_d.iter().map(|_| vec![0; n2]).collect(),
            hole_d,
            hole_gap: 0.25 + 0.02,
            via_drill,
            cv_ri: vr,
            cv_r: via_r,
            cv_offs: vec![(0, 0)],
            cv_hk: 0,
            cv_cost: 1.0,
            fc: None,
            gt: None,
            spk: vec![],
            walled: vec![],
        };

        // An area with no clearance of its own (a keep-out, the isolation area) is only a track's half-width
        // away, so the same corner-cutting between two cell centres needs more: sqrt(r^2 + g^2/2) - r.
        let near = |rad: f64| margin.max((rad * rad + g * g / 2.0).sqrt() - rad + 0.005);
        // board edge
        for c in 0..n2 {
            let (x, y) = r.xy(c);
            let inside = outline.contains(x, y);
            let d = if inside { outline.edge_dist(x, y) } else { 0.0 };
            for ri in 0..nr {
                let bad = !inside || d < edge + r.radii[ri] + margin;
                for l in 0..nl {
                    r.block[ri][l][c] = bad;
                }
            }
            let dx = (iso.0 - x).max(x - iso.2).max(0.0);
            let dy = (iso.1 - y).max(y - iso.3).max(0.0);
            let di = (dx * dx + dy * dy).sqrt();
            for ri in 0..nr {
                r.isob[ri][c] = di < r.radii[ri] + near(r.radii[ri]);
            }
        }
        // drilled holes: copper keeps the clearance from the hole wall
        for hj in pj.get("holes").a() {
            let s = Shape::Cap { ax: hj.get("x").f(), ay: hj.get("y").f(), bx: hj.get("x").f(), by: hj.get("y").f(), r: hj.get("r").f(), lm: r.allm };
            for ri in 0..nr {
                let d = clr.max(hole_clr) + r.radii[ri] + margin;
                r.paint_block(&s, d, ri);
            }
        }
        // keep-out areas: no copper inside (no clearance needed to the area's edge)
        for kj in pj.get("keepouts").a() {
            let s = Shape::Pg { p: poly_of(kj.get("poly")), lm: lmask(kj.get("layers")) };
            for ri in 0..nr {
                let d = r.radii[ri] + near(r.radii[ri]);
                r.paint_block(&s, d, ri);
            }
        }
        // pads
        let mut nonet: Vec<Shape> = vec![];
        for pj_ in pj.get("pads").a() {
            let lm = lmask(pj_.get("layers"));
            let poly = poly_of(pj_.get("poly"));
            let net = r.netidx.get(pj_.get("net").s()).copied();
            let pad = Pad {
                lm,
                poly: poly.clone(),
                x: pj_.get("x").f(),
                y: pj_.get("y").f(),
                tht: pj_.get("tht").b(),
                rf: pj_.get("ref").s().to_string(),
                targets: vec![],
                tbox: (0, 0, 0, 0),
            };
            // vias stay off every pad
            let s = Shape::Pg { p: poly.clone(), lm };
            let (x0, y0, x1, y1) = s.bbox();
            let d = via_r + 0.02;
            for (j, i) in r.window(x0 - d, y0 - d, x1 + d, y1 + d) {
                let c = j * nx + i;
                let (x, y) = r.xy(c);
                if s.dist(x, y) < d {
                    for l in 0..nl {
                        if lm & (1 << l) != 0 {
                            r.padnear[l][c] = true;
                        }
                    }
                }
            }
            match net {
                Some(n) => {
                    let k = r.pads.len();
                    r.pads.push(pad);
                    r.nets[n].pads.push(k);
                    r.nets[n].hard.push(s);
                }
                None => nonet.push(s),
            }
        }
        for k in 0..r.pads.len() {
            let (t, b) = r.pad_targets(k);
            r.pads[k].targets = t;
            r.pads[k].tbox = b;
        }
        for n in 0..r.nets.len() {
            let ps = &r.nets[n].pads;
            let xs: Vec<f64> = ps.iter().map(|&k| r.pads[k].x).collect();
            let ys: Vec<f64> = ps.iter().map(|&k| r.pads[k].y).collect();
            let span = xs.iter().cloned().fold(f64::MIN, f64::max) - xs.iter().cloned().fold(f64::MAX, f64::min)
                + ys.iter().cloned().fold(f64::MIN, f64::max) - ys.iter().cloned().fold(f64::MAX, f64::min);
            r.nets[n].span = span;
        }
        if r.rn.is_some() {
            let nd = r.p.neck_d;
            for n in 0..r.nets.len() {
                if r.nets[n].w <= r.neck_w + 1e-9 {
                    continue;
                }
                let mut z: HashSet<u32> = HashSet::new();
                for &k in &r.nets[n].pads {
                    let pl = &r.pads[k].poly;
                    for (j, i) in r.window(pl.x0 - nd, pl.y0 - nd, pl.x1 + nd, pl.y1 + nd) {
                        if pl.dist(i as f64 * g, j as f64 * g) < nd {
                            z.insert((j * nx + i) as u32);
                        }
                    }
                }
                let mut z: Vec<u32> = z.into_iter().collect();
                z.sort_unstable();
                r.nets[n].zone = z;
            }
        }
        r.stamp(&nonet, 1, true, clr);
        for n in 0..r.nets.len() {
            let hs = std::mem::take(&mut r.nets[n].hard);
            let c = r.nets[n].clr;
            r.stamp(&hs, 1, true, c);
            r.nets[n].hard = hs;
        }
        r.reserve_all_spokes();
        println!(
            "grid {} mm, {} x {} cells x {} layers ({} for tracks), {} nets, {} pads, probe radii {:?}, clearance margin {:.3} mm, set up in {:.1}s",
            g, nx, ny, nl, r.rl.len(), r.nets.len(), r.pads.len(), r.radii, margin, t0.elapsed().as_secs_f64()
        );
        r
    }

    // ---------------------------------------------------------------- helpers
    fn xy(&self, c: usize) -> (f64, f64) {
        ((c % self.nx) as f64 * self.g, (c / self.nx) as f64 * self.g)
    }
    fn window(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<(usize, usize)> {
        let g = self.g;
        let i0 = (x0 / g).floor().max(0.0) as usize;
        let j0 = (y0 / g).floor().max(0.0) as usize;
        let i1 = ((x1 / g).ceil().max(0.0) as usize).min(self.nx - 1);
        let j1 = ((y1 / g).ceil().max(0.0) as usize).min(self.ny - 1);
        let mut v = Vec::with_capacity((i1 + 1 - i0.min(i1 + 1)) * (j1 + 1 - j0.min(j1 + 1)));
        for j in j0..=j1 {
            for i in i0..=i1 {
                v.push((j, i));
            }
        }
        v
    }
    fn paint_block(&mut self, s: &Shape, d: f64, ri: usize) {
        let (x0, y0, x1, y1) = s.bbox();
        for (j, i) in self.window(x0 - d, y0 - d, x1 + d, y1 + d) {
            let c = j * self.nx + i;
            let (x, y) = self.xy(c);
            if s.dist(x, y) < d {
                for l in 0..self.nl {
                    if s.lm() & (1 << l) != 0 {
                        self.block[ri][l][c] = true;
                    }
                }
            }
        }
    }

    /// Add (+1) or remove (-1) drilled holes of size index `hk` at the cells `holes` in the hole-spacing maps
    /// (counted per hole, whatever the net). Map k says where a hole of size k would be too close.
    fn hole_stamp(&mut self, holes: &[usize], delta: i32, hk: usize) {
        for k in 0..self.hole_d.len() {
            let d = (self.hole_d[hk] + self.hole_d[k]) / 2.0 + self.hole_gap;
            for &c in holes {
                let (x, y) = self.xy(c);
                for (j, i) in self.window(x - d, y - d, x + d, y + d) {
                    let (cx, cy) = (i as f64 * self.g, j as f64 * self.g);
                    if (cx - x).powi(2) + (cy - y).powi(2) < d * d {
                        let a = &mut self.holes[k][j * self.nx + i];
                        *a = (*a as i32 + delta).max(0) as u16;
                    }
                }
            }
        }
    }

    /// The via in force: net n's group of vias for a layer change of its track (`group`), or its single via
    /// (fan-out stubs, stitching); None: the board's own single via.
    fn set_via(&mut self, n: Option<usize>, group: bool) {
        match n {
            Some(n) if group => {
                let t = &self.nets[n];
                self.cv_ri = t.vri;
                self.cv_r = t.vfr;
                self.cv_hk = t.hk;
                self.cv_cost = t.offs.len() as f32;
                self.cv_offs = t.offs.clone();
            }
            Some(n) => {
                let t = &self.nets[n];
                self.cv_ri = t.vsi;
                self.cv_r = t.via_r;
                self.cv_hk = t.hk;
                self.cv_cost = 1.0;
                self.cv_offs = vec![(0, 0)];
            }
            None => {
                self.cv_ri = self.vr;
                self.cv_r = self.via_r;
                self.cv_hk = 0;
                self.cv_cost = 1.0;
                self.cv_offs = vec![(0, 0)];
            }
        }
    }

    /// The hole cells of the via in force for layer changes at the cells `vias`.
    fn vholes(&self, vias: &[usize]) -> Vec<usize> {
        let nx = self.nx as i32;
        vias.iter().flat_map(|&c| self.cv_offs.iter().map(move |&(i, j)| (c as i32 + j * nx + i) as usize)).collect()
    }

    /// Add (+1) or remove (-1) one net's copper in the hard or soft maps. All shapes passed together count once.
    /// Add (+1) or remove (-1) copper that needs clearance `c` (its net's) in the occupancy maps. Between two
    /// nets the larger clearance counts, as in KiCad.
    fn stamp(&mut self, shapes: &[Shape], delta: i32, hard: bool, c: f64) {
        self.sid += 1;
        let id = self.sid;
        let (g, nx) = (self.g, self.nx);
        for ri in 0..self.radii.len() {
            let d = c.max(self.rcl[ri]) + self.radii[ri] + self.margin;
            for s in shapes {
                let (x0, y0, x1, y1) = s.bbox();
                let win = self.window(x0 - d, y0 - d, x1 + d, y1 + d);
                for l in 0..self.nl {
                    if s.lm() & (1 << l) == 0 {
                        continue;
                    }
                    for &(j, i) in &win {
                        let c = j * nx + i;
                        if self.mark[ri][l][c] == id {
                            continue;
                        }
                        if s.dist(i as f64 * g, j as f64 * g) < d {
                            self.mark[ri][l][c] = id;
                            let a = if hard { &mut self.hard[ri][l][c] } else { &mut self.soft[ri][l][c] };
                            let v = *a as i32 + delta;
                            debug_assert!(v >= 0);
                            *a = v.max(0) as u16;
                        }
                    }
                }
            }
        }
    }

    fn pad_targets(&self, k: usize) -> (Vec<u32>, (i32, i32, i32, i32)) {
        let pd = &self.pads[k];
        let p = &pd.poly;
        let s = 0.3 * (p.x1 - p.x0).min(p.y1 - p.y0);
        let mut cells = vec![];
        for (j, i) in self.window(p.x0, p.y0, p.x1, p.y1) {
            let (x, y) = (i as f64 * self.g, j as f64 * self.g);
            if p.contains(x, y) && p.edge_dist(x, y) >= s {
                cells.push(j * self.nx + i);
            }
        }
        if cells.is_empty() {
            let i = ((pd.x / self.g).round().max(0.0) as usize).min(self.nx - 1);
            let j = ((pd.y / self.g).round().max(0.0) as usize).min(self.ny - 1);
            cells.push(j * self.nx + i);
        }
        let mut b = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for &c in &cells {
            let (i, j) = ((c % self.nx) as i32, (c / self.nx) as i32);
            b = (b.0.min(i), b.1.min(j), b.2.max(i), b.3.max(j));
        }
        let mut t = vec![];
        for &l in &self.rl {
            if pd.lm & (1 << l) != 0 {
                for &c in &cells {
                    t.push((l * self.n2 + c) as u32);
                }
            }
        }
        (t, b)
    }

    /// probe radius for net-radius `ri` at cell c: the neck radius inside the current net's neck zone
    #[inline]
    fn eri(&self, ri: usize, c: usize) -> usize {
        match self.cur_neck {
            Some(rn) if self.nz[c] == self.nzep => rn,
            _ => ri,
        }
    }
    #[inline]
    fn inz(&self, c: usize) -> bool {
        self.cur_neck.is_some() && self.nz[c] == self.nzep
    }
    /// Select whose neck zone applies (None: no narrowing).
    fn set_neck(&mut self, n: Option<usize>) {
        self.set_via(n, true);
        self.gdep += 1;
        if let Some(n) = n {
            for k in 0..self.nets[n].guide.len() {
                let v = self.nets[n].guide[k] as usize;
                self.gd[v] = self.gdep;
            }
        }
        self.nzep += 1;
        self.cur_neck = None;
        if let (Some(n), Some(rn)) = (n, n.and_then(|n| self.nets[n].nri)) {
            if !self.nets[n].zone.is_empty() {
                for k in 0..self.nets[n].zone.len() {
                    let c = self.nets[n].zone[k] as usize;
                    self.nz[c] = self.nzep;
                }
                self.cur_neck = Some(rn);
            }
        }
    }

    #[inline]
    fn passable(&self, m: usize, ri: usize, field: bool, hard_only: bool) -> bool {
        if self.forced[m] == self.fep {
            return true;
        }
        let (l, c) = (m / self.n2, m % self.n2);
        let ri = self.eri(ri, c);
        !self.block[ri][l][c]
            && self.hard[ri][l][c] == 0
            && (field || !self.isob[ri][c])
            && (!hard_only || self.soft[ri][l][c] == 0)
    }
    #[inline]
    fn via_ok(&self, c: usize, field: bool, hard_only: bool) -> bool {
        // the via in force (set_via): its disc clear on every layer, and every hole of the group clear of other
        // holes and off the pads. The disc keeps clear of the board edge, so the hole cells are on the board.
        let v = self.cv_ri;
        let (nx, ny) = (self.nx as i32, self.ny as i32);
        let (ci, cj) = ((c % self.nx) as i32, (c / self.nx) as i32);
        (field || !self.isob[v][c])
            && (0..self.nl).all(|l| !self.block[v][l][c] && self.hard[v][l][c] == 0 && (!hard_only || self.soft[v][l][c] == 0))
            && self.cv_offs.iter().all(|&(i, j)| {
                let (hi, hj) = (ci + i, cj + j);
                if hi < 0 || hj < 0 || hi >= nx || hj >= ny {
                    return false;
                }
                let h = (hj * nx + hi) as usize;
                self.holes[self.cv_hk][h] == 0 && (0..self.nl).all(|l| !self.padnear[l][h])
            })
    }

    fn set_forced(&mut self, pads: &[usize]) {
        self.fep += 1;
        for &k in pads {
            for t in 0..self.pads[k].targets.len() {
                let n = self.pads[k].targets[t] as usize;
                self.forced[n] = self.fep;
            }
        }
    }

    // ---------------------------------------------------------------- search
    #[allow(clippy::too_many_arguments)]
    fn search(
        &mut self,
        ri: usize,
        field: bool,
        src: &[u32],
        tgt: &HashMap<u32, usize>,
        tbox: &[(i32, i32, i32, i32)],
        pf: f32,
        hard_only: bool,
        use_hist: bool,
        allow_via: bool,
        max_exp: usize,
    ) -> Result<Vec<u32>, Fail> {
        self.ep += 1;
        let ep = self.ep;
        let (nx, ny, n2) = (self.nx as i32, self.ny as i32, self.n2);
        let hw = self.p.hweight;
        let h = |c: usize| -> f32 {
            let (i, j) = ((c % nx as usize) as i32, (c / nx as usize) as i32);
            let mut best = f32::MAX;
            for b in tbox {
                let dx = (b.0 - i).max(i - b.2).max(0) as f32;
                let dy = (b.1 - j).max(j - b.3).max(0) as f32;
                let o = dx.max(dy) + (SQ2 - 1.0) * dx.min(dy);
                if o < best {
                    best = o;
                }
            }
            best * hw
        };
        let rl = self.rl.clone();
        let mut heap = BinaryHeap::new();
        for &s in src {
            let s = s as usize;
            self.seen[s] = ep;
            self.gc[s] = 0.0;
            self.came[s] = u32::MAX;
            heap.push(Item { f: h(s % n2), g: 0.0, n: s as u32, d: -1 });
        }
        let mut exp = 0usize;
        while let Some(it) = heap.pop() {
            let n = it.n as usize;
            if it.g > self.gc[n] {
                continue;
            }
            if tgt.contains_key(&it.n) {
                let mut path = vec![it.n];
                let mut k = n;
                while self.came[k] != u32::MAX {
                    k = self.came[k] as usize;
                    path.push(k as u32);
                }
                path.reverse();
                return Ok(path);
            }
            exp += 1;
            if exp > max_exp {
                return Err(Fail::Budget);
            }
            let (l, c) = (n / n2, n % n2);
            let (i, j) = ((c % nx as usize) as i32, (c / nx as usize) as i32);
            for (k, &(di, dj)) in DIRS.iter().enumerate() {
                let (ni, nj) = (i + di, j + dj);
                if ni < 0 || nj < 0 || ni >= nx || nj >= ny {
                    continue;
                }
                let m = l * n2 + (nj * nx + ni) as usize;
                if !self.passable(m, ri, field, hard_only) {
                    continue;
                }
                if k >= 4 {
                    let a = l * n2 + (j * nx + ni) as usize;
                    let b = l * n2 + (nj * nx + i) as usize;
                    if !self.passable(a, ri, field, hard_only) && !self.passable(b, ri, field, hard_only) {
                        continue;
                    }
                }
                let mc = m % n2;
                let occ = if self.forced[m] == self.fep { 0 } else { self.soft[self.eri(ri, mc)][l][mc] };
                let step = (if k < 4 { 1.0 } else { SQ2 }) * if self.gd[m] == self.gdep { self.p.guide_f } else { 1.0 };
                let hist = if use_hist { self.hist[m] } else { 0.0 };
                let turn = if it.d >= 0 && it.d as usize != k { self.turn } else { 0.0 };
                let ng = it.g + (step + hist) * (1.0 + pf * occ as f32) + turn;
                if self.seen[m] != ep || ng < self.gc[m] {
                    self.seen[m] = ep;
                    self.gc[m] = ng;
                    self.came[m] = n as u32;
                    heap.push(Item { f: ng + h(mc), g: ng, n: m as u32, d: k as i8 });
                }
            }
            if allow_via && self.via_ok(c, field, hard_only) {
                let occ: f32 = rl.iter().map(|&q| self.soft[self.cv_ri][q][c] as f32).sum();
                for &l2 in &rl {
                    if l2 == l {
                        continue;
                    }
                    let m = l2 * n2 + c;
                    if !self.passable(m, ri, field, hard_only) {
                        continue;
                    }
                    let hist = if use_hist { self.histv[c] } else { 0.0 };
                    let gf = if self.gd[m] == self.gdep && self.gd[n] == self.gdep { self.p.guide_f } else { 1.0 };
                    let ng = it.g + (self.via_cost * self.cv_cost * gf + hist) * (1.0 + pf * occ);
                    if self.seen[m] != ep || ng < self.gc[m] {
                        self.seen[m] = ep;
                        self.gc[m] = ng;
                        self.came[m] = n as u32;
                        heap.push(Item { f: ng + h(c), g: ng, n: m as u32, d: -1 });
                    }
                }
            }
        }
        Err(Fail::Blocked)
    }

    /// Route net `n` as a tree; each step joins whichever remaining pad is cheapest to reach.
    /// The net's own soft copper must already be lifted. Sets `paths`. gnd_mode: stop quietly at the
    /// first pad that cannot be reached and keep what was routed.
    fn route_net(&mut self, n: usize, pf: f32, hard_only: bool, use_hist: bool, gnd_mode: bool) -> Result<(), Fail> {
        let pads = self.nets[n].pads.clone();
        let (ri, field) = (self.nets[n].ri, self.nets[n].field);
        self.nets[n].paths.clear();
        if pads.len() < 2 {
            return Ok(());
        }
        let hs = std::mem::take(&mut self.nets[n].hard);
        self.stamp(&hs, -1, true, self.nets[n].clr);
        self.set_forced(&pads);
        self.set_neck(Some(n));
        let (cx, cy) = (
            pads.iter().map(|&k| self.pads[k].x).sum::<f64>() / pads.len() as f64,
            pads.iter().map(|&k| self.pads[k].y).sum::<f64>() / pads.len() as f64,
        );
        let mut rest: Vec<usize> = pads.clone();
        rest.sort_by(|&a, &b| {
            let da = (self.pads[a].x - cx).powi(2) + (self.pads[a].y - cy).powi(2);
            let db = (self.pads[b].x - cx).powi(2) + (self.pads[b].y - cy).powi(2);
            da.total_cmp(&db).then(a.cmp(&b))
        });
        let first = rest.remove(0);
        let mut tree: Vec<u32> = self.pads[first].targets.clone();
        let mut intree: HashSet<u32> = tree.iter().cloned().collect();
        let mut paths = vec![];
        let mut res = Ok(());
        let mut tmp_vias: Vec<usize> = vec![];
        while !rest.is_empty() {
            let mut tgt = HashMap::new();
            let mut tbox = vec![];
            for &k in &rest {
                for &t in &self.pads[k].targets {
                    tgt.insert(t, k);
                }
                tbox.push(self.pads[k].tbox);
            }
            let mut src = tree.clone();
            src.sort_unstable();
            match self.search(ri, field, &src, &tgt, &tbox, pf, hard_only, use_hist, true, self.p.max_exp) {
                Ok(path) => {
                    let k = tgt[path.last().unwrap()];
                    rest.retain(|&q| q != k);
                    for &v in path.iter().chain(self.pads[k].targets.iter()) {
                        if intree.insert(v) {
                            tree.push(v);
                        }
                    }
                    let nv: Vec<usize> = (1..path.len())
                        .filter(|&q| path[q - 1] as usize / self.n2 != path[q] as usize / self.n2)
                        .map(|q| path[q] as usize % self.n2)
                        .collect();
                    let nv = self.vholes(&nv);
                    self.hole_stamp(&nv, 1, self.cv_hk);
                    tmp_vias.extend(nv);
                    paths.push(path);
                }
                Err(_) if gnd_mode && !rest.is_empty() => {
                    // nothing left is reachable from what is built: grow a separate piece from the next pad
                    // (the pours join the pieces)
                    let k = rest.remove(0);
                    for &v in &self.pads[k].targets {
                        if intree.insert(v) {
                            tree.push(v);
                        }
                    }
                }
                Err(e) => {
                    if !gnd_mode {
                        if matches!(e, Fail::Blocked) && pf > 0.0 {
                            let left: Vec<String> = rest.iter().map(|&k| format!("{} at ({:.1},{:.1})", self.pads[k].rf, self.pads[k].x, self.pads[k].y)).collect();
                            println!("  {}: walled in by fixed copper, cannot reach {}", self.nets[n].name, left.join(", "));
                            for &k in &rest {
                                self.walled.push((self.pads[k].x, self.pads[k].y));
                            }
                            if paths.is_empty() {
                                // nothing joined yet: the walled-in pad may just as well be the one we started from
                                self.walled.push((self.pads[first].x, self.pads[first].y));
                            }
                        }
                        res = Err(e);
                        paths.clear();
                    }
                    break;
                }
            }
        }
        self.hole_stamp(&tmp_vias, -1, self.cv_hk);
        self.stamp(&hs, 1, true, self.nets[n].clr);
        self.nets[n].hard = hs;
        self.nets[n].paths = paths;
        res
    }

    // ---------------------------------------------------------------- copper of a routed net
    /// Split a path into same-layer runs of corner cells, and the cells where it changes layer.
    /// Corner cells are kept, and so is any cell in `keep` (where another branch joins), so that every
    /// join lands on a segment end.
    fn runs(&self, path: &[u32], keep: &HashSet<u32>) -> (Vec<(usize, Vec<usize>)>, Vec<usize>) {
        let n2 = self.n2;
        let mut runs: Vec<(usize, Vec<usize>)> = vec![];
        let mut vias = vec![];
        let mut cur: Vec<usize> = vec![];
        let mut cl = path[0] as usize / n2;
        for (k, &v) in path.iter().enumerate() {
            let (l, c) = (v as usize / n2, v as usize % n2);
            if k > 0 && l != cl {
                runs.push((cl, std::mem::take(&mut cur)));
                vias.push(c);
                cl = l;
            }
            cur.push(c);
        }
        runs.push((cl, cur));
        let nx = self.nx as i64;
        let out = runs
            .into_iter()
            .map(|(l, cells): (usize, Vec<usize>)| {
                let mut pts = vec![cells[0]];
                for k in 1..cells.len().saturating_sub(1) {
                    let (a, b, c) = (cells[k - 1] as i64, cells[k] as i64, cells[k + 1] as i64);
                    let d1 = (b % nx - a % nx, b / nx - a / nx);
                    let d2 = (c % nx - b % nx, c / nx - b / nx);
                    let z = self.inz(cells[k]);
                    if d1 != d2 || keep.contains(&((l * self.n2 + cells[k]) as u32)) || z != self.inz(cells[k - 1]) || z != self.inz(cells[k + 1]) {
                        pts.push(cells[k]);
                    }
                }
                if cells.len() > 1 {
                    pts.push(*cells.last().unwrap());
                }
                (l, pts)
            })
            .collect();
        (out, vias)
    }

    /// Path ends: where branches of a tree join each other or a pad.
    fn joins(paths: &[Vec<u32>]) -> HashSet<u32> {
        let mut j = HashSet::new();
        for p in paths {
            j.insert(p[0]);
            j.insert(*p.last().unwrap());
        }
        j
    }

    /// Track pieces of constant width (layer, width, corner cells) and via cells, for the net whose neck
    /// zone is selected. A segment touching the zone is drawn at the neck width.
    fn segs(&self, paths: &[Vec<u32>], w: f64) -> (Vec<(usize, f64, Vec<usize>)>, Vec<usize>) {
        let keep = Self::joins(paths);
        let mut out = vec![];
        let mut vias = vec![];
        for p in paths {
            let (runs, vs) = self.runs(p, &keep);
            vias.extend(vs);
            for (l, pts) in runs {
                if pts.len() == 1 {
                    out.push((l, if self.inz(pts[0]) { self.neck_w } else { w }, pts));
                    continue;
                }
                let mut cur: Vec<usize> = vec![pts[0]];
                let mut cw = -1.0;
                for k in 1..pts.len() {
                    let sw = if self.inz(pts[k - 1]) || self.inz(pts[k]) { self.neck_w } else { w };
                    if cw >= 0.0 && sw != cw {
                        out.push((l, cw, std::mem::replace(&mut cur, vec![pts[k - 1]])));
                    }
                    cw = sw;
                    cur.push(pts[k]);
                }
                out.push((l, cw, cur));
            }
        }
        (out, vias)
    }

    fn path_shapes(&self, paths: &[Vec<u32>], w: f64) -> Vec<Shape> {
        let mut s = vec![];
        let (pieces, vias) = self.segs(paths, w);
        for (l, sw, pts) in pieces {
            let lm = 1u8 << l;
            if pts.len() == 1 {
                let (x, y) = self.xy(pts[0]);
                s.push(Shape::Cap { ax: x, ay: y, bx: x, by: y, r: sw / 2.0, lm });
            }
            for k in 1..pts.len() {
                let ((ax, ay), (bx, by)) = (self.xy(pts[k - 1]), self.xy(pts[k]));
                s.push(Shape::Cap { ax, ay, bx, by, r: sw / 2.0, lm });
            }
        }
        for c in vias {
            let (x, y) = self.xy(c);
            s.push(Shape::Cap { ax: x, ay: y, bx: x, by: y, r: self.cv_r, lm: self.allm });
        }
        s
    }

    /// After routing: give back full width wherever it fits (own copper lifted, everything else fixed).
    fn widen_net(&mut self, n: usize) {
        if self.nets[n].zone.is_empty() || self.nets[n].paths.is_empty() {
            return;
        }
        self.lift(n);
        let hs = std::mem::take(&mut self.nets[n].hard);
        self.stamp(&hs, -1, true, self.nets[n].clr);
        let (ri, field, n2) = (self.nets[n].ri, self.nets[n].field, self.n2);
        let mut stay: HashSet<u32> = HashSet::new();
        let mut seen: HashSet<u32> = HashSet::new();
        for p in &self.nets[n].paths {
            for &v in p {
                let (l, c) = (v as usize / n2, v as usize % n2);
                seen.insert(c as u32);
                let ok = !self.block[ri][l][c] && self.hard[ri][l][c] == 0 && self.soft[ri][l][c] == 0 && (field || !self.isob[ri][c]);
                if !ok {
                    stay.insert(c as u32);
                }
            }
        }
        self.stamp(&hs, 1, true, self.nets[n].clr);
        self.nets[n].hard = hs;
        let before = self.nets[n].zone.len();
        self.nets[n].zone.retain(|c| !seen.contains(c) || stay.contains(c));
        let _ = before;
        self.set_neck(Some(n));
        self.place(n);
    }

    fn lift(&mut self, n: usize) {
        let s = std::mem::take(&mut self.nets[n].soft);
        self.stamp(&s, -1, false, self.nets[n].clr);
        let vh = std::mem::take(&mut self.nets[n].vh);
        self.hole_stamp(&vh, -1, self.nets[n].hk);
    }
    fn place(&mut self, n: usize) {
        self.set_neck(Some(n));
        let s = self.path_shapes(&self.nets[n].paths, self.nets[n].w);
        self.stamp(&s, 1, false, self.nets[n].clr);
        self.nets[n].soft = s;
        let (_, vh) = self.segs(&self.nets[n].paths, self.nets[n].w);
        let vh = self.vholes(&vh);
        self.hole_stamp(&vh, 1, self.nets[n].hk);
        self.nets[n].vh = vh;
    }

    /// Cells of net n that sit in another net's clearance (own pad interiors excluded). Optionally add history.
    fn conflicts(&mut self, n: usize, add_hist: bool) -> usize {
        if self.nets[n].failed && !self.nets[n].blocked {
            return 1000;
        }
        let pads = self.nets[n].pads.clone();
        self.set_forced(&pads);
        self.set_neck(Some(n));
        let (ri, n2, v) = (self.nets[n].ri, self.n2, self.nets[n].vri);
        let mut cnt = 0;
        let hs = std::mem::take(&mut self.nets[n].hard); // own pads and fixed copper are not a conflict
        self.stamp(&hs, -1, true, self.nets[n].clr);
        let paths = std::mem::take(&mut self.nets[n].paths);
        for (pi, p) in paths.iter().enumerate() {
            for (k, &node) in p.iter().enumerate() {
                let m = node as usize;
                let (l, c) = (m / n2, m % n2);
                if k > 0 && (p[k - 1] as usize) / n2 != l {
                    if self.rl.iter().any(|&q| self.soft[v][q][c] > 1 || self.hard[v][q][c] > 0) {
                        cnt += 1;
                        self.fc.get_or_insert((pi, k));
                        if add_hist {
                            self.histv[c] += self.p.hf;
                        }
                    }
                }
                if self.forced[m] == self.fep {
                    continue;
                }
                let re = self.eri(ri, c);
                if self.soft[re][l][c] > 1 || self.hard[re][l][c] > 0 {
                    cnt += 1;
                    self.fc.get_or_insert((pi, k));
                    if self.where_.len() < 4 {
                        let (x, y) = self.xy(c);
                        let ln = if l == 0 { "F".to_string() } else if l == self.nl - 1 { "B".to_string() } else { format!("In{l}") };
                        self.where_.push(format!("{ln}({x:.1},{y:.1})"));
                    }
                    if add_hist {
                        self.hist[m] += self.p.hf;
                    }
                }
            }
        }
        self.nets[n].paths = paths;
        self.stamp(&hs, 1, true, self.nets[n].clr);
        self.nets[n].hard = hs;
        cnt
    }

    fn cost(&self, n: usize) -> f64 {
        let mut c = 0.0;
        let nx = self.nx;
        for p in &self.nets[n].paths {
            for k in 1..p.len() {
                let (a, b) = (p[k - 1] as usize, p[k] as usize);
                if a / self.n2 != b / self.n2 {
                    c += self.via_cost as f64;
                } else {
                    let (a, b) = (a % self.n2, b % self.n2);
                    c += if a % nx != b % nx && a / nx != b / nx { 2f64.sqrt() } else { 1.0 };
                }
            }
        }
        c
    }

    fn reroute(&mut self, n: usize, pf: f32) {
        if self.nets[n].blocked {
            return;
        }
        self.lift(n);
        match self.route_net(n, pf, false, true, false) {
            Ok(()) => self.nets[n].failed = false,
            Err(Fail::Blocked) => {
                self.nets[n].failed = true;
                self.nets[n].blocked = true;
            }
            Err(Fail::Budget) => self.nets[n].failed = true,
        }
        self.place(n);
    }

    // ---------------------------------------------------------------- ground
    /// The pours join each ground pad with thermal spokes, and KiCad wants at least two per pad and layer.
    /// For every ground pad, keep the two most open of its four spoke directions free of other nets.
    /// With `plane` set: the through-hole pads of a plane net, on that plane layer only.
    fn reserve_all_spokes(&mut self) {
        if !self.p.spokes {
            return;
        }
        self.reserve_near(None);
    }

    /// Reserve spokes for every ground and plane pad, or only those within 3 mm of the given points.
    fn reserve_near(&mut self, near: Option<&[(f64, f64)]>) {
        if let Some(gn) = self.netidx.get("GND").copied() {
            self.reserve_spokes(gn, None, near);
        }
        for n in 0..self.nets.len() {
            if let Some(pl) = self.nets[n].plane {
                if self.nets[n].name != "GND" {
                    self.reserve_spokes(n, Some(pl), near);
                }
            }
        }
    }

    /// Take the spoke reservations of pads within 3 mm of the given points out of the hard copper
    /// (the ground tree must be lifted first, as it sits after them).
    fn lift_spokes(&mut self, near: &[(f64, f64)]) {
        assert!(self.gt.is_none());
        let close = |x: f64, y: f64| near.iter().any(|&(a, b)| (a - x).powi(2) + (b - y).powi(2) < 9.0);
        let nets: HashSet<usize> = self.spk.iter().filter(|e| close(e.2, e.3)).map(|e| e.0).collect();
        for n in nets {
            let drop: HashSet<usize> = self.spk.iter().filter(|e| e.0 == n && close(e.2, e.3)).map(|e| e.1).collect();
            let hs = std::mem::take(&mut self.nets[n].hard);
            self.stamp(&hs, -1, true, self.nets[n].clr);
            let hs: Vec<Shape> = hs.into_iter().enumerate().filter(|(i, _)| !drop.contains(i)).map(|(_, s)| s).collect();
            self.stamp(&hs, 1, true, self.nets[n].clr);
            self.nets[n].hard = hs;
            for e in self.spk.iter_mut().filter(|e| e.0 == n) {
                e.1 -= drop.iter().filter(|&&d| d < e.1).count();
            }
            self.spk.retain(|e| !(e.0 == n && close(e.2, e.3)));
        }
    }

    fn reserve_spokes(&mut self, gn: usize, plane: Option<usize>, near: Option<&[(f64, f64)]>) {
        const L: f64 = 0.75; // thermal gap 0.3 + a little pour beyond it
        const HW: f64 = 0.25; // half the 0.4 mm spoke, plus a little
        let hs = std::mem::take(&mut self.nets[gn].hard);
        self.stamp(&hs, -1, true, self.nets[gn].clr);
        let r0 = self.radii.iter().enumerate().min_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
        let mut add = vec![];
        for k in self.nets[gn].pads.clone() {
            let (p, mut lm) = (self.pads[k].poly.clone(), self.pads[k].lm);
            let (px, py) = (self.pads[k].x, self.pads[k].y);
            if let Some(pts) = near {
                if !pts.iter().any(|&(a, b)| (a - px).powi(2) + (b - py).powi(2) < 9.0) {
                    continue;
                }
            }
            if let Some(pl) = plane {
                if !self.pads[k].tht {
                    continue;
                }
                lm = 1 << pl;
            }
            let (cx, cy) = ((p.x0 + p.x1) / 2.0, (p.y0 + p.y1) / 2.0);
            let rects = [
                (p.x1 - 0.05, cy - HW, p.x1 + L, cy + HW),
                (p.x0 - L, cy - HW, p.x0 + 0.05, cy + HW),
                (cx - HW, p.y1 - 0.05, cx + HW, p.y1 + L),
                (cx - HW, p.y0 - L, cx + HW, p.y0 + 0.05),
            ];
            let mut score: Vec<(usize, usize)> = rects
                .iter()
                .enumerate()
                .map(|(d, &(x0, y0, x1, y1))| {
                    let mut bad = 0;
                    for (j, i) in self.window(x0, y0, x1, y1) {
                        let c = j * self.nx + i;
                        for l in 0..self.nl {
                            if lm & (1 << l) != 0 && (self.block[r0][l][c] || self.hard[r0][l][c] > 0 || self.soft[r0][l][c] > 0) {
                                bad += 1;
                            }
                        }
                    }
                    (bad, d)
                })
                .collect();
            score.sort();
            // a direction already within clearance of another net's pad cannot carry a spoke; reserving it
            // would only wall that pad in
            for &(_, d) in score.iter().filter(|&&(bad, _)| bad == 0).take(2) {
                let (x0, y0, x1, y1) = rects[d];
                add.push((px, py, Shape::Pg { p: Poly::new(vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)]), lm }));
            }
        }
        let n = add.len();
        let mut hs = hs;
        for (px, py, sh) in add {
            self.spk.push((gn, hs.len(), px, py));
            hs.push(sh);
        }
        self.stamp(&hs, 1, true, self.nets[gn].clr);
        self.nets[gn].hard = hs;
        println!("{}: {n} thermal spoke paths kept clear", self.nets[gn].name);
    }

    /// A short track and via beside every SMD pad of net gn (ground, or a net with its own plane), fixed.
    fn fanout(&mut self, gn: usize) {
        let (ri, w, field) = (self.nets[gn].ri, self.nets[gn].w, self.nets[gn].field);
        let is_plane = self.nets[gn].plane.is_some();
        let hs = std::mem::take(&mut self.nets[gn].hard);
        self.stamp(&hs, -1, true, self.nets[gn].clr);
        // narrow beside fine-pitch pads, as signal tracks are: a full-width supply track cannot leave a pad that
        // sits off the grid between two neighbours (seen: 39 of 43 pads without a fan-out via were such pads)
        self.set_neck(if self.p.fan_neck { Some(gn) } else { None });
        self.set_via(Some(gn), false); // each pad's own via: one, of the net's size
        let mut paths = vec![];
        let mut missed = 0;
        for k in self.nets[gn].pads.clone() {
            let (tht, jsock) = (self.pads[k].tht, self.pads[k].rf == "J1" || self.pads[k].rf == "J2");
            if tht && (!jsock || is_plane) {
                continue; // through-hole pad: already on every layer
            }
            self.set_forced(&[k]);
            let l = if self.pads[k].lm & 1 != 0 { 0 } else { self.nl - 1 };
            let lo = if l == 0 { self.nl - 1 } else { 0 };
            let src: Vec<u32> = self.pads[k].targets.iter().cloned().filter(|&t| t as usize / self.n2 == l).collect();
            let (px, py) = (self.pads[k].x, self.pads[k].y);
            let mut tgt = HashMap::new();
            let mut b = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
            for (j, i) in self.window(px - 2.5, py - 2.5, px + 2.5, py + 2.5) {
                let c = j * self.nx + i;
                let (x, y) = self.xy(c);
                let d = ((x - px).powi(2) + (y - py).powi(2)).sqrt();
                let m = l * self.n2 + c;
                if d > 2.5 || self.forced[m] == self.fep || (tht && d <= 1.6) {
                    continue;
                }
                if self.via_ok(c, field, true) && self.passable(m, ri, field, true) && self.passable(lo * self.n2 + c, ri, field, true) {
                    tgt.insert(m as u32, 0);
                    b = (b.0.min(i as i32), b.1.min(j as i32), b.2.max(i as i32), b.3.max(j as i32));
                }
            }
            if tgt.is_empty() {
                missed += 1;
                println!("  {}: no fan-out via for the pad of {} at {:.2}, {:.2}: no free via spot within 2.5 mm", self.nets[gn].name, self.pads[k].rf, px, py);
                continue;
            }
            let nt = tgt.len();
            match self.search(ri, field, &src, &tgt, &[b], 0.0, true, false, false, 20000) {
                Ok(mut path) => {
                    let c = *path.last().unwrap() as usize % self.n2;
                    path.push((lo * self.n2 + c) as u32);
                    self.hole_stamp(&[c], 1, self.nets[gn].hk);
                    paths.push(path);
                }
                Err(_) => {
                    missed += 1;
                    println!("  {}: no fan-out via for the pad of {} at {:.2}, {:.2}: {} free via spot(s) within 2.5 mm, none can be reached from the pad", self.nets[gn].name, self.pads[k].rf, px, py, nt);
                }
            }
        }
        // Give the stubs their full width back wherever it fits, as `widen_net` does for routed tracks: a stub
        // may narrow beside a fine-pitch pad, but the rest of it, and every stub of a pad with room round it,
        // is drawn at the net's own width. A cell leaves the neck zone when a full-width track fits there (own
        // copper is lifted here, everything else is as it will stay). Before 2026-12-12 stubs stayed narrow for
        // their whole length: a 0.6 mm supply class got 0.15 mm stubs at every pad.
        if self.cur_neck.is_some() && !self.nets[gn].zone.is_empty() {
            let n2 = self.n2;
            let (mut seen, mut stay): (HashSet<u32>, HashSet<u32>) = (HashSet::new(), HashSet::new());
            for p in &paths {
                for &v in p {
                    let (l, c) = (v as usize / n2, v as usize % n2);
                    seen.insert(c as u32);
                    let ok = !self.block[ri][l][c] && self.hard[ri][l][c] == 0 && self.soft[ri][l][c] == 0 && (field || !self.isob[ri][c]);
                    if !ok {
                        stay.insert(c as u32);
                    }
                }
            }
            self.nets[gn].zone.retain(|c| !seen.contains(c) || stay.contains(c));
            self.set_neck(Some(gn));
            self.set_via(Some(gn), false);
        }
        let mut hs = hs;
        hs.extend(self.path_shapes(&paths, w));
        self.stamp(&hs, 1, true, self.nets[gn].clr);
        self.nets[gn].hard = hs;
        println!("{}: {} fan-out vias, {} pads without a spot", self.nets[gn].name, paths.len(), missed);
        if is_plane && missed > 0 {
            // a pad of a plane net with no via has no connection at all: report the net as failed
            self.nets[gn].failed = true;
        }
        self.nets[gn].fan = paths;
    }

    /// Ground tracks to every ground pad. First only through free space; if some pads cannot be reached
    /// that way, again with signal tracks passable at a price (those signals are re-negotiated after).
    /// The ground tracks are then fixed. Returns true if signals were crossed.
    fn gnd_tree(&mut self, gn: usize, allow_push: bool) -> bool {
        let need = self.nets[gn].pads.len().saturating_sub(1);
        let _ = self.route_net(gn, 0.0, true, false, true);
        let mut got = self.nets[gn].paths.len();
        let mut crossed = false;
        print!("ground tracks: {got} of {need} pads through free space");
        if got < need && allow_push {
            let _ = self.route_net(gn, self.p.gnd_pf, false, false, true);
            got = self.nets[gn].paths.len();
            crossed = true;
            print!("; {got} of {need} when allowed to push through signal tracks");
        }
        println!();
        self.gnd_commit(gn);
        self.stats.retain(|(k, _)| k != "gnd_pads_reached" && k != "gnd_pads");
        self.stats.push(("gnd_pads_reached".into(), format!("{got}")));
        self.stats.push(("gnd_pads".into(), format!("{need}")));
        crossed
    }

    /// Fix the ground tree's tracks (nets[gn].paths) as hard copper.
    fn gnd_commit(&mut self, gn: usize) {
        let w = self.nets[gn].w;
        self.set_neck(Some(gn));
        let tree = self.path_shapes(&self.nets[gn].paths, w);
        let (_, tv) = self.segs(&self.nets[gn].paths, w);
        let tv = self.vholes(&tv);
        self.hole_stamp(&tv, 1, self.nets[gn].hk);
        let hs = std::mem::take(&mut self.nets[gn].hard);
        self.stamp(&hs, -1, true, self.nets[gn].clr);
        let mut hs = hs;
        let at = hs.len();
        hs.extend(tree);
        self.stamp(&hs, 1, true, self.nets[gn].clr);
        self.nets[gn].hard = hs;
        self.gt = Some((at, tv));
    }

    /// Take the ground tree's tracks out again (pads, fan-out vias and spoke paths stay). Returns its paths.
    fn gnd_lift(&mut self, gn: usize) -> Vec<Vec<u32>> {
        let Some((at, tv)) = self.gt.take() else { return vec![] };
        self.hole_stamp(&tv, -1, self.nets[gn].hk);
        let hs = std::mem::take(&mut self.nets[gn].hard);
        self.stamp(&hs, -1, true, self.nets[gn].clr);
        let mut hs = hs;
        hs.truncate(at);
        self.stamp(&hs, 1, true, self.nets[gn].clr);
        self.nets[gn].hard = hs;
        std::mem::take(&mut self.nets[gn].paths)
    }

    fn gnd_finish(&mut self, gn: usize) {
        // stitching vias on a 6 mm grid, away from the opto field side and other ground vias
        let hs = std::mem::take(&mut self.nets[gn].hard);
        self.stamp(&hs, -1, true, self.nets[gn].clr);
        self.set_via(Some(gn), false); // stitching vias: single vias of the ground net's size
        let mut gv: Vec<(f64, f64)> = vec![];
        let none = HashSet::new();
        for p in self.nets[gn].fan.iter().chain(self.nets[gn].paths.iter()) {
            let (_, vias) = self.runs(p, &none);
            gv.extend(vias.into_iter().map(|c| self.xy(c)));
        }
        let iso = self.iso;
        let mut y = 3.0;
        while y < self.h - 2.9 {
            let mut x = 3.0;
            while x < self.w - 2.9 {
                let inside = iso.0 - 1.0 <= x && x <= iso.2 + 1.0 && iso.1 - 1.0 <= y && y <= iso.3 + 1.0;
                let c = (y / self.g).round() as usize * self.nx + (x / self.g).round() as usize;
                let (cx, cy) = self.xy(c);
                if !inside && self.via_ok(c, false, true) && gv.iter().all(|&(a, b)| (a - cx).powi(2) + (b - cy).powi(2) > 1.2 * 1.2) {
                    self.stitch.push(c as u32);
                    self.hole_stamp(&[c], 1, self.nets[gn].hk);
                    gv.push((cx, cy));
                }
                x += 6.0;
            }
            y += 6.0;
        }
        let mut hs = hs;
        for &c in &self.stitch {
            let (x, y) = self.xy(c as usize);
            hs.push(Shape::Cap { ax: x, ay: y, bx: x, by: y, r: self.nets[gn].via_r, lm: self.allm });
        }
        self.stamp(&hs, 1, true, self.nets[gn].clr);
        self.nets[gn].hard = hs;
        println!("ground: {} stitching vias", self.stitch.len());
    }

    // ---------------------------------------------------------------- pull-tight
    /// Cells of the shortest 45-degree path from a to b with one bend (two variants), if every cell is clear.
    fn shortcut(&self, l: usize, a: usize, b: usize, ri: usize, field: bool) -> Option<Vec<usize>> {
        let nx = self.nx as i64;
        let (ai, aj, bi, bj) = ((a % self.nx) as i64, (a / self.nx) as i64, (b % self.nx) as i64, (b / self.nx) as i64);
        let (dx, dy) = (bi - ai, bj - aj);
        let (sx, sy) = (dx.signum(), dy.signum());
        let nd = dx.abs().min(dy.abs());
        let ns = dx.abs().max(dy.abs()) - nd;
        let (ox, oy) = if dx.abs() > dy.abs() { (sx, 0) } else { (0, sy) };
        for variant in 0..2 {
            let mut cells = vec![a];
            let (mut i, mut j) = (ai, aj);
            let mut ok = true;
            let steps: Vec<(i64, i64)> = if variant == 0 {
                std::iter::repeat((sx, sy)).take(nd as usize).chain(std::iter::repeat((ox, oy)).take(ns as usize)).collect()
            } else {
                std::iter::repeat((ox, oy)).take(ns as usize).chain(std::iter::repeat((sx, sy)).take(nd as usize)).collect()
            };
            for (di, dj) in steps {
                let (ni, nj) = (i + di, j + dj);
                let m = l * self.n2 + (nj * nx + ni) as usize;
                if !self.passable(m, ri, field, true) {
                    ok = false;
                    break;
                }
                if di != 0 && dj != 0 {
                    let p = l * self.n2 + (j * nx + ni) as usize;
                    let q = l * self.n2 + (nj * nx + i) as usize;
                    if !self.passable(p, ri, field, true) && !self.passable(q, ri, field, true) {
                        ok = false;
                        break;
                    }
                }
                i = ni;
                j = nj;
                cells.push((j * nx + i) as usize);
            }
            if ok {
                return Some(cells);
            }
            if nd == 0 || ns == 0 {
                break;
            }
        }
        None
    }

    fn smooth_net(&mut self, n: usize) {
        if self.nets[n].paths.is_empty() {
            return;
        }
        self.lift(n);
        // The net's own fixed copper stays stamped here, unlike in route_net: the last half millimetre into
        // each pad is then never pulled tight. Lifting it was tried (2026-12-09) and cost a starved thermal
        // on the 0.9 mm board, for a cosmetic gain.
        let pads = self.nets[n].pads.clone();
        self.set_forced(&pads);
        self.set_neck(Some(n));
        let (ri, field, n2) = (self.nets[n].ri, self.nets[n].field, self.n2);
        let paths = std::mem::take(&mut self.nets[n].paths);
        let mut fixed: HashSet<u32> = HashSet::new();
        for p in &paths {
            fixed.insert(p[0]);
            fixed.insert(*p.last().unwrap());
            for k in 1..p.len() {
                if p[k - 1] as usize / n2 != p[k] as usize / n2 {
                    fixed.insert(p[k - 1]);
                    fixed.insert(p[k]);
                }
            }
        }
        let mut out = vec![];
        for p in &paths {
            let mut np: Vec<u32> = vec![p[0]];
            let mut s = 0;
            while s + 1 < p.len() {
                // piece p[s..=e]: same layer, fixed only at its ends
                let mut e = s + 1;
                while e + 1 < p.len() && !fixed.contains(&p[e]) && p[e] as usize / n2 == p[s] as usize / n2 {
                    e += 1;
                }
                if p[e] as usize / n2 != p[s] as usize / n2 {
                    np.push(p[e]); // a via step
                    s = e;
                    continue;
                }
                let l = p[s] as usize / n2;
                let cells: Vec<usize> = p[s..=e].iter().map(|&v| v as usize % n2).collect();
                let mut a = 0;
                while a + 1 < cells.len() {
                    let mut done = false;
                    let lim = (a + 600).min(cells.len() - 1);
                    let mut b = lim;
                    while b > a + 1 {
                        if let Some(sc) = self.shortcut(l, cells[a], cells[b], ri, field) {
                            for &c in &sc[1..] {
                                np.push((l * n2 + c) as u32);
                            }
                            a = b;
                            done = true;
                            break;
                        }
                        b -= 1;
                    }
                    if !done {
                        np.push((l * n2 + cells[a + 1]) as u32);
                        a += 1;
                    }
                }
                s = e;
            }
            out.push(np);
        }
        self.nets[n].paths = out;
        self.place(n);
    }

    // ---------------------------------------------------------------- push-and-shove
    /// Clear net n's conflicts one place at a time (see shove_at). True if n ends with none.
    fn shove(&mut self, n: usize) -> bool {
        for _ in 0..60 {
            self.fc = None;
            if self.conflicts(n, false) == 0 {
                return true;
            }
            let Some((pi, pos)) = self.fc else { return false };
            if !self.shove_at(n, pi, pos) {
                return false;
            }
        }
        self.conflicts(n, false) == 0
    }

    /// One contested place on net n (branch pi, position pos). The stretch of track around it, between
    /// fixed points (branch ends, joins, vias), is routed again: first through free space only; failing
    /// that, through other nets' tracks, and every net it then overlaps (the "blockers") is shoved, i.e.
    /// re-routed strictly around everything, n's new stretch included. Kept only if every blocker finds
    /// room; otherwise everything is put back. On a grid this is a chained local re-route rather than a
    /// geometric push of track segments, but it does the same job: the obstacle moves aside.
    fn shove_at(&mut self, n: usize, pi: usize, pos: usize) -> bool {
        let (n2, nx) = (self.n2, self.nx);
        let orig = self.nets[n].paths.clone();
        let p = orig[pi].clone();
        let mut fixed = Self::joins(&orig);
        for q in &orig {
            for k in 1..q.len() {
                if q[k - 1] as usize / n2 != q[k] as usize / n2 {
                    fixed.insert(q[k - 1]);
                    fixed.insert(q[k]);
                }
            }
        }
        // A contested cell that is itself a join (another branch starts or ends on it) must stay on the
        // track, or that branch would be cut off: the stretch then starts at it, and since the cell cannot
        // be avoided, the other nets are the ones to move (no strict attempt).
        let at_join = pos > 0 && pos + 1 < p.len() && Self::joins(&orig).contains(&p[pos]);
        let s = if at_join { pos } else { (0..pos).rev().find(|&k| fixed.contains(&p[k])).unwrap_or(0) };
        let e = (pos + 1..p.len()).find(|&k| fixed.contains(&p[k])).unwrap_or(p.len() - 1);
        if e <= s {
            return false;
        }
        let (a, b) = (p[s], p[e]);
        let (ri, field) = (self.nets[n].ri, self.nets[n].field);
        let pads = self.nets[n].pads.clone();
        self.lift(n);
        let hs = std::mem::take(&mut self.nets[n].hard);
        self.stamp(&hs, -1, true, self.nets[n].clr);
        // own vias outside the stretch keep their hole spacing
        let mut keepv = vec![];
        for (qi, q) in orig.iter().enumerate() {
            for k in 1..q.len() {
                if q[k - 1] as usize / n2 != q[k] as usize / n2 && !(qi == pi && k > s && k <= e) {
                    keepv.push(q[k] as usize % n2);
                }
            }
        }
        self.set_neck(Some(n));
        let keepv = self.vholes(&keepv);
        self.hole_stamp(&keepv, 1, self.nets[n].hk);
        self.set_forced(&pads);
        let bc = b as usize % n2;
        let tb = [((bc % nx) as i32, (bc / nx) as i32, (bc % nx) as i32, (bc / nx) as i32)];
        let mut tgt = HashMap::new();
        tgt.insert(b, 0usize);
        let mut strict = true;
        let first = if at_join { Err(Fail::Blocked) } else { self.search(ri, field, &[a], &tgt, &tb, 0.0, true, false, true, self.p.max_exp) };
        let found = match first {
            Ok(st) => Some(st),
            Err(_) => {
                strict = false;
                self.search(ri, field, &[a], &tgt, &tb, 4.0, false, false, true, self.p.max_exp).ok()
            }
        };
        self.hole_stamp(&keepv, -1, self.nets[n].hk);
        self.stamp(&hs, 1, true, self.nets[n].clr);
        self.nets[n].hard = hs;
        let Some(st) = found else {
            self.place(n);
            return false;
        };
        let mut np: Vec<u32> = p[..s].to_vec();
        np.extend(st.iter().cloned());
        np.extend(p[e + 1..].iter().cloned());
        // blockers: other nets whose tracks the new stretch overlaps
        let mut blockers = vec![];
        if !strict {
            let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            let probe: Vec<(u8, f64, f64, f64)> = (0..st.len())
                .map(|k| {
                    let (l, c) = (st[k] as usize / n2, st[k] as usize % n2);
                    let (x, y) = self.xy(c);
                    let via = k > 0 && st[k - 1] as usize / n2 != l;
                    let (lm, r) = if via { (self.allm, self.nets[n].vfr) } else { (1u8 << l, self.radii[self.eri(ri, c)]) };
                    let d = self.cmax + r + self.margin;
                    x0 = x0.min(x - d);
                    y0 = y0.min(y - d);
                    x1 = x1.max(x + d);
                    y1 = y1.max(y + d);
                    (lm, x, y, d)
                })
                .collect();
            for m in 0..self.nets.len() {
                if m == n || self.nets[m].soft.is_empty() {
                    continue;
                }
                let hit = self.nets[m].soft.iter().any(|sh| {
                    let (sx0, sy0, sx1, sy1) = sh.bbox();
                    sx1 >= x0 && sx0 <= x1 && sy1 >= y0 && sy0 <= y1
                        && probe.iter().any(|&(lm, x, y, d)| lm & sh.lm() != 0 && sh.dist(x, y) < d)
                });
                if hit {
                    blockers.push(m);
                }
            }
            if blockers.is_empty() || blockers.len() > 4 {
                self.place(n);
                return false;
            }
        }
        self.nets[n].paths[pi] = np;
        self.place(n);
        let saved: Vec<Vec<Vec<u32>>> = blockers.iter().map(|&m| self.nets[m].paths.clone()).collect();
        let mut ok = true;
        for &m in &blockers {
            self.lift(m);
            let r = self.route_net(m, 0.0, true, false, false).is_ok();
            self.place(m);
            if !r {
                ok = false;
                break;
            }
        }
        if !ok {
            for (j, &m) in blockers.iter().enumerate() {
                self.lift(m);
                self.nets[m].paths = saved[j].clone();
                self.place(m);
            }
            self.lift(n);
            self.nets[n].paths = orig;
            self.place(n);
            return false;
        }
        if !blockers.is_empty() {
            let names: Vec<&str> = blockers.iter().map(|&m| self.nets[m].name.as_str()).collect();
            println!("  shoved {} aside for {}", names.join(", "), self.nets[n].name);
        }
        true
    }

    /// A net that cannot be routed through free space: route it through other tracks, then shove them.
    fn force_in(&mut self, n: usize) -> bool {
        self.force_in_signals(n)
    }

    /// Nets left unrouted after settling may be walled in by copper fixed earlier (spoke reservations,
    /// ground tracks). Lift both, negotiate every signal again, then reserve spokes again where room is
    /// left and lay the ground tracks again through free space. Returns the rounds used.
    fn unwall(&mut self, order: &[usize], t0: Instant) -> usize {
        let failed: Vec<usize> = order.iter().cloned().filter(|&n| self.nets[n].failed).collect();
        if failed.is_empty() || (self.gt.is_none() && self.spk.is_empty()) || self.walled.is_empty() {
            return 0;
        }
        let near = std::mem::take(&mut self.walled);
        let names: Vec<&str> = failed.iter().map(|&n| self.nets[n].name.as_str()).collect();
        println!("{} unrouted: lifting ground tracks and spoke reservations, negotiating again", names.join(", "));
        let gn = self.netidx.get("GND").copied();
        let had_tree = self.gt.is_some();
        if had_tree {
            self.gnd_lift(gn.unwrap());
        }
        self.lift_spokes(&near);
        for &n in order {
            self.nets[n].blocked = false;
        }
        for &n in &failed {
            self.reroute(n, self.p.pf0);
        }
        let r = self.negotiate(order, self.p.pf0, t0, "unwalled");
        self.settle(order);
        if self.p.spokes {
            self.reserve_near(Some(&near));
        }
        if had_tree {
            self.gnd_tree(gn.unwrap(), false);
        }
        r
    }

    fn force_in_signals(&mut self, n: usize) -> bool {
        self.lift(n);
        if self.route_net(n, 1.0, false, false, false).is_err() {
            self.place(n);
            return false;
        }
        self.place(n);
        // n has tracks now: without this, conflicts() takes it for a net with none and shove() gives up at once
        self.nets[n].failed = false;
        let saved: Vec<Vec<Vec<u32>>> = self.nets.iter().map(|x| x.paths.clone()).collect();
        if self.shove(n) {
            return true;
        }
        self.nets[n].failed = true;
        // put every net back as it was before, and leave n out
        for m in 0..self.nets.len() {
            if self.nets[m].paths != saved[m] || m == n {
                self.lift(m);
                self.nets[m].paths = if m == n { vec![] } else { saved[m].clone() };
                self.place(m);
            }
        }
        false
    }

    // ---------------------------------------------------------------- the whole run
    /// Negotiate the nets in `order` until no two overlap (or max_it rounds), from sharing price pf.
    /// Ends on the best round seen. Returns the number of rounds.
    // ---------------------------------------------------------------- warm start
    /// What a net's tracks depend on besides the tracks themselves: its pads (centre, outline box, layers).
    /// A net whose pads all stand where they stood keeps the same signature.
    fn pad_sig(&self, n: usize) -> String {
        self.pad_sig_at(n, (0.0, 0.0))
    }
    /// The signature the net had before its pads were shifted by `d` mm (a warm file from a board cut on one side).
    fn pad_sig_at(&self, n: usize, d: (f64, f64)) -> String {
        let z = |v: f64| if v.abs() < 0.0005 { 0.0 } else { v };
        let mut v: Vec<String> = self.nets[n]
            .pads
            .iter()
            .map(|&k| {
                let p = &self.pads[k];
                format!("{:.3},{:.3},{:.3},{:.3},{:.3},{:.3},{}", z(p.x - d.0), z(p.y - d.1), z(p.poly.x0 - d.0), z(p.poly.y0 - d.1), z(p.poly.x1 - d.0), z(p.poly.y1 - d.1), p.lm)
            })
            .collect();
        v.sort();
        v.join(";")
    }

    /// The grid paths of every routed net, for `warm=`: one header line, then per net a line
    /// "N <tab> name <tab> pad signature" followed by one "P node node ..." line per branch.
    fn save_paths(&self, file: &str) {
        let mut s = format!("H\t{}\t{}\t{}\t{}\n", self.g, self.nx, self.ny, self.nl);
        for n in 0..self.nets.len() {
            if self.nets[n].failed || self.nets[n].paths.is_empty() || self.nets[n].plane.is_some() {
                continue;
            }
            let _ = writeln!(s, "N\t{}\t{}", self.nets[n].name, self.pad_sig(n));
            // the pads' centres in the net's own pad order, for guide=
            s.push('Q');
            for &k in &self.nets[n].pads {
                let _ = write!(s, " {:.4} {:.4}", self.pads[k].x, self.pads[k].y);
            }
            s.push('\n');
            for p in &self.nets[n].paths {
                s.push('P');
                for v in p {
                    let _ = write!(s, " {v}");
                }
                s.push('\n');
            }
        }
        std::fs::write(file, s).expect("write paths");
    }

    /// Read `guide=`: for every net of the earlier route, carry each node of its paths to where the net's pads
    /// stand now (each node moves by the average move of the net's pads, weighted by 1 / distance squared, so
    /// a track end stays on its pad) and mark the nodes within guide_r of it on the same layer.
    fn load_guide(&mut self) {
        let Ok(text) = std::fs::read_to_string(&self.p.guide) else {
            println!("guide: cannot read {}", self.p.guide);
            return;
        };
        let (g, nx, ny, n2) = (self.g, self.nx as i64, self.ny as i64, self.n2);
        let (mut nx0, mut ny0) = (0i64, 0i64);
        let rc = (self.p.guide_r / g).round().max(0.0) as i64;
        let mut cur: Option<(usize, Vec<(f64, f64)>)> = None; // net, its old pad centres
        let mut name = "";
        let mut marks: HashSet<u32> = HashSet::new();
        let mut nets = 0usize;
        let flush = |r: &mut R, cur: &mut Option<(usize, Vec<(f64, f64)>)>, marks: &mut HashSet<u32>| {
            if let Some((n, _)) = cur.take() {
                if !marks.is_empty() {
                    let mut v: Vec<u32> = marks.drain().collect();
                    v.sort_unstable();
                    r.nets[n].guide = v;
                }
            }
            marks.clear();
        };
        for line in text.lines() {
            if let Some(h) = line.strip_prefix("H\t") {
                let f: Vec<&str> = h.split('\t').collect();
                if f.len() != 4 || f[0] != format!("{}", self.g) || f[3] != format!("{}", self.nl) {
                    println!("guide: {} is for another grid or layer count, not used", self.p.guide);
                    return;
                }
                nx0 = f[1].parse().unwrap_or(0);
                ny0 = f[2].parse().unwrap_or(0);
            } else if let Some(r) = line.strip_prefix("N\t") {
                flush(self, &mut cur, &mut marks);
                name = r.split('\t').next().unwrap_or("");
            } else if let Some(r) = line.strip_prefix("Q") {
                let v: Vec<f64> = r.split_whitespace().filter_map(|t| t.parse().ok()).collect();
                if let Some(&n) = self.netidx.get(name) {
                    if v.len() == 2 * self.nets[n].pads.len() && !v.is_empty() {
                        cur = Some((n, v.chunks(2).map(|c| (c[0], c[1])).collect()));
                        nets += 1;
                    }
                }
            } else if let (Some(r), Some((n, old))) = (line.strip_prefix("P"), cur.as_ref()) {
                if nx0 <= 0 || ny0 <= 0 {
                    continue;
                }
                let now: Vec<(f64, f64)> = self.nets[*n].pads.iter().map(|&k| (self.pads[k].x, self.pads[k].y)).collect();
                for tok in r.split_whitespace() {
                    let Ok(v) = tok.parse::<i64>() else { continue };
                    let (l, c) = (v / (nx0 * ny0), v % (nx0 * ny0));
                    if l as usize >= self.nl {
                        continue;
                    }
                    let (x, y) = ((c % nx0) as f64 * g, (c / nx0) as f64 * g);
                    let (mut sw, mut dx, mut dy) = (0.0, 0.0, 0.0);
                    for (o, q) in old.iter().zip(&now) {
                        let w = 1.0 / ((x - o.0).powi(2) + (y - o.1).powi(2) + 0.01);
                        sw += w;
                        dx += w * (q.0 - o.0);
                        dy += w * (q.1 - o.1);
                    }
                    let (i, j) = (((x + dx / sw) / g).round() as i64, ((y + dy / sw) / g).round() as i64);
                    for b in -rc..=rc {
                        for a in -rc..=rc {
                            if a * a + b * b <= rc * rc && i + a >= 0 && j + b >= 0 && i + a < nx && j + b < ny {
                                marks.insert((l as usize * n2 + ((j + b) * nx + i + a) as usize) as u32);
                            }
                        }
                    }
                }
            }
        }
        flush(self, &mut cur, &mut marks);
        println!("guide: {} nets follow their earlier route (steps near it cost x{})", nets, self.p.guide_f);
        self.stats.push(("guided".into(), nets.to_string()));
    }

    /// Paths of an earlier run (`save=`), for the nets that can keep them: same grid, and the net's pads
    /// stand where they stood. Whether the cells are still free is checked by `warm_ok`.
    fn load_warm(&self) -> HashMap<usize, Vec<Vec<u32>>> {
        let mut out: HashMap<usize, Vec<Vec<u32>>> = HashMap::new();
        let Ok(text) = std::fs::read_to_string(&self.p.warm) else {
            println!("warm start: cannot read {}, routing from scratch", self.p.warm);
            return out;
        };
        let mut cur: Option<usize> = None;
        let mut cs = (0i64, 0i64); // the shift of the net being read
        let lim = (self.nl * self.n2) as u32;
        // The file may be from a board of another size with the same grid step and layers (an edge slid in):
        // its cells are carried over, shifted by warm_shift; a net with a cell off this board loses its tracks.
        let (mut nx0, mut ny0) = (self.nx as i64, self.ny as i64);
        let sh = self.p.warm_shift;
        let mut carried = 0usize;
        for line in text.lines() {
            if let Some(h) = line.strip_prefix("H\t") {
                let f: Vec<&str> = h.split('\t').collect();
                let same = f.len() == 4 && f[0] == format!("{}", self.g) && f[3] == format!("{}", self.nl);
                if !same {
                    println!("warm start: {} is for another grid, routing from scratch", self.p.warm);
                    return HashMap::new();
                }
                nx0 = f[1].parse().unwrap_or(0);
                ny0 = f[2].parse().unwrap_or(0);
                if nx0 <= 0 || ny0 <= 0 {
                    return HashMap::new();
                }
            } else if let Some(r) = line.strip_prefix("N\t") {
                let (name, sig) = r.split_once('\t').unwrap_or((r, ""));
                // a net keeps its tracks if all its pads are where they were, or all moved alike with a block of
                // parts that was pushed as one (warm_shift2): its tracks then move with them
                cur = None;
                let g = self.g as f64;
                for d in std::iter::once(sh).chain(self.p.warm_shift2) {
                    if let Some(n) = self.netidx.get(name).copied().filter(|&n| self.pad_sig_at(n, d) == sig) {
                        cur = Some(n);
                        cs = ((d.0 / g).round() as i64, (d.1 / g).round() as i64);
                        if d != sh {
                            carried += 1;
                        }
                        out.insert(n, vec![]);
                        break;
                    }
                }
            } else if let (Some(r), Some(n)) = (line.strip_prefix("P"), cur) {
                let (nx, ny) = (self.nx as i64, self.ny as i64);
                let p: Vec<u32> = r
                    .split_whitespace()
                    .filter_map(|t| t.parse::<i64>().ok())
                    .map(|v| {
                        let (l, c) = (v / (nx0 * ny0), v % (nx0 * ny0));
                        let (x, y) = (c % nx0 + cs.0, c / nx0 + cs.1);
                        if x < 0 || y < 0 || x >= nx || y >= ny { u32::MAX } else { ((l * ny + y) * nx + x) as u32 }
                    })
                    .collect();
                if p.iter().any(|&v| v >= lim) {
                    out.remove(&n);
                    cur = None;
                } else if let Some(v) = out.get_mut(&n) {
                    v.push(p);
                }
            }
        }
        out.retain(|_, v| !v.is_empty());
        if self.p.warm_shift2.is_some() {
            println!("warm start: the tracks of {carried} net(s) moved with their block of parts");
        }
        out
    }

    /// Can net n keep these paths on this board? Every cell must be free of fixed copper of other nets
    /// (pads of moved parts, reserved spokes, fan-out stubs), of keep-outs and of holes. Other nets' tracks
    /// are not looked at: what overlaps there is settled by negotiation.
    /// For the stragglers (2026-12-10). A net the earlier run left open usually failed at a fine-pitch pin
    /// whose way out was crossed by its neighbours' tracks, and moving small parts nearby does not change
    /// that. So before a warm start, each such net gets its exits guarded: a strip straight out from every
    /// one of its fine-pitch pads, and room for a via at the end of it, count as this net's own copper.
    /// The kept tracks of other nets that cross a guarded exit are no longer "on free ground", so they are
    /// routed again around it, and the straggler finds its exit open. Nets "left open" are those missing
    /// from the warm file, which lists every net the earlier run routed.
    fn guard_exits(&mut self, order: &[usize]) {
        let Ok(text) = std::fs::read_to_string(&self.p.warm) else { return };
        let seen: HashSet<&str> = text.lines().filter_map(|l| l.strip_prefix("N\t")).map(|r| r.split('\t').next().unwrap_or("")).collect();
        let mut cnt: HashMap<&str, (usize, f64, f64)> = HashMap::new();
        for p in &self.pads {
            let e = cnt.entry(p.rf.as_str()).or_insert((0, 0.0, 0.0));
            *e = (e.0 + 1, e.1 + p.x, e.2 + p.y);
        }
        let vr = self.radii[self.vr];
        let mut names = vec![];
        let mut add: Vec<(usize, Vec<Shape>)> = vec![];
        let at: Vec<(f64, f64)> = self
            .p
            .guard_at
            .split(',')
            .filter_map(|t| t.split_once(':'))
            .filter_map(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
            .collect();
        let _ = order;
        for n in 0..self.nets.len() {
            // every pad of a signal net the earlier run left open; elsewhere only the pads named in guard_at
            let all = !seen.contains(self.nets[n].name.as_str()) && self.nets[n].plane.is_none() && self.nets[n].pads.len() >= 2 && order.contains(&n);
            let mut shapes = vec![];
            for &k in &self.nets[n].pads {
                let p = &self.pads[k];
                if !all && !at.iter().any(|&(x, y)| (p.x - x).abs() < 0.06 && (p.y - y).abs() < 0.06) {
                    continue;
                }
                let (np, sx, sy) = cnt[p.rf.as_str()];
                let (pw, ph) = (p.poly.x1 - p.poly.x0, p.poly.y1 - p.poly.y0);
                if p.tht || np < 8 || pw.min(ph) > 0.45 {
                    continue; // only the narrow pads of chips
                }
                let (cx, cy) = (sx / np as f64, sy / np as f64);
                let (dx, dy, half) = if pw > 1.5 * ph {
                    (if p.x >= cx { 1.0 } else { -1.0 }, 0.0, pw / 2.0)
                } else if ph > 1.5 * pw {
                    (0.0, if p.y >= cy { 1.0 } else { -1.0 }, ph / 2.0)
                } else {
                    continue;
                };
                let (mx, my) = ((p.poly.x0 + p.poly.x1) / 2.0, (p.poly.y0 + p.poly.y1) / 2.0);
                let (ex, ey) = (mx + dx * half, my + dy * half);
                let (qx, qy) = (ex + dx * self.p.guard, ey + dy * self.p.guard);
                shapes.push(Shape::Cap { ax: ex, ay: ey, bx: qx, by: qy, r: self.nets[n].w / 2.0, lm: p.lm });
                // a via spot at the end, unless another net's pad is there
                let free = (0..self.nets.len()).all(|m| m == n || self.nets[m].hard.iter().all(|sh| sh.dist(qx, qy) >= vr + self.cmax));
                if free && qx > 1.0 && qy > 1.0 && qx < self.nx as f64 * self.g - 1.0 && qy < self.ny as f64 * self.g - 1.0 {
                    shapes.push(Shape::Cap { ax: qx, ay: qy, bx: qx, by: qy, r: vr, lm: self.allm });
                }
            }
            if !shapes.is_empty() {
                names.push(self.nets[n].name.clone());
                add.push((n, shapes));
            }
        }
        for (n, shapes) in add {
            self.stamp(&shapes, 1, true, self.nets[n].clr);
            self.nets[n].hard.extend(shapes);
        }
        if !names.is_empty() {
            println!("warm start: pin exits guarded for the nets left open last time: {}", names.join(", "));
        }
    }

    fn warm_ok(&mut self, n: usize, paths: &[Vec<u32>]) -> bool {
        let pads = self.nets[n].pads.clone();
        self.set_forced(&pads);
        self.set_neck(Some(n));
        let (ri, field, n2, v) = (self.nets[n].ri, self.nets[n].field, self.n2, self.nets[n].vri);
        let hs = std::mem::take(&mut self.nets[n].hard);
        self.stamp(&hs, -1, true, self.nets[n].clr);
        let mut ok = true;
        'all: for p in paths {
            for (k, &node) in p.iter().enumerate() {
                let m = node as usize;
                let (l, c) = (m / n2, m % n2);
                if !self.rl.contains(&l) {
                    ok = false;
                    break 'all;
                }
                if k > 0 && (p[k - 1] as usize) / n2 != l && (0..self.nl).any(|q| self.block[v][q][c] || self.hard[v][q][c] > 0) {
                    ok = false;
                    break 'all;
                }
                if self.forced[m] == self.fep {
                    continue;
                }
                let re = self.eri(ri, c);
                if self.block[re][l][c] || self.hard[re][l][c] > 0 || (!field && self.isob[re][c]) {
                    ok = false;
                    break 'all;
                }
            }
        }
        self.stamp(&hs, 1, true, self.nets[n].clr);
        self.nets[n].hard = hs;
        ok
    }

    fn negotiate(&mut self, order: &[usize], mut pf: f32, t0: Instant, tag: &str) -> usize {
        let mut best: (usize, Vec<Vec<Vec<u32>>>, Vec<(bool, bool)>) = (usize::MAX, vec![], vec![]);
        let mut it_done = 0;
        let mut since = 0;
        let (mut ncs, mut paced): (Vec<usize>, bool) = (vec![], false);
        for it in 1..=self.p.max_it {
            it_done = it;
            let conf: Vec<usize> = order.iter().map(|&n| self.conflicts(n, false)).collect();
            let total: usize = conf.iter().sum();
            let nc = conf.iter().filter(|&&c| c > 0).count();
            println!(
                "{tag} round {it:3}: {nc:3} nets in conflict, {total:6} contested cells, sharing price {pf:8.2}  {:6.1}s",
                t0.elapsed().as_secs_f64()
            );
            since += 1;
            if total < best.0 {
                since = 0;
                best = (
                    total,
                    order.iter().map(|&n| self.nets[n].paths.clone()).collect(),
                    order.iter().map(|&n| (self.nets[n].failed, self.nets[n].blocked)).collect(),
                );
            }
            if total == 0 || (self.p.stall > 0 && since >= self.p.stall) {
                break;
            }
            ncs.push(nc);
            if self.p.pace > 0 && it >= 20 && it < self.p.max_it && pf >= self.p.pf_max {
                let prev = ncs[it - 11].max(1) as f64;
                let ratio = (nc as f64 / prev).min(1.0);
                let proj = nc as f64 * ratio.powf((self.p.max_it - it) as f64 / 10.0);
                if proj > self.p.pace as f64 {
                    println!("{tag}: rounds ended at round {it}: {nc} nets in conflict, {} ten rounds before; at that pace about {:.0} would be left at round {}", ncs[it - 11], proj, self.p.max_it);
                    paced = true;
                    break;
                }
            }
            for &n in order {
                self.conflicts(n, true);
            }
            pf = (pf * self.p.pf_mult).min(self.p.pf_max);
            let full = it % self.p.full_every == 0;
            for (k, &n) in order.iter().enumerate() {
                if full || conf[k] > 0 {
                    self.reroute(n, pf);
                }
            }
        }
        if best.0 > 0 && !best.1.is_empty() {
            for (k, &n) in order.iter().enumerate() {
                self.lift(n);
                self.nets[n].paths = best.1[k].clone();
                (self.nets[n].failed, self.nets[n].blocked) = best.2[k];
                self.place(n);
            }
        }
        if paced {
            self.spread(order);
        }
        it_done
    }

    /// After rounds ended on pace: where the conflicts are. One spot per net in conflict; spots within give_r
    /// of each other form a group. Printed for the run log; if they are spread over the board the router stops
    /// here with exit code 5 (see `pace`).
    fn spread(&mut self, order: &[usize]) {
        let mut pts: Vec<(f64, f64)> = vec![];
        for &n in order {
            self.fc = None;
            if self.conflicts(n, false) > 0 {
                if let Some((pi, k)) = self.fc {
                    let m = self.nets[n].paths[pi][k] as usize;
                    pts.push(self.xy(m % self.n2));
                }
            }
        }
        let r = self.p.give_r;
        let mut g: Vec<usize> = (0..pts.len()).collect();
        fn find(g: &mut Vec<usize>, mut a: usize) -> usize {
            while g[a] != a {
                g[a] = g[g[a]];
                a = g[a];
            }
            a
        }
        for a in 0..pts.len() {
            for b in 0..a {
                if (pts[a].0 - pts[b].0).powi(2) + (pts[a].1 - pts[b].1).powi(2) <= r * r {
                    let (x, y) = (find(&mut g, a), find(&mut g, b));
                    g[x] = y;
                }
            }
        }
        let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
        for a in 0..pts.len() {
            let x = find(&mut g, a);
            groups.entry(x).or_default().push(a);
        }
        // the share of the board within give_r of a spot, on a 1 mm raster
        let (w, h) = (self.nx as f64 * self.g, self.ny as f64 * self.g);
        let (mut inside, mut all) = (0usize, 0usize);
        let mut y = 0.5;
        while y < h {
            let mut x = 0.5;
            while x < w {
                all += 1;
                let (ox, oy) = self.xy(0);
                let (px, py): (f64, f64) = (ox + x, oy + y);
                if pts.iter().any(|q| (q.0 - px).powi(2) + (q.1 - py).powi(2) <= r * r) {
                    inside += 1;
                }
                x += 1.0;
            }
            y += 1.0;
        }
        let cover = inside as f64 / all.max(1) as f64;
        let mut gl: Vec<&Vec<usize>> = groups.values().collect();
        gl.sort_by_key(|v| usize::MAX - v.len());
        println!("conflict groups: {} net(s) in conflict in {} group(s) (spots within {r} mm of each other); circles of {r} mm round them cover {:.0}% of the board", pts.len(), gl.len(), cover * 100.0);
        for v in gl.iter().take(12) {
            let (cx, cy) = (v.iter().map(|&a| pts[a].0).sum::<f64>() / v.len() as f64, v.iter().map(|&a| pts[a].1).sum::<f64>() / v.len() as f64);
            println!("  group of {} at ({cx:.1},{cy:.1})", v.len());
        }
        if gl.len() > self.p.give_clusters || cover > self.p.give_cover {
            println!("gave up: the conflicts are spread over the board (limits: {} groups, {:.0}% of the board); this size needs another placement, not a local repair", self.p.give_clusters, self.p.give_cover * 100.0);
            std::process::exit(5);
        }
        println!("the conflicts are local: going on to the finishing step and local repair");
    }

    /// Drop whatever still conflicts (worst first), then retry each dropped net alone.
    fn settle(&mut self, order: &[usize]) {
        if order.is_empty() {
            return;
        }
        loop {
            let conf: Vec<usize> = order.iter().map(|&n| if self.nets[n].failed { 0 } else { self.conflicts(n, false) }).collect();
            let (k, &mx) = conf.iter().enumerate().max_by_key(|&(k, c)| (*c, usize::MAX - k)).unwrap();
            if mx == 0 {
                break;
            }
            let n = order[k];
            self.where_.clear();
            self.conflicts(n, false);
            println!("  contested at {}", self.where_.join(" "));
            if self.p.shove && self.shove(n) {
                println!("{}: conflicts cleared by shoving", self.nets[n].name);
                continue;
            }
            self.lift(n);
            self.nets[n].paths.clear();
            self.nets[n].failed = true;
            println!("dropping {} ({} contested cells)", self.nets[n].name, mx);
        }
        for &n in order {
            if self.nets[n].failed {
                self.lift(n);
                let mut ok = self.route_net(n, 0.0, true, false, false).is_ok();
                self.place(n);
                let mut how = "routed";
                if !ok && self.p.shove {
                    ok = self.force_in(n);
                    how = "routed by shoving others aside";
                }
                self.nets[n].failed = !ok;
                if !ok {
                    self.lift(n);
                    self.nets[n].paths.clear();
                    self.place(n);
                }
                println!("retry {} alone: {}", self.nets[n].name, if ok { how } else { "FAILED" });
            }
        }
        self.ripup(order);
    }

    /// Nets whose tracks or vias lie within clearance of net n's path.
    fn blockers_of(&self, n: usize) -> Vec<usize> {
        let n2 = self.n2;
        let ri = self.nets[n].ri;
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        let mut probe: Vec<(u8, f64, f64, f64)> = vec![];
        for p in &self.nets[n].paths {
            for k in 0..p.len() {
                let (l, c) = (p[k] as usize / n2, p[k] as usize % n2);
                let (x, y) = self.xy(c);
                let via = k > 0 && p[k - 1] as usize / n2 != l;
                let (lm, r) = if via { (self.allm, self.nets[n].vfr) } else { (1u8 << l, self.radii[self.eri(ri, c)]) };
                let d = self.cmax + r + self.margin;
                x0 = x0.min(x - d);
                y0 = y0.min(y - d);
                x1 = x1.max(x + d);
                y1 = y1.max(y + d);
                probe.push((lm, x, y, d));
                if via {
                    let (pl, pr) = (1u8 << (p[k - 1] as usize / n2), self.nets[n].vfr);
                    probe.push((self.allm | pl, x, y, self.cmax + pr + self.margin));
                }
            }
        }
        (0..self.nets.len())
            .filter(|&m| {
                m != n
                    && self.nets[m].soft.iter().any(|sh| {
                        let (sx0, sy0, sx1, sy1) = sh.bbox();
                        sx1 >= x0 && sx0 <= x1 && sy1 >= y0 && sy0 <= y1
                            && probe.iter().any(|&(lm, x, y, d)| lm & sh.lm() != 0 && sh.dist(x, y) < d)
                    })
            })
            .collect()
    }

    /// Rip-up and re-route for the nets still open after `settle` (the idea is Freerouting's: its autorouter
    /// has no negotiation, only this). An open net is routed through the tracks of others at a price; the
    /// nets it crosses are ripped whole and queued for re-routing, where they may in turn rip others. The
    /// price rises with every pass. A net that has ripped another in two passes is safe from that net
    /// afterwards (stops A-rips-B-rips-A). The board stays legal throughout, and the state with the fewest
    /// open nets is the one kept.
    fn ripup(&mut self, order: &[usize]) {
        let can: HashSet<usize> = order.iter().cloned().filter(|&n| self.nets[n].plane.is_none() && self.nets[n].pads.len() >= 2).collect();
        let open = |s: &Self| order.iter().filter(|&&n| can.contains(&n) && s.nets[n].failed).count();
        let o0 = open(self);
        if self.p.ripup == 0 || o0 == 0 {
            return;
        }
        let t0 = Instant::now();
        let snap = |s: &Self| -> Vec<(Vec<Vec<u32>>, bool, bool)> {
            order.iter().map(|&n| (s.nets[n].paths.clone(), s.nets[n].failed, s.nets[n].blocked)).collect()
        };
        let mut best = (o0, snap(self));
        let mut ripped: HashMap<(usize, usize), HashSet<usize>> = HashMap::new(); // (ripper, victim) -> passes
        let (mut stale, mut nrip) = (0, 0usize);
        'pass: for pass in 1..=self.p.ripup {
            let pf = self.p.rip_cost * pass as f32;
            let mut q: std::collections::VecDeque<usize> = order.iter().cloned().filter(|&n| can.contains(&n) && self.nets[n].failed).collect();
            if stale > 0 {
                q.rotate_left((pass * 7) % q.len().max(1)); // another order when the last pass gained nothing
            }
            let mut tries: HashMap<usize, usize> = HashMap::new();
            let mut gained = false;
            while let Some(n) = q.pop_front() {
                if t0.elapsed().as_secs_f64() > self.p.rip_sec {
                    break 'pass;
                }
                let t = tries.entry(n).or_insert(0);
                *t += 1;
                if !self.nets[n].failed || *t > 3 {
                    continue;
                }
                self.lift(n);
                if self.route_net(n, 0.0, true, false, false).is_ok() {
                    self.place(n);
                    self.nets[n].failed = false;
                    continue;
                }
                if self.route_net(n, pf, false, false, false).is_err() {
                    self.nets[n].paths.clear();
                    self.place(n);
                    continue;
                }
                self.place(n);
                let vs = self.blockers_of(n);
                let barred = vs.len() > self.p.rip_max || vs.iter().any(|&v| !can.contains(&v) || ripped.get(&(v, n)).map_or(false, |s| s.len() >= 2));
                if !barred {
                    for &v in &vs {
                        self.lift(v);
                        self.nets[v].paths.clear();
                        self.nets[v].failed = true;
                        self.place(v);
                    }
                    self.nets[n].failed = false;
                }
                if barred || self.conflicts(n, false) > 0 {
                    // crossing something that may not be ripped, or fixed copper: give the room back
                    self.lift(n);
                    self.nets[n].paths.clear();
                    self.nets[n].failed = true;
                    self.place(n);
                }
                if !barred {
                    for &v in &vs {
                        ripped.entry((n, v)).or_default().insert(pass);
                        q.push_back(v);
                        nrip += 1;
                    }
                }
                if q.len() < best.0 {
                    let o = open(self);
                    if o < best.0 {
                        best = (o, snap(self));
                        gained = true;
                    }
                }
            }
            let o = open(self);
            println!("  rip-up pass {pass}: price {pf:.1}, {o} open, best {}, {nrip} rips so far", best.0);
            if o < best.0 {
                best = (o, snap(self));
                gained = true;
            }
            stale = if gained { 0 } else { stale + 1 };
            if o == 0 || stale >= 4 {
                break;
            }
        }
        for (k, &n) in order.iter().enumerate() {
            if self.nets[n].paths != best.1[k].0 || self.nets[n].failed != best.1[k].1 {
                self.lift(n);
                self.nets[n].paths = best.1[k].0.clone();
                self.nets[n].failed = best.1[k].1;
                self.nets[n].blocked = best.1[k].2;
                self.place(n);
            }
        }
        println!("rip-up and re-route: {} open nets -> {} ({} rips, {:.1}s)", o0, best.0, nrip, t0.elapsed().as_secs_f64());
    }

    pub fn run(&mut self, t0: Instant) {
        let gnd = self.netidx.get("GND").copied();
        for n in 0..self.nets.len() {
            if Some(n) == gnd || (self.nets[n].plane.is_some() && !self.nets[n].skip) {
                self.fanout(n);
            }
        }
        let gnd_plane = gnd.map_or(false, |g| self.nets[g].plane.is_some());
        let mut order: Vec<usize> =
            (0..self.nets.len()).filter(|&n| !self.nets[n].skip && Some(n) != gnd && self.nets[n].plane.is_none()).collect();
        order.sort_by(|&a, &b| self.nets[a].rank.cmp(&self.nets[b].rank).then(self.nets[a].span.total_cmp(&self.nets[b].span)).then(a.cmp(&b)));

        // ---- negotiated congestion
        // warm start: nets whose pads have not moved and whose old tracks are still on free ground keep them;
        // the rest are routed against those, and negotiation then only touches what is in conflict
        if !self.p.guide.is_empty() {
            self.load_guide();
        }
        let warm = if self.p.warm.is_empty() { HashMap::new() } else { self.load_warm() };
        if !warm.is_empty() && self.p.guard > 0.0 {
            self.guard_exits(&order);
        }
        let mut kept = vec![false; self.nets.len()];
        let mut pf_start = self.p.pf0;
        if !self.p.warm.is_empty() {
            for &n in &order {
                if let Some(p) = warm.get(&n) {
                    if self.warm_ok(n, p) {
                        self.nets[n].paths = p.clone();
                        self.place(n);
                        kept[n] = true;
                    }
                }
            }
            let nk = kept.iter().filter(|&&k| k).count();
            println!("warm start: {} of {} signal nets keep their tracks, {} to route  {:.1}s", nk, order.len(), order.len() - nk, t0.elapsed().as_secs_f64());
            self.stats.push(("warm_kept".into(), nk.to_string()));
            if nk > 0 {
                self.p.full_every = usize::MAX;
                pf_start = self.p.warm_pf.max(self.p.pf0);
            }
        }
        for &n in &order {
            if !kept[n] {
                self.reroute(n, pf_start);
            }
        }
        let mut rounds = self.negotiate(&order, pf_start, t0, "signals");
        self.settle(&order);
        rounds += self.unwall(&order, t0);
        // ---- ground tracks; if they had to push through signals, the signals negotiate again around them
        if let Some(gn) = gnd {
            if self.p.gnd_tree && !gnd_plane && self.gnd_tree(gn, true) {
                for &n in &order {
                    self.nets[n].blocked = false;
                }
                rounds += self.negotiate(&order, self.p.pf0, t0, "after ground");
                self.settle(&order);
                rounds += self.unwall(&order, t0);
            }
        }
        let failed: Vec<String> = (0..self.nets.len())
            .filter(|&n| self.nets[n].failed && (order.contains(&n) || self.nets[n].plane.is_some()))
            .map(|n| self.nets[n].name.clone())
            .collect();
        println!("negotiation: {} rounds, failed {:?}  {:.1}s", rounds, failed, t0.elapsed().as_secs_f64());
        self.stats.push(("rounds".into(), rounds.to_string()));

        // ---- polish: each net alone against the rest, kept only if cheaper
        for rnd in 0..self.p.polish {
            let mut gain = 0.0;
            let mut ord2 = order.clone();
            ord2.sort_by(|&a, &b| self.nets[a].span.total_cmp(&self.nets[b].span).then(a.cmp(&b)));
            for &n in &ord2 {
                if self.nets[n].failed || (kept[n] && warm.get(&n) == Some(&self.nets[n].paths)) {
                    continue; // a kept net that nothing touched was polished in the run it comes from
                }
                let old = self.cost(n);
                let keep = self.nets[n].paths.clone();
                self.lift(n);
                let ok = self.route_net(n, 0.0, true, false, false).is_ok();
                if ok && self.cost(n) < old - 1e-6 {
                    gain += old - self.cost(n);
                } else {
                    self.nets[n].paths = keep;
                }
                self.place(n);
            }
            println!("polish round {}: {:.0} mm shorter  {:.1}s", rnd + 1, gain * self.g, t0.elapsed().as_secs_f64());
            if gain < 1.0 {
                break;
            }
        }
        // ---- pull-tight
        let untouched: Vec<bool> = (0..self.nets.len()).map(|n| kept[n] && warm.get(&n) == Some(&self.nets[n].paths)).collect();
        if !self.p.warm.is_empty() {
            println!("warm start: {} kept nets were left untouched", untouched.iter().filter(|&&u| u).count());
        }
        for _ in 0..self.p.smooth {
            for &n in &order {
                if !untouched[n] {
                    self.smooth_net(n);
                }
            }
        }
        println!("pull-tight done  {:.1}s", t0.elapsed().as_secs_f64());
        if self.rn.is_some() {
            for &n in &order {
                self.widen_net(n);
            }
            let mut narrow = 0.0;
            for &n in &order {
                self.set_neck(Some(n));
                let (pieces, _) = self.segs(&self.nets[n].paths, self.nets[n].w);
                for (_, sw, pts) in pieces {
                    if sw < self.nets[n].w - 1e-9 {
                        for k in 1..pts.len() {
                            let ((ax, ay), (bx, by)) = (self.xy(pts[k - 1]), self.xy(pts[k]));
                            narrow += ((ax - bx).powi(2) + (ay - by).powi(2)).sqrt();
                        }
                    }
                }
            }
            println!("neck-down: {:.1} mm of track left at the neck width {} mm", narrow, self.neck_w);
            self.stats.push(("necked_mm".into(), format!("{narrow:.1}")));
        }
        if let Some(gn) = gnd {
            self.gnd_finish(gn);
        }
        let failed: Vec<String> = (0..self.nets.len())
            .filter(|&n| self.nets[n].failed && (order.contains(&n) || self.nets[n].plane.is_some()))
            .map(|n| self.nets[n].name.clone())
            .collect();
        let (mut len, mut nv, mut nseg) = (0.0, 0, 0);
        for &n in &order {
            self.set_neck(Some(n));
            let (pieces, vias) = self.segs(&self.nets[n].paths, self.nets[n].w);
            nv += vias.len();
            for (_, _, pts) in pieces {
                nseg += pts.len().saturating_sub(1);
                for k in 1..pts.len() {
                    let ((ax, ay), (bx, by)) = (self.xy(pts[k - 1]), self.xy(pts[k]));
                    len += ((ax - bx).powi(2) + (ay - by).powi(2)).sqrt();
                }
            }
        }
        let routed = order.len() - failed.len();
        println!(
            "routed {} of {} signal nets, {:.0} mm of track in {} segments, {} vias, failed {:?}, {:.1}s",
            routed, order.len(), len, nseg, nv, failed, t0.elapsed().as_secs_f64()
        );
        self.stats.push(("routed".into(), routed.to_string()));
        self.stats.push(("nets".into(), order.len().to_string()));
        self.stats.push(("signal_mm".into(), format!("{len:.1}")));
        self.stats.push(("signal_vias".into(), nv.to_string()));
        self.stats.push(("signal_segments".into(), nseg.to_string()));
        self.stats.push(("seconds".into(), format!("{:.1}", t0.elapsed().as_secs_f64())));
        let fl: Vec<String> = failed.iter().map(|s| esc(s)).collect();
        self.stats.push(("failed".into(), format!("[{}]", fl.join(","))));
    }

    // ---------------------------------------------------------------- output
    pub fn write(&mut self, out: &str, maskf: &str) {
        if !self.p.save.is_empty() {
            self.save_paths(&self.p.save.clone());
        }
        let mut s = String::new();
        let _ = write!(s, "{{\"grid\":{},\"nx\":{},\"ny\":{},\"via_d\":{},\"via_drill\":{},\"layers\":{},", self.g, self.nx, self.ny, 2.0 * self.via_r, self.via_drill, self.nl);
        let pl: Vec<String> = self.nets.iter().filter_map(|n| n.plane.map(|l| format!("[{},{}]", esc(&n.name), l))).collect();
        let _ = write!(s, "\"planes\":[{}],", pl.join(","));
        s.push_str("\"stats\":{");
        let st: Vec<String> = self.stats.iter().map(|(k, v)| {
            let num = v.parse::<f64>().is_ok() || v.starts_with('[');
            format!("{}:{}", esc(k), if num { v.clone() } else { esc(v) })
        }).collect();
        s.push_str(&st.join(","));
        s.push_str("},\"nets\":[");
        let gnd = self.netidx.get("GND").copied();
        let mut first = true;
        for n in 0..self.nets.len() {
            if self.nets[n].paths.is_empty() && self.nets[n].fan.is_empty() && !self.nets[n].failed {
                continue;
            }
            if !first {
                s.push(',');
            }
            first = false;
            let _ = write!(s, "{{\"name\":{},\"width\":{},\"via_d\":{},\"via_drill\":{},\"group\":{},\"failed\":{},\"tracks\":[", esc(&self.nets[n].name), self.nets[n].w,
                           2.0 * self.nets[n].via_r, self.nets[n].via_drill, self.nets[n].offs.len(), self.nets[n].failed);
            let mut tr = vec![];
            self.set_neck(Some(n));
            let (pieces, vias) = self.segs(&self.nets[n].paths, self.nets[n].w);
            let (mut pieces, mut vias) = (pieces, vias);
            if self.nets[n].offs.len() > 1 {
                // a wide track's layer change: the group of vias, each joined to the track's end on both layers
                // by a short piece as wide as a via pad (all of it inside the disc the router kept clear)
                vias = self.vholes(&vias);
                let (n2, nxi, pw) = (self.n2, self.nx as i32, 2.0 * self.nets[n].via_r);
                for p in &self.nets[n].paths {
                    for k in 1..p.len() {
                        let (la, lb, c) = (p[k - 1] as usize / n2, p[k] as usize / n2, p[k] as usize % n2);
                        if la != lb {
                            for &(i, j) in &self.nets[n].offs {
                                let h = (c as i32 + j * nxi + i) as usize;
                                if h != c {
                                    pieces.push((la, pw, vec![c, h]));
                                    pieces.push((lb, pw, vec![c, h]));
                                }
                            }
                        }
                    }
                }
            }
            if !self.nets[n].fan.is_empty() {
                // the fan-out stubs were laid with the net's neck zone when fan_neck is on (see `fanout`), so they
                // must be written the same way: without it a wide supply class came out at full width between
                // fine-pitch pins (0.6 mm stubs laid as 0.15 mm: 80 clearance faults on the test board)
                self.set_neck(if self.p.fan_neck { Some(n) } else { None });
                let (p2, v2) = self.segs(&self.nets[n].fan, self.nets[n].w);
                pieces.extend(p2);
                vias.extend(v2);
            }
            for (l, sw, pts) in pieces {
                if pts.len() < 2 {
                    continue;
                }
                let ps: Vec<String> = pts.iter().map(|&c| {
                    let (x, y) = self.xy(c);
                    format!("[{x:.4},{y:.4}]")
                }).collect();
                tr.push(format!("{{\"layer\":{},\"w\":{},\"pts\":[{}]}}", l, sw, ps.join(",")));
            }
            s.push_str(&tr.join(","));
            s.push_str("],\"vias\":[");
            let vs: Vec<String> = vias.iter().map(|&c| {
                let (x, y) = self.xy(c);
                format!("[{x:.4},{y:.4}]")
            }).collect();
            s.push_str(&vs.join(","));
            s.push_str("]}");
        }
        s.push_str("],\"stitch\":[");
        let vs: Vec<String> = self.stitch.iter().map(|&c| {
            let (x, y) = self.xy(c as usize);
            format!("[{x:.4},{y:.4}]")
        }).collect();
        s.push_str(&vs.join(","));
        s.push_str("]}\n");
        std::fs::write(out, s).expect("write result");

        // mask for apply_file.py: bit 0 = a ground via fits here, bit 1 = near a pad
        let mut m = vec![0u8; self.n2];
        if let Some(gn) = gnd {
            let hs = std::mem::take(&mut self.nets[gn].hard);
            self.stamp(&hs, -1, true, self.nets[gn].clr);
            self.set_via(Some(gn), false);
            for c in 0..self.n2 {
                if self.via_ok(c, false, true) {
                    m[c] |= 1;
                }
                if (0..self.nl).any(|l| self.padnear[l][c]) {
                    m[c] |= 2;
                }
            }
            self.stamp(&hs, 1, true, self.nets[gn].clr);
            self.nets[gn].hard = hs;
        }
        std::fs::write(maskf, m).expect("write mask");
    }
}
