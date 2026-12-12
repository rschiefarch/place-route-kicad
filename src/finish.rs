// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
//! Gridless finishing step: takes the grid router's result and works on it with exact copper shapes.
//!
//! * Clearances are measured from the real shapes (pad polygons, track capsules, via discs), with no grid
//!   safety margin. Tracks may run at any angle and start at a pad's true centre.
//! * `pull_all`: every track is pulled tight at any angle (string pulling), which shortens it and frees room.
//! * `finish`: each net the grid router left open is routed by a search on a very fine lattice (0.025 mm)
//!   whose every step is checked against the exact shapes. If there is no free path, the search may cross
//!   other nets' tracks at a price; those tracks are taken out and their nets re-joined the same way. If any
//!   of them cannot be re-joined, everything is put back.
//!
//! The lattice only says where a track may bend; nothing is rasterised, so pads and tracks off any grid
//! cost nothing. KiCad's DRC stays the judge of the result.

use crate::geom::*;
use crate::json::J;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

const EPS: f64 = 0.002; // added to every clearance: rounding in the output file (0.1 um) and sampling
const TOL: f64 = 0.02; // two pieces of one net closer than this are joined
const SEED: u32 = 0xF000_0000;
const GUARD: f64 = 0.6; // pulling tight brings no track closer than this to a pad of a poured net (its thermal spokes)

#[derive(Clone)]
pub struct Track {
    pub l: usize,
    pub w: f64,
    pub pts: Vec<(f64, f64)>,
    id: u64,
    items: Vec<u32>,
    moved: bool, // new, or not where the grid router put it
    /// per piece pts[i] -> pts[i+1]: the middle point of the arc it is, or None for a straight piece (empty: all straight)
    pub mid: Vec<Option<(f64, f64)>>,
}

pub struct Net {
    pub name: String,
    pub w: f64,
    pub rip: bool,  // a signal net: the finisher may route it and move its tracks
    pub pour: bool, // a net with an inner plane: its surface pads only need a via
    pub changed: bool,
    field: bool,
    frozen: bool,
    /// may not be pushed aside for the net being connected: an earlier try showed it cannot be re-joined
    bar: bool,
    pads: Vec<usize>,
    pub tracks: Vec<Track>,
    pub vias: Vec<(f64, f64)>,
    via_items: Vec<u32>,
    pub in_result: bool,
    pub open: bool,
    /// this net's via: pad radius and hole (its net class's, from the grid router's result)
    pub via_r: f64,
    pub via_drill: f64,
    /// this net's clearance (its net class's); between two nets the larger one counts
    pub clr: f64,
    /// a wide track whose layer changes are groups of vias: its copper stays exactly as the grid router
    /// laid it (the finisher makes single vias only)
    pub fixed: bool,
}

struct Pad {
    poly: Poly,
    lm: u8,
    x: f64,
    y: f64,
    tht: bool,
}

struct Item {
    sh: Shape,
    net: i32,
    kind: u8, // 0 pad or other fixed copper, 1 track segment, 2 via, 3 drilled hole
    alive: bool,
    #[allow(dead_code)]
    tid: u64,
    extra: f64,
    bb: (f64, f64, f64, f64),
}

pub struct F {
    /// how many ways through other nets `connect` tries for one net (see there)
    pub tries: usize,
    last_fail: Option<usize>,
    pub nets: Vec<Net>,
    pads: Vec<Pad>,
    items: Vec<Item>,
    bins: Vec<Vec<u32>>,
    bnx: usize,
    bny: usize,
    bs: f64,
    infl: f64,
    outline: Poly,
    keep: Vec<(Poly, u8)>,
    iso: (f64, f64, f64, f64),
    clr: f64,  // the Default class's clearance: for copper of no net
    cmax: f64, // the largest clearance of any net
    edge: f64,
    via_r: f64,   // the largest via pad radius on the board
    hole_gap: f64, // between the walls of two drilled holes
    neck: f64,
    pub rl: Vec<usize>, // layers tracks may use
    allm: u8,
    pub h: f64,
    nx: usize,
    ny: usize,
    g: Vec<f32>,
    par: Vec<u32>,
    st: Vec<u8>,
    vst: Vec<u8>,
    touched: Vec<u32>,
    vtouched: Vec<u32>,
    next_id: u64,
    pub max_exp: usize,
    /// no search is begun or carried on after this moment (finish secs=); None: no limit
    pub deadline: Option<std::time::Instant>,
    pub soft_price: f64,
    pub via_cost: f64,
    pub log: bool,
    loaded_vias: Vec<usize>,
}

fn poly_of(j: &J) -> Poly {
    Poly::new(j.a().iter().map(|p| (p.a()[0].f(), p.a()[1].f())).collect())
}

fn d2(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

fn proj(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let l2 = dx * dx + dy * dy;
    let t = if l2 == 0.0 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / l2).clamp(0.0, 1.0) };
    (a.0 + t * dx, a.1 + t * dy)
}

/// The circle through three points: (centre, radius).
fn circ3(a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> Option<((f64, f64), f64)> {
    let d = 2.0 * (a.0 * (b.1 - c.1) + b.0 * (c.1 - a.1) + c.0 * (a.1 - b.1));
    if d.abs() < 1e-12 {
        return None;
    }
    let (a2, b2, c2) = (a.0 * a.0 + a.1 * a.1, b.0 * b.0 + b.1 * b.1, c.0 * c.0 + c.1 * c.1);
    let ux = (a2 * (b.1 - c.1) + b2 * (c.1 - a.1) + c2 * (a.1 - b.1)) / d;
    let uy = (a2 * (c.0 - b.0) + b2 * (a.0 - c.0) + c2 * (b.0 - a.0)) / d;
    Some(((ux, uy), d2((ux, uy), a)))
}

/// Points along the arc from a through m to b, close enough together that the chords leave the arc by
/// under a micron.
fn arc_pts(a: (f64, f64), m: (f64, f64), b: (f64, f64)) -> Vec<(f64, f64)> {
    let Some((c, r)) = circ3(a, m, b) else { return vec![a, b] };
    let ang = |p: (f64, f64)| (p.1 - c.1).atan2(p.0 - c.0);
    let (a0, am) = (ang(a), ang(m));
    let two_pi = 2.0 * std::f64::consts::PI;
    let norm = |x: f64| ((x % two_pi) + two_pi) % two_pi;
    // direction: the way round from a that meets m before b
    let (dm, db) = (norm(am - a0), norm(ang(b) - a0));
    let sweep = if dm < db { db } else { db - two_pi };
    let step = 2.0 * (1.0 - 0.001 / r).clamp(-1.0, 1.0).acos();
    let k = (sweep.abs() / step.max(1e-3)).ceil().max(1.0) as usize;
    (0..=k).map(|i| if i == 0 { a } else if i == k { b } else { let t = a0 + sweep * i as f64 / k as f64; (c.0 + r * t.cos(), c.1 + r * t.sin()) }).collect()
}

impl Track {
    /// The track as straight pieces only: arcs become short chords.
    pub fn chords(&self) -> Vec<(f64, f64)> {
        if self.mid.is_empty() {
            return self.pts.clone();
        }
        let mut out = vec![self.pts[0]];
        for k in 1..self.pts.len() {
            match self.mid[k - 1] {
                Some(m) => out.extend(arc_pts(self.pts[k - 1], m, self.pts[k]).into_iter().skip(1)),
                None => out.push(self.pts[k]),
            }
        }
        out
    }
}

struct Uf(Vec<usize>);
impl Uf {
    fn find(&mut self, mut a: usize) -> usize {
        while self.0[a] != a {
            self.0[a] = self.0[self.0[a]];
            a = self.0[a];
        }
        a
    }
    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a] = b;
        }
    }
}

