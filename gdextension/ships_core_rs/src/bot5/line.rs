use godot::prelude::*;
use std::f32::consts::{FRAC_PI_2, PI};

pub const UPDATE_S: f64 = 8.0;
/// A centre this far behind the enemy makes the sectors parallel columns.
pub const R_MAX: f32 = 2.0e6;
const SPAN_MAX: f32 = PI;
const TURN_MAX: f32 = 15.0 * PI / 180.0;
const TURN_MIN: f32 = 5.0 * PI / 180.0;
/// R moves at most this factor per update, and not at all within R_DEADBAND (log) of its goal.
const R_STEP: f32 = 2.0;
const R_DEADBAND: f32 = 0.1;
const R_FLOOR_M: f32 = 500.0;
const SHIFT_MAX_M: f32 = 2000.0;
const SHIFT_MIN_M: f32 = 500.0;
const DEPTH_MIN_M: f32 = 1000.0;

/// A wedge of bearings from the fan's centre; the bot keeps its stations inside it.
#[derive(Clone, Copy, Debug)]
pub struct Column {
    pub centre: Vector2,
    /// From the centre toward our side.
    pub back: Vector2,
    pub a0: f32,
    pub a1: f32,
}

impl Column {
    pub fn ang(&self, p: Vector2) -> f32 {
        let v = p - self.centre;
        v.dot(self.back.rotated(FRAC_PI_2)).atan2(v.dot(self.back))
    }

    pub fn contains(&self, p: Vector2) -> bool {
        (self.a0..=self.a1).contains(&self.ang(p))
    }

    /// `p` swung about the centre onto the nearest edge.
    pub fn clamp(&self, p: Vector2) -> Vector2 {
        let a = self.ang(p);
        let t = a.clamp(self.a0, self.a1);
        if t == a { p } else { self.centre + (p - self.centre).rotated(t - a) }
    }

    pub fn ray(&self, a: f32, r: f32) -> Vector2 {
        self.centre + self.back.rotated(a) * r
    }
}

/// The fan: a centre R beyond the enemy on the line from our centre through theirs, its bearings over the map (at most
/// SPAN_MAX) dealt one even sector per bot. R = w·D/(W − w), W the enemy front's first width: a front of width W at depth D
/// converges to the enemy's now w, so an unthinned enemy gives columns and a clumped one gets surrounded. Not our own
/// width: our sectors spread us, which would close the fan at once.
pub struct Line {
    pub enemy: Vector2,
    pub fwd: Vector2,
    pub r: f32,
    pub a0: f32,
    pub a1: f32,
    /// Ship id per sector, in bearing order.
    pub ids: Vec<i64>,
    pub w0: Option<f32>,
    pub w: f32,
    lo: Vector2,
    hi: Vector2,
    pub next: f64,
}

impl Line {
    pub fn new(own: Vector2, enemy: Vector2, lo: Vector2, hi: Vector2) -> Self {
        let fwd = (enemy - own).normalized_or_zero();
        let mut l = Line { enemy, fwd, r: R_MAX, a0: 0.0, a1: 0.0, ids: Vec::new(), w0: None, w: 0.0, lo, hi, next: 0.0 };
        (l.a0, l.a1) = l.span();
        l
    }

    pub fn centre(&self) -> Vector2 {
        self.enemy + self.fwd * self.r
    }

    fn frame(&self) -> Column {
        Column { centre: self.centre(), back: -self.fwd, a0: self.a0, a1: self.a1 }
    }

    fn span(&self) -> (f32, f32) {
        let f = self.frame();
        let (lo, hi) = (self.lo, self.hi);
        let a = [lo, hi, Vector2::new(lo.x, hi.y), Vector2::new(hi.x, lo.y)].map(|c| f.ang(c));
        let a0 = a.iter().copied().fold(f32::INFINITY, f32::min).max(-SPAN_MAX * 0.5);
        let a1 = a.iter().copied().fold(f32::NEG_INFINITY, f32::max).min(SPAN_MAX * 0.5);
        (a0, a1)
    }

