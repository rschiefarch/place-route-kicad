// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
//! Exact copper geometry: polygons (pads, keep-outs, the board outline) and capsules (tracks, vias).

pub fn seg_dist(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let (dx, dy) = (bx - ax, by - ay);
    let l2 = dx * dx + dy * dy;
    let t = if l2 == 0.0 { 0.0 } else { (((px - ax) * dx + (py - ay) * dy) / l2).clamp(0.0, 1.0) };
    ((px - ax - t * dx).powi(2) + (py - ay - t * dy).powi(2)).sqrt()
}

#[derive(Clone, Debug)]
pub struct Poly {
    pub pts: Vec<(f64, f64)>,
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Poly {
    pub fn new(pts: Vec<(f64, f64)>) -> Poly {
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &(x, y) in &pts {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        Poly { pts, x0, y0, x1, y1 }
    }
    pub fn contains(&self, x: f64, y: f64) -> bool {
        if x < self.x0 || x > self.x1 || y < self.y0 || y > self.y1 {
            return false;
        }
        let n = self.pts.len();
        let mut inside = false;
        let mut j = n - 1;
        for i in 0..n {
            let (xi, yi) = self.pts[i];
            let (xj, yj) = self.pts[j];
            if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                inside = !inside;
            }
            j = i;
        }
        inside
    }
    pub fn edge_dist(&self, x: f64, y: f64) -> f64 {
        let n = self.pts.len();
        let mut d = f64::MAX;
        let mut j = n - 1;
        for i in 0..n {
            let (a, b) = (self.pts[j], self.pts[i]);
            d = d.min(seg_dist(x, y, a.0, a.1, b.0, b.1));
            j = i;
        }
        d
    }
    /// distance from the point to the polygon's area (0 inside)
    pub fn dist(&self, x: f64, y: f64) -> f64 {
        if self.contains(x, y) {
            0.0
        } else {
            self.edge_dist(x, y)
        }
    }
}

/// A piece of copper on the layers in `lm` (bit 0 = F.Cu, then the inner layers, the highest bit used = B.Cu).
#[derive(Clone, Debug)]
pub enum Shape {
    Cap { ax: f64, ay: f64, bx: f64, by: f64, r: f64, lm: u8 },
    Pg { p: Poly, lm: u8 },
}

impl Shape {
    pub fn lm(&self) -> u8 {
        match self {
            Shape::Cap { lm, .. } | Shape::Pg { lm, .. } => *lm,
        }
    }
    pub fn bbox(&self) -> (f64, f64, f64, f64) {
        match self {
            Shape::Cap { ax, ay, bx, by, r, .. } => (ax.min(*bx) - r, ay.min(*by) - r, ax.max(*bx) + r, ay.max(*by) + r),
            Shape::Pg { p, .. } => (p.x0, p.y0, p.x1, p.y1),
        }
    }
    /// distance from the point to this copper (0 inside)
    pub fn dist(&self, x: f64, y: f64) -> f64 {
        match self {
            Shape::Cap { ax, ay, bx, by, r, .. } => (seg_dist(x, y, *ax, *ay, *bx, *by) - r).max(0.0),
            Shape::Pg { p, .. } => p.dist(x, y),
        }
    }
}