/// One piece of a net's own copper, for the search: where it may start and where it may end.
struct Own {
    sh: Shape,
    comp: usize,
    kind: u8, // 0 pad, 1 track centre line, 2 via
    c: (f64, f64),
}

impl F {
    pub fn new(prob: &J, res: &J, h: f64) -> F {
        let ru = prob.get("rules");
        let clr = ru.get("clr").f();
        let via_r = ru.get("via_d").f() / 2.0;
        let via_drill = ru.get("via_drill").f();
        let hole_clr = match ru.get("hole_clr") {
            J::Num(v) => *v,
            _ => 0.25,
        };
        let iv: Vec<f64> = ru.get("iso").a().iter().map(|v| v.f()).collect();
        let outline = poly_of(prob.get("outline"));
        let nl = prob.get("layers").f() as usize;
        let allm = ((1u32 << nl) - 1) as u8;
        let lmask = |j: &J| j.a().iter().fold(0u8, |m, v| m | (1 << v.f() as usize));
        let mut planes = vec![false; nl];
        let mut nets: Vec<Net> = vec![];
        let mut idx = std::collections::HashMap::new();
        let mut maxw: f64 = 0.0;
        let (mut maxvr, mut cmax) = (via_r, clr);
        for nj in prob.get("nets").a() {
            let nvr = match nj.get("via_d") { J::Num(v) if *v > 0.0 => *v / 2.0, _ => via_r };
            let nvd = match nj.get("via_drill") { J::Num(v) if *v > 0.0 => *v, _ => via_drill };
            let nclr = match nj.get("clr") { J::Num(v) if *v > 0.0 => *v, _ => clr };
            maxvr = maxvr.max(nvr);
            cmax = cmax.max(nclr);
            let name = nj.get("name").s().to_string();
            let pl = nj.get("plane").f();
            if pl >= 0.0 {
                planes[pl as usize] = true;
            }
            let w = nj.get("width").f();
            maxw = maxw.max(w);
            idx.insert(name.clone(), nets.len());
            nets.push(Net {
                rip: pl < 0.0 && name != "GND" && !nj.get("skip").b(),
                name,
                w,
                pour: !nj.get("skip").b() && pl >= 0.0,
                changed: false,
                field: nj.get("field").b(),
                frozen: false,
                bar: false,
                pads: vec![],
                tracks: vec![],
                vias: vec![],
                via_items: vec![],
                in_result: false,
                open: false,
                via_r: nvr,
                via_drill: nvd,
                clr: nclr,
                fixed: false,
            });
        }
        let rl: Vec<usize> = (0..nl).filter(|&l| !planes[l]).collect();
        let bs = 0.5;
        let (bnx, bny) = ((outline.x1 / bs).ceil() as usize + 2, (outline.y1 / bs).ceil() as usize + 2);
        let (nx, ny) = ((outline.x1 / h).ceil() as usize + 1, (outline.y1 / h).ceil() as usize + 1);
        let nn = nx * ny * rl.len();
        let mut f = F {
            nets,
            pads: vec![],
            items: vec![],
            bins: vec![vec![]; bnx * bny],
            bnx,
            bny,
            bs,
            infl: (cmax + maxvr.max(maxw / 2.0) + 0.05).max(GUARD + 0.1),
            outline,
            keep: prob.get("keepouts").a().iter().map(|k| (poly_of(k.get("poly")), lmask(k.get("layers")))).collect(),
            iso: (iv[0], iv[1], iv[2], iv[3]),
            clr,
            cmax,
            edge: ru.get("edge").f(),
            via_r: maxvr,
            hole_gap: 0.25 + 0.02,
            neck: match ru.get("neck") {
                J::Num(v) => *v,
                _ => 0.0,
            },
            rl,
            allm,
            h,
            nx,
            ny,
            g: vec![f32::INFINITY; nn],
            par: vec![0; nn],
            st: vec![0; nn],
            vst: vec![0; nx * ny],
            touched: vec![],
            vtouched: vec![],
            next_id: 1,
            max_exp: 6_000_000,
            deadline: None,
            tries: 8,
            last_fail: None,
            soft_price: 30.0,
            via_cost: 1.5,
            log: true,
            loaded_vias: vec![],
        };
        for hj in prob.get("holes").a() {
            let (x, y) = (hj.get("x").f(), hj.get("y").f());
            let sh = Shape::Cap { ax: x, ay: y, bx: x, by: y, r: hj.get("r").f(), lm: allm };
            f.add_item(sh, -1, 3, 0, (hole_clr - clr).max(0.0));
        }
        for pj in prob.get("pads").a() {
            let poly = poly_of(pj.get("poly"));
            let lm = lmask(pj.get("layers"));
            let net = match idx.get(pj.get("net").s()) {
                Some(&n) => n as i32,
                None => -1,
            };
            if net >= 0 {
                f.nets[net as usize].pads.push(f.pads.len());
            }
            f.pads.push(Pad { poly: poly.clone(), lm, x: pj.get("x").f(), y: pj.get("y").f(), tht: pj.get("tht").b() });
            f.add_item(Shape::Pg { p: poly, lm }, net, 0, 0, 0.0);
        }
        for nj in res.get("nets").a() {
            let Some(&n) = idx.get(nj.get("name").s()) else { continue };
            f.nets[n].in_result = true;
            if let J::Num(v) = nj.get("group") { f.nets[n].fixed = *v > 1.0; }
            for tj in nj.get("tracks").a() {
                let pts: Vec<(f64, f64)> = tj.get("pts").a().iter().map(|p| (p.a()[0].f(), p.a()[1].f())).collect();
                let w = match tj.get("w") {
                    J::Num(v) => *v,
                    _ => f.nets[n].w,
                };
                f.add_track(n, tj.get("layer").f() as usize, w, pts);
            }
            for vj in nj.get("vias").a() {
                f.add_via(n, (vj.a()[0].f(), vj.a()[1].f()));
            }
        }
        // the ground stitching vias are fixed copper
        if let Some(&gn) = idx.get("GND") {
            for vj in res.get("stitch").a() {
                let (x, y) = (vj.a()[0].f(), vj.a()[1].f());
                let r = f.nets[gn].via_r;
                f.add_item(Shape::Cap { ax: x, ay: y, bx: x, by: y, r, lm: allm }, gn as i32, 2, 0, 0.0);
            }
        }
        for n in 0..f.nets.len() {
            if f.nets[n].rip && !f.nets[n].fixed {
                f.normalise(n);
            }
            for t in f.nets[n].tracks.iter_mut() {
                t.moved = false;
            }
            f.nets[n].changed = false;
        }
        f.loaded_vias = f.nets.iter().map(|n| n.vias.len()).collect();
        f
    }

    // ---------------------------------------------------------------- shape index
    fn add_item(&mut self, sh: Shape, net: i32, kind: u8, tid: u64, extra: f64) -> u32 {
        let id = self.items.len() as u32;
        let b = sh.bbox();
        let q = self.infl + extra;
        let (i0, i1) = ((((b.0 - q) / self.bs).floor().max(0.0)) as usize, (((b.2 + q) / self.bs).floor().max(0.0) as usize).min(self.bnx - 1));
        let (j0, j1) = ((((b.1 - q) / self.bs).floor().max(0.0)) as usize, (((b.3 + q) / self.bs).floor().max(0.0) as usize).min(self.bny - 1));
        for j in j0..=j1.max(j0).min(self.bny - 1) {
            for i in i0..=i1.max(i0).min(self.bnx - 1) {
                if i < self.bnx && j < self.bny {
                    self.bins[j * self.bnx + i].push(id);
                }
            }
        }
        self.items.push(Item { sh, net, kind, alive: true, tid, extra, bb: (b.0 - q, b.1 - q, b.2 + q, b.3 + q) });
        id
    }

