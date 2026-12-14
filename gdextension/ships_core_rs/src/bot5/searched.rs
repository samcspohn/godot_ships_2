use godot::prelude::*;

const CELL_M: f32 = 1000.0;
/// Past this a searched cell may have been sailed into again.
const FORGET_S: f64 = 90.0;
const UPDATE_S: f64 = 1.0;
/// Relocation looks no further than this from the believed point.
const SEARCH_MAX_M: f32 = 15000.0;

/// v4 SearchedWater: one team's recent search. Per cell, when a friend last had it in sight and from how near (0 inside
/// a hydro or radar bubble); a dark enemy is not in a cell searched since it was last seen from nearer than its concealment.
pub struct Searched {
    origin: Vector2,
    w: i32,
    h: i32,
    t: Vec<f64>,
    d: Vec<f32>,
    next: f64,
    /// Cell offsets by distance, out to SEARCH_MAX_M.
    rings: Vec<(i32, i32)>,
}

impl Searched {
    pub fn new(lo: Vector2, hi: Vector2) -> Self {
        let (w, h) = (((hi.x - lo.x) / CELL_M).ceil().max(1.0) as i32, ((hi.y - lo.y) / CELL_M).ceil().max(1.0) as i32);
        let n = (SEARCH_MAX_M / CELL_M).ceil() as i32;
        let mut rings: Vec<(i32, i32)> = (-n..=n).flat_map(|y| (-n..=n).map(move |x| (x, y))).filter(|(x, y)| x * x + y * y <= n * n).collect();
        rings.sort_by_key(|(x, y)| x * x + y * y);
        let cells = (w * h) as usize;
        Searched { origin: lo, w, h, t: vec![f64::NEG_INFINITY; cells], d: vec![f32::INFINITY; cells], next: f64::NEG_INFINITY, rings }
    }

    /// Stamps what `friends` (position, active sensor reach) see now: out to `reach` with line of sight, and inside each
    /// sensor's reach.
    pub fn update(&mut self, now: f64, friends: &[(Vector2, f32)], reach: f32, los: &dyn Fn(Vector2, Vector2) -> bool) {
        if now < self.next {
            return;
        }
        self.next = now + UPDATE_S;
        for &(at, sensor) in friends {
            let n = (reach.max(sensor) / CELL_M).ceil() as i32;
            let (cx, cy) = self.cell(at);
            for y in (cy - n).max(0)..(cy + n + 1).min(self.h) {
                for x in (cx - n).max(0)..(cx + n + 1).min(self.w) {
                    let p = self.centre(x, y);
                    let mut dd = at.distance_to(p);
                    if dd < sensor {
                        dd = 0.0;
                    } else if dd >= reach || !los(at, p) {
                        continue;
                    }
                    let k = (y * self.w + x) as usize;
                    self.d[k] = if now - self.t[k] > FORGET_S { dd } else { self.d[k].min(dd) };
                    self.t[k] = now;
                }
            }
        }
    }

    /// A hider of concealment `conceal` would have been found at `p` by a search since `since`.
    pub fn cleared(&self, p: Vector2, conceal: f32, since: f64, now: f64) -> bool {
        let (x, y) = self.cell(p);
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return false;
        }
        let k = (y * self.w + x) as usize;
        self.t[k] > since && now - self.t[k] <= FORGET_S && self.d[k] < conceal
    }

    /// `p`, or the nearest `water` to it no search since `since` has cleared of such a hider.
    pub fn relocate(&self, p: Vector2, conceal: f32, since: f64, now: f64, water: &dyn Fn(Vector2) -> bool) -> Vector2 {
        if !self.cleared(p, conceal, since, now) {
            return p;
        }
        let (cx, cy) = self.cell(p);
        self.rings.iter().map(|&(ox, oy)| (cx + ox, cy + oy))
            .filter(|&(x, y)| x >= 0 && y >= 0 && x < self.w && y < self.h)
            .map(|(x, y)| self.centre(x, y))
            .find(|&q| !self.cleared(q, conceal, since, now) && water(q))
            .unwrap_or(p)
    }

    fn cell(&self, p: Vector2) -> (i32, i32) {
        (((p.x - self.origin.x) / CELL_M).floor() as i32, ((p.y - self.origin.y) / CELL_M).floor() as i32)
    }

    fn centre(&self, x: i32, y: i32) -> Vector2 {
        self.origin + Vector2::new(x as f32 + 0.5, y as f32 + 0.5) * CELL_M
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_searched_point_moves_to_the_nearest_unsearched_water_and_only_for_hiders_within_reach() {
        let mut s = Searched::new(Vector2::new(-10000.0, -10000.0), Vector2::new(10000.0, 10000.0));
        let water = |_: Vector2| true;
        s.update(10.0, &[(Vector2::ZERO, 0.0)], 6000.0, &|_, _| true);
        let p = Vector2::new(2500.0, 0.0);
        assert!(s.cleared(p, 6000.0, 0.0, 10.0));
        assert!(!s.cleared(p, 2000.0, 0.0, 10.0));
        assert!(!s.cleared(p, 6000.0, 20.0, 30.0));
        let q = s.relocate(p, 6000.0, 0.0, 10.0, &water);
        assert!(q.length() >= 5500.0 && q.length() < 7500.0);
        assert!(!s.cleared(p, 6000.0, 0.0, 10.0 + FORGET_S + 1.0));
    }

    #[test]
    fn blocked_sight_does_not_search_but_a_sensor_does() {
        let mut s = Searched::new(Vector2::new(-10000.0, -10000.0), Vector2::new(10000.0, 10000.0));
        s.update(10.0, &[(Vector2::ZERO, 3000.0)], 8000.0, &|_, _| false);
        assert!(s.cleared(Vector2::new(1500.0, 0.0), 1000.0, 0.0, 10.0));
        assert!(!s.cleared(Vector2::new(5500.0, 0.0), 9000.0, 0.0, 10.0));
    }
}