    /// Turns toward the enemy's weighted centre and sets R from both fronts' widths, rate-limited so held stations survive.
    pub fn aim(&mut self, own: &[Vector2], enemies: &[(Vector2, f32)]) {
        let wsum: f32 = enemies.iter().map(|e| e.1).sum();
        if own.is_empty() || wsum <= 0.0 {
            return;
        }
        let mine = own.iter().fold(Vector2::ZERO, |a, p| a + *p) / own.len() as f32;
        let theirs = enemies.iter().fold(Vector2::ZERO, |a, e| a + e.0 * e.1) / wsum;
        let want = (theirs - mine).normalized_or_zero();
        if want != Vector2::ZERO {
            let turn = self.fwd.angle_to(want);
            if turn.abs() >= TURN_MIN {
                self.fwd = self.fwd.rotated(turn.clamp(-TURN_MAX, TURN_MAX)).normalized();
            }
        }
        let shift = theirs - self.enemy;
        if shift.length() >= SHIFT_MIN_M {
            self.enemy += shift.limit_length(Some(SHIFT_MAX_M));
        }
        let right = self.fwd.rotated(-FRAC_PI_2);
        let width = |ps: &mut dyn Iterator<Item = Vector2>| {
            let (lo, hi) = ps.map(|p| p.dot(right)).fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), u| (a.min(u), b.max(u)));
            hi - lo
        };
        let w_them = width(&mut enemies.iter().map(|e| e.0));
        let w_us = *self.w0.get_or_insert(w_them);
        self.w = w_them;
        let depth = (self.enemy - mine).dot(self.fwd).max(DEPTH_MIN_M);
        let goal = if w_us > w_them { (w_them * depth / (w_us - w_them)).min(R_MAX) } else { R_MAX };
        if goal < R_FLOOR_M && self.r < R_FLOOR_M {
            self.r = goal;
        } else if (goal.max(1.0) / self.r.max(1.0)).ln().abs() >= R_DEADBAND {
            self.r = goal.clamp(self.r / R_STEP, self.r * R_STEP).min(R_MAX);
        }
        (self.a0, self.a1) = self.span();
    }

    /// Living ships keep their bearing order; a change in who is alive re-deals the sectors in that order.
    pub fn seat(&mut self, ships: &[(i64, Vector2)]) {
        let alive = |id: &i64| ships.iter().any(|s| s.0 == *id);
        if self.ids.len() == ships.len() && self.ids.iter().all(alive) {
            return;
        }
        let f = self.frame();
        let n = self.ids.len();
        let mut order: Vec<(i64, f32)> = ships.iter().map(|&(id, p)| {
            let kept = self.ids.iter().position(|x| *x == id);
            (id, kept.map_or_else(|| f.ang(p), |k| self.a0 + (k as f32 + 0.5) * self.width(n)))
        }).collect();
        order.sort_by(|a, b| a.1.total_cmp(&b.1));
        self.ids = order.into_iter().map(|o| o.0).collect();
    }

    fn width(&self, n: usize) -> f32 {
        (self.a1 - self.a0) / n.max(1) as f32
    }

    pub fn column(&self, id: i64) -> Option<Column> {
        let k = self.ids.iter().position(|x| *x == id)?;
        let w = self.width(self.ids.len());
        Some(Column { a0: self.a0 + k as f32 * w, a1: self.a0 + (k + 1) as f32 * w, ..self.frame() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line() -> Line {
        Line::new(Vector2::new(0.0, -10000.0), Vector2::new(0.0, 10000.0), Vector2::new(-12000.0, -12000.0), Vector2::new(12000.0, 12000.0))
    }

    #[test]
    fn far_centre_gives_columns_in_lateral_order() {
        let mut l = line();
        l.seat(&[(1, Vector2::new(5000.0, -9000.0)), (2, Vector2::new(-5000.0, -9000.0)), (3, Vector2::new(0.0, -9000.0))]);
        let c = l.column(3).unwrap();
        assert!(c.contains(Vector2::new(0.0, -9000.0)) && c.contains(Vector2::new(0.0, 9000.0)));
        assert!(!c.contains(Vector2::new(5000.0, 0.0)) && !c.contains(Vector2::new(-5000.0, 0.0)));
        let mid = |id| { let c = l.column(id).unwrap(); c.ray(0.5 * (c.a0 + c.a1), l.r + 9000.0).x };
        assert!(mid(1) * mid(2) < 0.0 && mid(1) > 0.0);
    }

    #[test]
    fn sinking_redeals_keeping_order() {
        let mut l = line();
        l.seat(&[(1, Vector2::new(-6000.0, 0.0)), (2, Vector2::new(0.0, 0.0)), (3, Vector2::new(6000.0, 0.0))]);
        let before = l.ids.clone();
        l.seat(&[(1, Vector2::new(6000.0, 0.0)), (3, Vector2::new(-6000.0, 0.0))]);
        let kept: Vec<i64> = before.into_iter().filter(|id| *id != 2).collect();
        assert_eq!(l.ids, kept);
    }

    #[test]
    fn clamp_swings_about_the_centre() {
        let mut l = line();
        l.r = 20000.0;
        let c = Column { a0: 0.0, a1: 0.1, ..l.frame() };
        let p = Vector2::new(-5000.0, 4000.0);
        let q = c.clamp(p);
        assert!((c.ang(q) - c.ang(p).clamp(c.a0, c.a1)).abs() < 1e-4);
        assert!(((q - c.centre).length() - (p - c.centre).length()).abs() < 1.0);
    }

    #[test]
    fn clumped_enemy_closes_the_fan_to_at_most_half_a_turn() {
        let mut l = line();
        let own: Vec<Vector2> = (-5..=5).map(|i| Vector2::new(i as f32 * 4000.0, -9000.0)).collect();
        let even: Vec<(Vector2, f32)> = (-5..=5).map(|i| (Vector2::new(i as f32 * 2000.0, 9000.0), 1.0)).collect();
        l.aim(&own, &even);
        assert_eq!(l.r, R_MAX);
        let clump = [(Vector2::new(6000.0, 8000.0), 1.0), (Vector2::new(7000.0, 9000.0), 1.0)];
        for _ in 0..40 {
            l.aim(&own, &clump);
        }
        assert!(l.r < 20000.0);
        assert!(l.a1 - l.a0 <= SPAN_MAX + 1e-4 && l.a1 - l.a0 > 0.5);
        assert!(l.centre().distance_to(Vector2::new(6500.0, 8500.0)) < l.r + 3000.0);
    }
}