    fn index_track(&mut self, n: usize, t: usize) {
        let (l, w, id) = (self.nets[n].tracks[t].l, self.nets[n].tracks[t].w, self.nets[n].tracks[t].id);
        let pts = self.nets[n].tracks[t].chords();
        let mut ids = vec![];
        for k in 1..pts.len() {
            let sh = Shape::Cap { ax: pts[k - 1].0, ay: pts[k - 1].1, bx: pts[k].0, by: pts[k].1, r: w / 2.0, lm: 1 << l };
            ids.push(self.add_item(sh, n as i32, 1, id, 0.0));
        }
        self.nets[n].tracks[t].items = ids;
    }

    fn unindex_track(&mut self, n: usize, t: usize) {
        for id in std::mem::take(&mut self.nets[n].tracks[t].items) {
            self.items[id as usize].alive = false;
        }
    }

    fn add_track(&mut self, n: usize, l: usize, w: f64, pts: Vec<(f64, f64)>) {
        if pts.len() < 2 {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.nets[n].tracks.push(Track { l, w, pts, id, items: vec![], moved: true, mid: vec![] });
        let t = self.nets[n].tracks.len() - 1;
        self.index_track(n, t);
    }

    fn remove_track(&mut self, n: usize, t: usize) {
        self.unindex_track(n, t);
        self.nets[n].tracks.remove(t);
    }

    fn add_via(&mut self, n: usize, p: (f64, f64)) {
        let id = self.add_item(Shape::Cap { ax: p.0, ay: p.1, bx: p.0, by: p.1, r: self.nets[n].via_r, lm: self.allm }, n as i32, 2, 0, 0.0);
        self.nets[n].vias.push(p);
        self.nets[n].changed = true;
        self.nets[n].via_items.push(id);
    }

    fn remove_via(&mut self, n: usize, v: usize) {
        let id = self.nets[n].via_items.remove(v);
        self.items[id as usize].alive = false;
        self.nets[n].vias.remove(v);
        self.nets[n].changed = true;
    }

    fn snapshot(&self, n: usize) -> (Vec<Track>, Vec<(f64, f64)>) {
        (self.nets[n].tracks.clone(), self.nets[n].vias.clone())
    }

    fn restore(&mut self, n: usize, s: (Vec<Track>, Vec<(f64, f64)>)) {
        while !self.nets[n].tracks.is_empty() {
            let t = self.nets[n].tracks.len() - 1;
            self.remove_track(n, t);
        }
        while !self.nets[n].vias.is_empty() {
            let v = self.nets[n].vias.len() - 1;
            self.remove_via(n, v);
        }
        for t in s.0 {
            self.add_track(n, t.l, t.w, t.pts);
        }
        for v in s.1 {
            self.add_via(n, v);
        }
    }

    // ---------------------------------------------------------------- exact clearance
    /// May copper of radius r (a track's half width, a via's radius) of net `net` sit at (x, y) on layer l?
    /// False: fixed copper, the board edge or a keep-out is in the way. Tracks and vias of other signal nets
    /// in the way are listed in `soft` when one is given, and count as fixed otherwise.
    fn probe(&self, x: f64, y: f64, r: f64, l: usize, net: usize, mut soft: Option<&mut Vec<u32>>) -> bool {
        if !self.outline.contains(x, y) || self.outline.edge_dist(x, y) < self.edge + r {
            return false;
        }
        for (p, lm) in &self.keep {
            if lm & (1 << l) != 0 && p.dist(x, y) < r {
                return false;
            }
        }
        if !self.nets[net].field {
            let dx = (self.iso.0 - x).max(x - self.iso.2).max(0.0);
            let dy = (self.iso.1 - y).max(y - self.iso.3).max(0.0);
            if (dx * dx + dy * dy).sqrt() < r {
                return false;
            }
        }
        let b = ((y / self.bs) as usize).min(self.bny - 1) * self.bnx + ((x / self.bs) as usize).min(self.bnx - 1);
        for &id in &self.bins[b] {
            let it = &self.items[id as usize];
            if !it.alive || it.net == net as i32 || it.sh.lm() & (1 << l) == 0 {
                continue;
            }
            if x < it.bb.0 || x > it.bb.2 || y < it.bb.1 || y > it.bb.3 {
                continue;
            }
            let c = self.nets[net].clr.max(if it.net >= 0 { self.nets[it.net as usize].clr } else { self.clr });
            if it.sh.dist(x, y) < r + c + it.extra {
                let can = (it.kind == 1 || it.kind == 2) && it.net >= 0 && self.nets[it.net as usize].rip && !self.nets[it.net as usize].fixed && !self.nets[it.net as usize].frozen && !self.nets[it.net as usize].bar;
                match (&mut soft, can) {
                    (Some(v), true) => v.push(id),
                    _ => return false,
                }
            }
        }
        true
    }

    /// A via of net `net` at (x, y): its disc on every track layer, the spacing between drilled holes, and
    /// no via on a surface-mount pad.
    fn via_probe(&self, x: f64, y: f64, net: usize, mut soft: Option<&mut Vec<u32>>) -> bool {
        for &l in &self.rl {
            if !self.probe(x, y, self.nets[net].via_r + EPS, l, net, soft.as_deref_mut()) {
                return false;
            }
        }
        let b = ((y / self.bs) as usize).min(self.bny - 1) * self.bnx + ((x / self.bs) as usize).min(self.bnx - 1);
        for &id in &self.bins[b] {
            let it = &self.items[id as usize];
            if !it.alive {
                continue;
            }
            if it.kind == 2 {
                if let Shape::Cap { ax, ay, .. } = it.sh {
                    let d = d2((x, y), (ax, ay));
                    // a via of this net already at this very spot is simply used
                    let mine = d <= 1e-6 && it.net == net as i32 && self.nets[net].vias.iter().any(|&v| d2(v, (x, y)) < 1e-6);
                    let other = if it.net >= 0 { self.nets[it.net as usize].via_drill } else { self.nets[net].via_drill };
                    if d < (self.nets[net].via_drill + other) / 2.0 + self.hole_gap && !mine {
                        let can = it.net >= 0 && it.net != net as i32 && self.nets[it.net as usize].rip && !self.nets[it.net as usize].fixed && !self.nets[it.net as usize].frozen && !self.nets[it.net as usize].bar;
                        match (&mut soft, can) {
                            (Some(v), true) => v.push(id),
                            _ => return false,
                        }
                    }
                }
            }
        }
        for &p in &self.nets[net].pads {
            let pd = &self.pads[p];
            if !pd.tht && pd.poly.dist(x, y) < self.nets[net].via_r {
                return false;
            }
        }
        true
    }

    /// Distance from the point to the nearest pad of a poured net (ground, a plane net) on layer l, if it
    /// is within reach of the index; such pads need room around them for their thermal spokes.
    fn pour_gap(&self, x: f64, y: f64, l: usize) -> f64 {
        let b = ((y / self.bs) as usize).min(self.bny - 1) * self.bnx + ((x / self.bs) as usize).min(self.bnx - 1);
        let mut d = f64::MAX;
        for &id in &self.bins[b] {
            let it = &self.items[id as usize];
            if it.kind == 0 && it.net >= 0 && !self.nets[it.net as usize].rip && it.sh.lm() & (1 << l) != 0 {
                d = d.min(it.sh.dist(x, y));
            }
        }
        d
    }

    fn path_gap(&self, pts: &[(f64, f64)], l: usize) -> f64 {
        let mut d = f64::MAX;
        for s in pts.windows(2) {
            let k = (d2(s[0], s[1]) / 0.05).ceil().max(1.0) as usize;
            for i in 0..=k {
                let t = i as f64 / k as f64;
                d = d.min(self.pour_gap(s[0].0 + t * (s[1].0 - s[0].0), s[0].1 + t * (s[1].1 - s[0].1), l));
            }
        }
        d
    }

    fn seg_clear(&self, a: (f64, f64), b: (f64, f64), r: f64, l: usize, net: usize) -> bool {
        let len = d2(a, b);
        let k = (len / 0.02).ceil().max(1.0) as usize;
        for i in 0..=k {
            let t = i as f64 / k as f64;
            if !self.probe(a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1), r, l, net, None) {
                return false;
            }
        }
        true
    }

    // ---------------------------------------------------------------- what is joined to what
    /// The net's pads, tracks and vias grouped into joined pieces: (piece of each pad, of each track, of each
    /// via, number of pieces that hold a pad, the pieces as a list of own shapes).
    fn comps(&self, n: usize) -> (Vec<usize>, Vec<usize>, Vec<usize>, usize) {
        let net = &self.nets[n];
        let (np, nt, nv) = (net.pads.len(), net.tracks.len(), net.vias.len());
        let mut uf = Uf((0..np + nt + nv).collect());
        for (ti, t) in net.tracks.iter().enumerate() {
            for (pi, &p) in net.pads.iter().enumerate() {
                let pd = &self.pads[p];
                if pd.lm & (1 << t.l) == 0 {
                    continue;
                }
                let hit = t.pts.iter().any(|q| pd.poly.dist(q.0, q.1) < 0.005)
                    || t.pts.windows(2).any(|s| seg_dist(pd.x, pd.y, s[0].0, s[0].1, s[1].0, s[1].1) < 0.01);
                if hit {
                    uf.join(pi, np + ti);
                }
            }
            for (ui, u) in net.tracks.iter().enumerate() {
                if ui <= ti || u.l != t.l {
                    continue;
                }
                let near = |a: &Track, b: &Track| a.pts.iter().any(|q| b.pts.windows(2).any(|s| seg_dist(q.0, q.1, s[0].0, s[0].1, s[1].0, s[1].1) < TOL));
                if near(t, u) || near(u, t) {
                    uf.join(np + ti, np + ui);
                }
            }
            for (vi, &v) in net.vias.iter().enumerate() {
                if t.pts.iter().any(|&q| d2(q, v) < TOL) {
                    uf.join(np + ti, np + nt + vi);
                }
            }
        }
        for (vi, &v) in net.vias.iter().enumerate() {
            for (pi, &p) in net.pads.iter().enumerate() {
                if self.pads[p].poly.dist(v.0, v.1) < 0.005 {
                    uf.join(pi, np + nt + vi);
                }
            }
            for (wi, &w) in net.vias.iter().enumerate() {
                if wi > vi && d2(v, w) < TOL {
                    uf.join(np + nt + vi, np + nt + wi);
                }
            }
        }
        let all: Vec<usize> = (0..np + nt + nv).map(|k| uf.find(k)).collect();
        let mut roots: Vec<usize> = all[..np].to_vec();
        roots.sort();
        roots.dedup();
        (all[..np].to_vec(), all[np..np + nt].to_vec(), all[np + nt..].to_vec(), roots.len())
    }

    pub fn is_open(&self, n: usize) -> bool {
        self.nets[n].pads.len() > 1 && self.comps(n).3 > 1
    }

    /// Cut the net's tracks at every point where another track, a via or a pad joins them, so each track
    /// runs from one join to the next and can be moved or removed on its own.
    fn normalise(&mut self, n: usize) {
        let old: Vec<Track> = self.nets[n].tracks.clone();
        while !self.nets[n].tracks.is_empty() {
            let t = self.nets[n].tracks.len() - 1;
            self.remove_track(n, t);
        }
        let vias = self.nets[n].vias.clone();
        let pads: Vec<usize> = self.nets[n].pads.clone();
        let mut out: Vec<(usize, f64, Vec<(f64, f64)>)> = vec![];
        for (ti, t) in old.iter().enumerate() {
            // points of other pieces that touch this track
            let mut joins: Vec<(f64, f64)> = vias.clone();
            for (ui, u) in old.iter().enumerate() {
                if ui != ti && u.l == t.l {
                    joins.push(u.pts[0]);
                    joins.push(*u.pts.last().unwrap());
                }
            }
            let mut pts: Vec<(f64, f64)> = vec![t.pts[0]];
            let mut cut: Vec<bool> = vec![false];
            for k in 1..t.pts.len() {
                let (a, b) = (t.pts[k - 1], t.pts[k]);
                let mut mids: Vec<(f64, (f64, f64))> = vec![];
                for &j in &joins {
                    if seg_dist(j.0, j.1, a.0, a.1, b.0, b.1) < TOL && d2(j, a) > TOL && d2(j, b) > TOL {
                        let q = proj(j, a, b);
                        mids.push((d2(a, q), q));
                    }
                }
                mids.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
                for (_, q) in mids {
                    if d2(*pts.last().unwrap(), q) > 1e-6 {
                        pts.push(q);
                        cut.push(true);
                    }
                }
                pts.push(b);
                let inpad = pads.iter().any(|&p| self.pads[p].lm & (1 << t.l) != 0 && self.pads[p].poly.dist(b.0, b.1) < 0.005);
                cut.push(joins.iter().any(|&j| d2(j, b) < TOL) || inpad);
            }
            let mut cur = vec![pts[0]];
            for k in 1..pts.len() {
                cur.push(pts[k]);
                if cut[k] && k + 1 < pts.len() {
                    out.push((t.l, t.w, std::mem::replace(&mut cur, vec![pts[k]])));
                }
            }
            out.push((t.l, t.w, cur));
        }
        for (l, w, pts) in out {
            self.add_track(n, l, w, pts);
        }
    }

    /// Remove dead ends: tracks with a free end, vias that join nothing.
    fn prune(&mut self, n: usize) {
        loop {
            let mut changed = false;
            let mut t = 0;
            while t < self.nets[n].tracks.len() {
                let tr = &self.nets[n].tracks[t];
                let ends = [tr.pts[0], *tr.pts.last().unwrap()];
                let l = tr.l;
                let held = |e: (f64, f64)| {
                    self.nets[n].pads.iter().any(|&p| self.pads[p].lm & (1 << l) != 0 && self.pads[p].poly.dist(e.0, e.1) < 0.005)
                        || self.nets[n].vias.iter().any(|&v| d2(v, e) < TOL)
                        || self.nets[n].tracks.iter().enumerate().any(|(ui, u)| ui != t && u.l == l && u.pts.windows(2).any(|s| seg_dist(e.0, e.1, s[0].0, s[0].1, s[1].0, s[1].1) < TOL))
                };
                if !held(ends[0]) || !held(ends[1]) {
                    self.remove_track(n, t);
                    changed = true;
                } else {
                    t += 1;
                }
            }
            let mut v = 0;
            while v < self.nets[n].vias.len() {
                let p = self.nets[n].vias[v];
                let mut lm = 0u8;
                for tr in &self.nets[n].tracks {
                    if d2(tr.pts[0], p) < TOL || d2(*tr.pts.last().unwrap(), p) < TOL {
                        lm |= 1 << tr.l;
                    }
                }
                for &q in &self.nets[n].pads {
                    if self.pads[q].poly.dist(p.0, p.1) < 0.005 {
                        lm |= self.pads[q].lm;
                    }
                }
                if lm.count_ones() < 2 {
                    self.remove_via(n, v);
                    changed = true;
                } else {
                    v += 1;
                }
            }
            if !changed {
                break;
            }
        }
    }

    // ---------------------------------------------------------------- pull tight at any angle
    fn pull_track(&mut self, n: usize, t: usize) {
        let (l, w) = (self.nets[n].tracks[t].l, self.nets[n].tracks[t].w);
        let pts = self.nets[n].tracks[t].pts.clone();
        if pts.len() < 3 {
            return;
        }
        let r = w / 2.0 + EPS;
        // no closer to a poured net's pad than the track already runs, or than the guard distance
        let lim = self.path_gap(&pts, l).min(GUARD + w / 2.0) - 1e-6;
        let mut out = vec![pts[0]];
        let mut a = 0;
        while a + 1 < pts.len() {
            let mut b = pts.len() - 1;
            while b > a + 1 && !(self.seg_clear(pts[a], pts[b], r, l, n) && self.path_gap(&[pts[a], pts[b]], l) >= lim) {
                b -= 1;
            }
            out.push(pts[b]);
            a = b;
        }
        if out.len() < pts.len() {
            self.unindex_track(n, t);
            self.nets[n].tracks[t].pts = out;
            self.nets[n].tracks[t].moved = true;
            self.index_track(n, t);
        }
    }

    pub fn pull_net(&mut self, n: usize) {
        for t in 0..self.nets[n].tracks.len() {
            self.pull_track(n, t);
        }
    }

    pub fn pull_all(&mut self) {
        for n in 0..self.nets.len() {
            if self.nets[n].rip && !self.nets[n].fixed {
                self.pull_net(n);
            }
        }
    }

    /// Round the corners of every signal track into arcs that touch both straight pieces, as large as fits:
    /// up to `rmax`, never using more than half of a piece shared with the next corner, and only where the
    /// arc keeps every clearance. This is the last step: nothing else may change a track afterwards.
    pub fn round_all(&mut self, rmax: f64) -> (usize, usize) {
        let (mut corners, mut done) = (0, 0);
        for n in 0..self.nets.len() {
            if !self.nets[n].rip || self.nets[n].fixed {
                continue;
            }
            for t in 0..self.nets[n].tracks.len() {
                let (l, w) = (self.nets[n].tracks[t].l, self.nets[n].tracks[t].w);
                let pts = self.nets[n].tracks[t].pts.clone();
                if pts.len() < 3 || !self.nets[n].tracks[t].mid.is_empty() {
                    continue;
                }
                let r = w / 2.0 + EPS;
                let lim = self.path_gap(&pts, l).min(GUARD + w / 2.0) - 1e-6;
                self.unindex_track(n, t);
                let mut out: Vec<(f64, f64)> = vec![pts[0]];
                let mut mid: Vec<Option<(f64, f64)>> = vec![];
                let last = pts.len() - 1;
                for k in 1..last {
                    corners += 1;
                    let (a, p, b) = (pts[k - 1], pts[k], pts[k + 1]);
                    let (la, lb) = (d2(a, p), d2(b, p));
                    let (u, v) = (((a.0 - p.0) / la, (a.1 - p.1) / la), ((b.0 - p.0) / lb, (b.1 - p.1) / lb));
                    let cosphi = (u.0 * v.0 + u.1 * v.1).clamp(-1.0, 1.0);
                    let half = cosphi.acos() / 2.0; // half the angle between the two pieces
                    let bis = (u.0 + v.0, u.1 + v.1);
                    let bl = (bis.0 * bis.0 + bis.1 * bis.1).sqrt();
                    let mut laid = false;
                    if bl > 1e-6 && half > 0.05 && half < 1.52 {
                        let bis = (bis.0 / bl, bis.1 / bl);
                        let room = (if k == 1 { 0.9 } else { 0.49 } * la).min(if k + 1 == last { 0.9 } else { 0.49 } * lb);
                        let mut rad = rmax.min(room * half.tan());
                        for _ in 0..5 {
                            if rad < 0.05 {
                                break;
                            }
                            let tl = rad / half.tan();
                            if tl < 0.1 {
                                // A scrap of an arc on a very short piece (seen: 0.05 mm into a via) is no gain,
                                // and KiCad's check reports such an arc as a track with an unconnected end.
                                break;
                            }
                            let (t1, t2) = ((p.0 + u.0 * tl, p.1 + u.1 * tl), (p.0 + v.0 * tl, p.1 + v.1 * tl));
                            let cd = rad / half.sin();
                            let m = (p.0 + bis.0 * (cd - rad), p.1 + bis.1 * (cd - rad));
                            let ap = arc_pts(t1, m, t2);
                            let ok = ap.windows(2).all(|s| self.seg_clear(s[0], s[1], r, l, n)) && self.path_gap(&ap, l) >= lim;
                            if ok {
                                out.push(t1);
                                mid.push(None);
                                out.push(t2);
                                mid.push(Some(m));
                                laid = true;
                                done += 1;
                                break;
                            }
                            rad *= 0.5;
                        }
                    }
                    if !laid {
                        out.push(p);
                        mid.push(None);
                    }
                }
                out.push(pts[last]);
                mid.push(None);
                if mid.iter().any(|m| m.is_some()) {
                    self.nets[n].tracks[t].pts = out;
                    self.nets[n].tracks[t].mid = mid;
                    self.nets[n].tracks[t].moved = true;
                }
                self.index_track(n, t);
            }
        }
        (corners, done)
    }

    pub fn totals(&self) -> (f64, usize, usize) {
        let (mut len, mut seg, mut via) = (0.0, 0, 0);
        for net in self.nets.iter().filter(|n| n.rip) {
            for t in &net.tracks {
                seg += t.pts.len() - 1;
                len += t.chords().windows(2).map(|s| d2(s[0], s[1])).sum::<f64>();
            }
            via += net.vias.len();
        }
        (len, seg, via)
    }

    // ---------------------------------------------------------------- the search
    fn xy(&self, c: usize) -> (f64, f64, usize) {
        let n2 = self.nx * self.ny;
        let (li, k) = (c / n2, c % n2);
        ((k % self.nx) as f64 * self.h, (k / self.nx) as f64 * self.h, li)
    }

    /// 1 free, 2 blocked by fixed copper, 3 only other signal nets' tracks in the way
    fn state(&mut self, c: usize, r: f64, net: usize, scr: &mut Vec<u32>) -> u8 {
        let s = self.st[c] & 7;
        if s != 0 {
            return s;
        }
        let (x, y, li) = self.xy(c);
        scr.clear();
        let ok = self.probe(x, y, r, self.rl[li], net, Some(scr));
        let s = if !ok { 2 } else if scr.is_empty() { 1 } else { 3 };
        if self.st[c] == 0 {
            self.touched.push(c as u32);
        }
        self.st[c] |= s;
        s
    }

    fn vstate(&mut self, k: usize, net: usize, scr: &mut Vec<u32>) -> u8 {
        if self.vst[k] != 0 {
            return self.vst[k];
        }
        let (x, y) = ((k % self.nx) as f64 * self.h, (k / self.nx) as f64 * self.h);
        scr.clear();
        let ok = self.via_probe(x, y, net, Some(scr));
        let s = if !ok { 2 } else if scr.is_empty() { 1 } else { 3 };
        self.vst[k] = s;
        self.vtouched.push(k as u32);
        s
    }

    /// Join piece `src` of net n to any other piece. Returns the path as points (x, y, layer index) and the
    /// items (other nets' tracks and vias) it runs through, which is empty unless `soft`.
    fn search(&mut self, n: usize, own: &[Own], src: usize, soft: bool, fan: bool) -> Option<(Vec<(f64, f64, usize)>, Vec<u32>)> {
        let (h, nx, ny) = (self.h, self.nx, self.ny);
        let n2 = nx * ny;
        let r = self.nets[n].w / 2.0 + EPS;
        let rl = self.rl.clone();
        let mut scr: Vec<u32> = vec![];
        // where it may start
        let mut seeds: Vec<(f64, f64, usize)> = vec![];
        let mut tp: Vec<(f64, f64)> = vec![];
        for o in own {
            let mut pts: Vec<(f64, f64)> = vec![];
            match &o.sh {
                Shape::Cap { ax, ay, bx, by, .. } if o.kind == 1 => {
                    let len = d2((*ax, *ay), (*bx, *by));
                    let k = (len / if o.comp == src { 0.1 } else { 0.4 }).ceil().max(1.0) as usize;
                    for i in 0..=k {
                        let t = i as f64 / k as f64;
                        pts.push((ax + t * (bx - ax), ay + t * (by - ay)));
                    }
                }
                _ => pts.push(o.c),
            }
            if o.comp == src {
                for (li, &l) in rl.iter().enumerate() {
                    if o.sh.lm() & (1 << l) != 0 {
                        seeds.extend(pts.iter().map(|p| (p.0, p.1, li)));
                    }
                }
            } else {
                tp.extend(pts);
            }
        }
        if seeds.is_empty() || (tp.is_empty() && !fan) {
            return None;
        }
        let hfun = |x: f64, y: f64| if fan { 0.0 } else { tp.iter().map(|&q| d2((x, y), q)).fold(f64::MAX, f64::min) };
        let mut heap: BinaryHeap<Reverse<(u32, u32)>> = BinaryHeap::new();
        for (si, &(sx, sy, li)) in seeds.iter().enumerate() {
            let (i0, j0) = ((sx / h).floor() as usize, (sy / h).floor() as usize);
            for (di, dj) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (i, j) = (i0 + di, j0 + dj);
                if i >= nx || j >= ny {
                    continue;
                }
                let c = li * n2 + j * nx + i;
                let s = self.state(c, r, n, &mut scr);
                if s == 2 || (s == 3 && !soft) {
                    continue;
                }
                let g = d2((sx, sy), (i as f64 * h, j as f64 * h)) as f32;
                if g < self.g[c] {
                    if self.g[c] == f32::INFINITY && self.st[c] == 0 {
                        self.touched.push(c as u32);
                    }
                    self.g[c] = g;
                    self.par[c] = SEED + si as u32;
                    heap.push(Reverse((((g as f64 + hfun(i as f64 * h, j as f64 * h)) as f32).to_bits(), c as u32)));
                }
            }
        }
        if std::env::var("FINISH_DEBUG").is_ok() {
            println!("    {} soft={}: {} seeds, {} admitted, {} target points; first seed {:?}", self.nets[n].name, soft, seeds.len(), heap.len(), tp.len(), seeds[0]);
        }
        let mut found: Option<(usize, (f64, f64))> = None;
        let mut pops = 0usize;
        while let Some(Reverse((_, c))) = heap.pop() {
            let c = c as usize;
            if self.st[c] & 8 != 0 {
                continue;
            }
            self.st[c] |= 8;
            pops += 1;
            if pops > self.max_exp || (pops % 4096 == 0 && self.deadline.is_some_and(|d| std::time::Instant::now() > d)) {
                break;
            }
            let (x, y, li) = self.xy(c);
            let l = rl[li];
            // fan-out: any spot where a via fits will do
            if fan {
                let k = c % n2;
                let vs = self.vstate(k, n, &mut scr);
                if vs == 1 || (vs == 3 && soft) {
                    found = Some((c, (x, y)));
                    break;
                }
            }
            // arrived at another piece of the net?
            for o in own {
                if o.comp == src || o.sh.lm() & (1 << l) == 0 {
                    continue;
                }
                let hit = match (&o.sh, o.kind) {
                    (Shape::Pg { p, .. }, _) => p.contains(x, y),
                    (Shape::Cap { ax, ay, bx, by, .. }, _) => seg_dist(x, y, *ax, *ay, *bx, *by) < 0.75 * h,
                };
                if hit {
                    let end = match (&o.sh, o.kind) {
                        (Shape::Cap { ax, ay, bx, by, .. }, 1) => proj((x, y), (*ax, *ay), (*bx, *by)),
                        _ => o.c,
                    };
                    found = Some((c, end));
                    break;
                }
            }
            if found.is_some() {
                break;
            }
            let gc = self.g[c] as f64;
            let (i, j) = ((c % n2) % nx, (c % n2) / nx);
            let relax = |me: &mut F, heap: &mut BinaryHeap<Reverse<(u32, u32)>>, d: usize, cost: f64| {
                let ng = (gc + cost) as f32;
                if ng < me.g[d] {
                    if me.g[d] == f32::INFINITY && me.st[d] == 0 {
                        me.touched.push(d as u32);
                    }
                    me.g[d] = ng;
                    me.par[d] = c as u32;
                    let (dx, dy, _) = me.xy(d);
                    heap.push(Reverse(((((ng as f64) + 1.05 * hfun(dx, dy)) as f32).to_bits(), d as u32)));
                }
            };
            for (di, dj) in [(1i32, 0i32), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)] {
                let (a, b) = (i as i32 + di, j as i32 + dj);
                if a < 0 || b < 0 || a >= nx as i32 || b >= ny as i32 {
                    continue;
                }
                let d = li * n2 + b as usize * nx + a as usize;
                if self.st[d] & 8 != 0 {
                    continue;
                }
                let s = self.state(d, r, n, &mut scr);
                if s == 2 || (s == 3 && !soft) {
                    continue;
                }
                let step = if di != 0 && dj != 0 { h * std::f64::consts::SQRT_2 } else { h };
                relax(self, &mut heap, d, step * if s == 3 { 1.0 + self.soft_price } else { 1.0 });
            }
            // a net whose layer changes are groups of vias is joined on one layer only: no new via here
            if rl.len() > 1 && !self.nets[n].fixed {
                let vs = self.vstate(j * nx + i, n, &mut scr);
                if vs == 1 || (vs == 3 && soft) {
                    for lj in 0..rl.len() {
                        if lj == li {
                            continue;
                        }
                        let d = lj * n2 + j * nx + i;
                        if self.st[d] & 8 != 0 {
                            continue;
                        }
                        let s = self.state(d, r, n, &mut scr);
                        if s == 2 || (s == 3 && !soft) {
                            continue;
                        }
                        relax(self, &mut heap, d, self.via_cost * if vs == 3 { 1.0 + self.soft_price } else { 1.0 });
                    }
                }
            }
        }
        if std::env::var("FINISH_DEBUG").is_ok() {
            println!("    {} pops, found {}", pops, found.is_some());
        }
        let mut res = None;
        if let Some((c, end)) = found {
            let mut path: Vec<(f64, f64, usize)> = vec![];
            let (_, _, li) = self.xy(c);
            path.push((end.0, end.1, li));
            let mut cur = c;
            let mut hit: Vec<u32> = vec![];
            if fan && soft {
                scr.clear();
                self.via_probe(end.0, end.1, n, Some(&mut scr));
                hit.extend(scr.iter());
            }
            loop {
                let (x, y, li) = self.xy(cur);
                path.push((x, y, li));
                if soft {
                    scr.clear();
                    self.probe(x, y, r, rl[li], n, Some(&mut scr));
                    hit.extend(scr.iter());
                }
                let p = self.par[cur];
                if p >= SEED {
                    let s = seeds[(p - SEED) as usize];
                    path.push(s);
                    break;
                }
                let (_, _, pl) = self.xy(p as usize);
                if pl != li && soft {
                    scr.clear();
                    self.via_probe(x, y, n, Some(&mut scr));
                    hit.extend(scr.iter());
                }
                cur = p as usize;
            }
            path.reverse();
            hit.sort();
            hit.dedup();
            res = Some((path, hit));
        }
        for c in std::mem::take(&mut self.touched) {
            self.g[c as usize] = f32::INFINITY;
            self.st[c as usize] = 0;
        }
        for k in std::mem::take(&mut self.vtouched) {
            self.vst[k as usize] = 0;
        }
        res
    }

    fn own_shapes(&self, n: usize) -> (Vec<Own>, Vec<usize>) {
        let (pc, tc, vc, _) = self.comps(n);
        let net = &self.nets[n];
        let mut own = vec![];
        for (k, &p) in net.pads.iter().enumerate() {
            let pd = &self.pads[p];
            own.push(Own { sh: Shape::Pg { p: pd.poly.clone(), lm: pd.lm }, comp: pc[k], kind: 0, c: (pd.x, pd.y) });
        }
        for (k, t) in net.tracks.iter().enumerate() {
            for s in t.pts.windows(2) {
                own.push(Own { sh: Shape::Cap { ax: s[0].0, ay: s[0].1, bx: s[1].0, by: s[1].1, r: 0.0, lm: 1 << t.l }, comp: tc[k], kind: 1, c: s[0] });
            }
        }
        for (k, &v) in net.vias.iter().enumerate() {
            own.push(Own { sh: Shape::Cap { ax: v.0, ay: v.1, bx: v.0, by: v.1, r: 0.0, lm: self.allm }, comp: vc[k], kind: 2, c: v });
        }
        (own, pc)
    }

    /// Put a found path into the net as tracks and vias, pulled tight.
    fn lay(&mut self, n: usize, path: &[(f64, f64, usize)]) {
        let w = self.nets[n].w;
        let mut cur: Vec<(f64, f64)> = vec![];
        let mut first = self.nets[n].tracks.len();
        for k in 0..path.len() {
            let (x, y, li) = path[k];
            if k > 0 && path[k - 1].2 != li {
                let l = self.rl[path[k - 1].2];
                let via = *cur.last().unwrap();
                self.add_track(n, l, w, std::mem::take(&mut cur));
                if !self.nets[n].vias.iter().any(|&v| d2(v, via) < 1e-6) {
                    self.add_via(n, via);
                }
                cur.push(via);
            }
            if cur.last().map_or(true, |&q| d2(q, (x, y)) > 1e-9) {
                cur.push((x, y));
            }
        }
        let l = self.rl[path.last().unwrap().2];
        self.add_track(n, l, w, cur);
        while first < self.nets[n].tracks.len() {
            self.pull_track(n, first);
            first += 1;
        }
    }

    /// Take out the stretches of net v's tracks (and its vias) that lie within `d` of the path, so that v
    /// only has to find a short way round it.
    fn cut_near(&mut self, v: usize, path: &[(f64, f64, usize)], d: f64, end_via: Option<(f64, f64)>) {
        let mut segs: Vec<((f64, f64), (f64, f64), usize)> = vec![];
        let mut vias: Vec<(f64, f64)> = end_via.into_iter().collect();
        for k in 1..path.len() {
            let (a, b) = (path[k - 1], path[k]);
            if a.2 == b.2 {
                segs.push(((a.0, a.1), (b.0, b.1), self.rl[a.2]));
            } else {
                vias.push((a.0, a.1));
            }
        }
        let vr = self.nets[v].via_r;
        let mut i = 0;
        while i < self.nets[v].vias.len() {
            let p = self.nets[v].vias[i];
            let hit = segs.iter().any(|s| seg_dist(p.0, p.1, s.0 .0, s.0 .1, s.1 .0, s.1 .1) < d + vr) || vias.iter().any(|&q| d2(p, q) < d + 2.0 * vr);
            if hit {
                self.remove_via(v, i);
            } else {
                i += 1;
            }
        }
        let old: Vec<Track> = self.nets[v].tracks.clone();
        let mut keep: Vec<(usize, f64, Vec<(f64, f64)>)> = vec![];
        let mut changed = false;
        for t in &old {
            let bad = |p: (f64, f64)| {
                segs.iter().any(|s| s.2 == t.l && seg_dist(p.0, p.1, s.0 .0, s.0 .1, s.1 .0, s.1 .1) < d) || vias.iter().any(|&q| d2(p, q) < d + vr)
            };
            // walk the track in 0.05 mm steps, keeping the runs that are far enough away
            let mut runs: Vec<Vec<(f64, f64)>> = vec![];
            let mut cur: Vec<(f64, f64)> = vec![];
            let mut any_bad = false;
            for s in t.pts.windows(2) {
                let len = d2(s[0], s[1]);
                let k = (len / 0.05).ceil().max(1.0) as usize;
                for i in 0..=k {
                    let q = (s[0].0 + (s[1].0 - s[0].0) * i as f64 / k as f64, s[0].1 + (s[1].1 - s[0].1) * i as f64 / k as f64);
                    if bad(q) {
                        any_bad = true;
                        if cur.len() > 1 {
                            runs.push(std::mem::take(&mut cur));
                        }
                        cur.clear();
                    } else if cur.last().map_or(true, |&c| d2(c, q) > 1e-9) {
                        // keep only corner points and run ends
                        let n = cur.len();
                        if n >= 2 && i > 1 {
                            cur[n - 1] = q;
                        } else {
                            cur.push(q);
                        }
                    }
                }
            }
            if cur.len() > 1 {
                runs.push(cur);
            }
            if any_bad {
                changed = true;
                for r in runs {
                    let len: f64 = r.windows(2).map(|s| d2(s[0], s[1])).sum();
                    if len > 0.1 {
                        keep.push((t.l, t.w, r));
                    }
                }
            } else {
                keep.push((t.l, t.w, t.pts.clone()));
            }
        }
        if changed {
            while !self.nets[v].tracks.is_empty() {
                let t = self.nets[v].tracks.len() - 1;
                self.remove_track(v, t);
            }
            for (l, w, pts) in keep {
                self.add_track(v, l, w, pts);
            }
        }
    }

    /// Join all pieces of net n. With depth > 0, other signal nets' tracks in the way are pushed aside: a
    /// short stretch is cut out and that net re-joined in turn (with depth - 1). False leaves the board in
    /// a half-changed state when depth > 0; `connect` puts it back.
    fn join(&mut self, n: usize, depth: usize) -> bool {
        for _ in 0..40 {
            let (own, pc) = self.own_shapes(n);
            let mut roots: Vec<usize> = pc.clone();
            roots.sort();
            roots.dedup();
            if roots.len() < 2 {
                return true;
            }
            // start from the piece with the fewest pads; only pieces that hold a pad are worth reaching
            let src = *roots.iter().min_by_key(|&&r| pc.iter().filter(|&&c| c == r).count()).unwrap();
            let own: Vec<Own> = own.into_iter().filter(|o| roots.contains(&o.comp)).collect();
            if let Some((path, _)) = self.search(n, &own, src, false, false) {
                self.lay(n, &path);
                continue;
            }
            if depth == 0 {
                return false;
            }
            let Some((path, hit)) = self.search(n, &own, src, true, false) else { return false };
            if std::env::var("FINISH_DEBUG").is_ok() {
                let mut v: Vec<&str> = hit.iter().map(|&id| self.nets[self.items[id as usize].net as usize].name.as_str()).collect();
                v.dedup();
                println!("    depth {} {}: path of {} points through {:?}", depth, self.nets[n].name, path.len(), v);
            }
            let mut victims: Vec<usize> = hit.iter().map(|&id| self.items[id as usize].net as usize).collect();
            victims.sort();
            victims.dedup();
            let wn = self.nets[n].w;
            for &v in &victims {
                let d = self.nets[n].clr.max(self.nets[v].clr) + wn / 2.0 + self.nets[v].w / 2.0 + 0.15;
                self.cut_near(v, &path, d, None);
            }
            self.lay(n, &path);
            let was = self.nets[n].frozen;
            self.nets[n].frozen = true;
            let mut ok = true;
            for &v in &victims {
                if !self.join(v, depth - 1) {
                    ok = false;
                    self.last_fail = Some(v);
                    break;
                }
                self.normalise(v);
                self.prune(v);
                if self.is_open(v) {
                    ok = false;
                    self.last_fail = Some(v);
                    break;
                }
            }
            self.nets[n].frozen = was;
            if !ok {
                return false;
            }
            if self.log {
                let names: Vec<&str> = victims.iter().map(|&v| self.nets[v].name.as_str()).collect();
                println!("  {}: pushed aside {}", self.nets[n].name, names.join(", "));
            }
        }
        !self.is_open(n)
    }

    /// Join all pieces of net n; `depth` is how many levels of pushing other nets aside are allowed (0: only
    /// free paths). Nothing else on the board is changed unless the net ends up joined.
    pub fn connect(&mut self, n: usize, depth: usize) -> bool {
        if depth == 0 {
            return self.join(n, 0);
        }
        let sig = |f: &F, k: usize| (f.nets[k].tracks.iter().map(|t| t.id).collect::<Vec<u64>>(), f.nets[k].vias.clone());
        let ks: Vec<usize> = (0..self.nets.len()).filter(|&k| self.nets[k].rip).collect();
        let snap: Vec<(usize, (Vec<u64>, Vec<(f64, f64)>), (Vec<Track>, Vec<(f64, f64)>))> = ks.iter().map(|&k| (k, sig(self, k), self.snapshot(k))).collect();
        // Like a shove check inside the search (after Freerouting, 2026-12-10): a net that could not be
        // re-joined after being pushed aside counts as fixed copper from then on, and the search for a way
        // through is made again, up to `tries` times. Before, the first way found was the only one tried.
        let mut barred: Vec<usize> = vec![];
        let mut done = false;
        for _ in 0..self.tries.max(1) {
            if self.deadline.is_some_and(|d| std::time::Instant::now() > d) {
                break;
            }
            self.last_fail = None;
            if self.join(n, depth) {
                self.normalise(n);
                done = true;
                break;
            }
            for k in 0..self.nets.len() {
                self.nets[k].frozen = false;
            }
            for (k, s, state) in &snap {
                if sig(self, *k) != *s {
                    self.restore(*k, state.clone());
                }
            }
            match self.last_fail.take() {
                Some(v) if !self.nets[v].bar => {
                    self.nets[v].bar = true;
                    barred.push(v);
                }
                _ => break,
            }
        }
        if self.log && !barred.is_empty() {
            let names: Vec<&str> = barred.iter().map(|&v| self.nets[v].name.as_str()).collect();
            println!("    {}: {} after finding {} cannot be pushed aside", self.nets[n].name, if done { "joined" } else { "still open" }, names.join(", "));
        }
        for v in barred {
            self.nets[v].bar = false;
        }
        done
    }

    /// Surface pads of a net with an inner plane that reach no via and no through-hole pad get a short track
    /// to the nearest spot where a via fits; with depth > 0 other signal nets' tracks may be pushed aside
    /// for it, as in `connect`. Returns (pads that needed one, pads that got one).
    pub fn fan_out(&mut self, n: usize, depth: usize) -> (usize, usize) {
        let (mut need, mut done) = (0, 0);
        let npads = self.nets[n].pads.len();
        for k in 0..npads {
            let (pc, _, vc, _) = self.comps(n);
            let pd = &self.pads[self.nets[n].pads[k]];
            if pd.tht {
                continue;
            }
            let joined = vc.iter().any(|&c| c == pc[k]) || (0..npads).any(|j| pc[j] == pc[k] && self.pads[self.nets[n].pads[j]].tht);
            if joined {
                continue;
            }
            need += 1;
            let (own, pc) = self.own_shapes(n);
            let own: Vec<Own> = own.into_iter().filter(|o| o.comp == pc[k]).collect();
            let w0 = self.nets[n].w;
            let mut widths = vec![w0];
            if self.neck > 0.0 && self.neck < w0 {
                widths.push(self.neck);
            }
            let mut ok = false;
            for &w in &widths {
                self.nets[n].w = w;
                if let Some((path, _)) = self.search(n, &own, pc[k], false, true) {
                    self.lay_fan(n, &path);
                    ok = true;
                    break;
                }
            }
            if !ok && depth > 0 {
                // push aside: everything is put back unless every pushed net is re-joined
                self.nets[n].w = *widths.last().unwrap();
                let sig = |f: &F, q: usize| (f.nets[q].tracks.iter().map(|t| t.id).collect::<Vec<u64>>(), f.nets[q].vias.clone());
                let ks: Vec<usize> = (0..self.nets.len()).filter(|&q| self.nets[q].rip || q == n).collect();
                let snap: Vec<(usize, (Vec<u64>, Vec<(f64, f64)>), (Vec<Track>, Vec<(f64, f64)>))> = ks.iter().map(|&q| (q, sig(self, q), self.snapshot(q))).collect();
                if let Some((path, hit)) = self.search(n, &own, pc[k], true, true) {
                    let mut victims: Vec<usize> = hit.iter().map(|&id| self.items[id as usize].net as usize).collect();
                    victims.sort();
                    victims.dedup();
                    let end = *path.last().unwrap();
                    for &v in &victims {
                        let d = self.nets[n].clr.max(self.nets[v].clr) + self.nets[n].w / 2.0 + self.nets[v].w / 2.0 + 0.15;
                        self.cut_near(v, &path, d, Some((end.0, end.1)));
                    }
                    self.lay_fan(n, &path);
                    ok = true;
                    for &v in &victims {
                        if !self.join(v, depth - 1) {
                            ok = false;
                            break;
                        }
                        self.normalise(v);
                        self.prune(v);
                        if self.is_open(v) {
                            ok = false;
                            break;
                        }
                    }
                    if ok && self.log {
                        let names: Vec<&str> = victims.iter().map(|&v| self.nets[v].name.as_str()).collect();
                        println!("  {} pad: pushed aside {}", self.nets[n].name, names.join(", "));
                    }
                }
                if !ok {
                    for q in 0..self.nets.len() {
                        self.nets[q].frozen = false;
                    }
                    for (q, sg, state) in snap {
                        if sig(self, q) != sg {
                            self.restore(q, state);
                        }
                    }
                }
            }
            self.nets[n].w = w0;
            if ok {
                self.nets[n].changed = true;
                done += 1;
            }
        }
        (need, done)
    }

    fn lay_fan(&mut self, n: usize, path: &[(f64, f64, usize)]) {
        self.lay(n, path);
        let end = *path.last().unwrap();
        if !self.nets[n].vias.iter().any(|&v| d2(v, (end.0, end.1)) < 1e-6) {
            self.add_via(n, (end.0, end.1));
        }
    }

    pub fn open_nets(&self) -> Vec<usize> {
        (0..self.nets.len()).filter(|&n| self.nets[n].rip && self.is_open(n)).collect()
    }

    /// Cells of the grid router's via mask that new or moved copper now covers: no ground via there.
    pub fn clear_mask(&self, mask: &mut [u8], g: f64, mnx: usize, mny: usize) {
        for (k, net) in self.nets.iter().enumerate() {
            let mut caps: Vec<(f64, f64, f64, f64, f64)> = vec![];
            for t in net.tracks.iter().filter(|t| t.moved) {
                for s in t.chords().windows(2) {
                    caps.push((s[0].0, s[0].1, s[1].0, s[1].1, t.w / 2.0));
                }
            }
            // vias are only ever added at the end of the list or removed; any change: take them all
            if net.vias.len() != self.loaded_vias[k] || net.changed {
                for v in &net.vias {
                    caps.push((v.0, v.1, v.0, v.1, net.via_r));
                }
            }
            for (ax, ay, bx, by, r) in caps {
                let q = r + self.cmax + self.via_r + 0.01;
                let (i0, i1) = ((((ax.min(bx) - q) / g).floor().max(0.0)) as usize, (((ax.max(bx) + q) / g).ceil() as usize).min(mnx - 1));
                let (j0, j1) = ((((ay.min(by) - q) / g).floor().max(0.0)) as usize, (((ay.max(by) + q) / g).ceil() as usize).min(mny - 1));
                for j in j0..=j1 {
                    for i in i0..=i1 {
                        if seg_dist(i as f64 * g, j as f64 * g, ax, ay, bx, by) < q {
                            mask[j * mnx + i] &= !1;
                        }
                    }
                }
            }
        }
    }
}
