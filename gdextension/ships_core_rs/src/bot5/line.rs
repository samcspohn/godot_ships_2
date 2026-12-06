use godot::prelude::*;
use std::f32::consts::{FRAC_PI_2, PI};

pub const UPDATE_S: f64 = 8.0;
/// A centre this far behind the enemy makes the sectors parallel columns.
pub const R_MAX: f32 = 2.0e6;
const SPAN_MAX: f32 = PI;
/// Past the outermost of our ships when the team spreads wider than SPAN_MAX, as an arc at the ship's distance.
const OWN_PAD_M: f32 = 1000.0;
const TURN_MAX: f32 = 15.0 * PI / 180.0;
const TURN_MIN: f32 = 5.0 * PI / 180.0;
/// R moves at most this factor per update, and not at all within R_DEADBAND (log) of its goal.
const R_STEP: f32 = 2.0;
const R_DEADBAND: f32 = 0.1;
const R_FLOOR_M: f32 = 500.0;
const SHIFT_MAX_M: f32 = 2000.0;
const SHIFT_MIN_M: f32 = 500.0;
const DEPTH_MIN_M: f32 = 1000.0;
/// Past the enemy's flank ships on each side.
const FRONT_PAD_M: f32 = 8000.0;
/// A bot's sector reaches this far past its edges, into its neighbours'.
pub const SECTOR_MARGIN_M: f32 = 1200.0;

/// A wedge of bearings from the fan's centre; the bot keeps its stations inside it.
#[derive(Clone, Copy, Debug)]
pub struct Column {
    pub centre: Vector2,
    /// From the centre toward our side.
    pub back: Vector2,
    pub a0: f32,
    pub a1: f32,
    /// How far past its edges the sector reaches.
    pub margin: f32,
}

impl Column {
    pub fn ang(&self, p: Vector2) -> f32 {
        let v = p - self.centre;
        v.dot(self.back.rotated(FRAC_PI_2)).atan2(v.dot(self.back))
    }

    pub fn contains(&self, p: Vector2) -> bool {
        self.nearest(p).is_none_or(|q| q.distance_to(p) <= self.margin)
    }

    /// `p`, or the nearest point `margin` outside the wedge.
    pub fn clamp(&self, p: Vector2) -> Vector2 {
        match self.nearest(p) {
            Some(q) if q.distance_to(p) > self.margin => q + (p - q).normalized() * self.margin,
            _ => p,
        }
    }

    /// Nearest point of the bare wedge; None inside it.
    fn nearest(&self, p: Vector2) -> Option<Vector2> {
        if (self.a0..=self.a1).contains(&self.ang(p)) {
            return None;
        }
        let v = p - self.centre;
        [self.a0, self.a1].map(|a| { let d = self.back.rotated(a); self.centre + d * v.dot(d).max(0.0) })
            .into_iter().min_by(|x, y| x.distance_to(p).total_cmp(&y.distance_to(p)))
    }

    /// The wedge grown by `margin`, from `near` to `far` along the centre line: the a0 edge, the tip's arc when
    /// `far` reaches it, the a1 edge.
    pub fn outline(&self, near: f32, far: f32) -> Vec<Vec<Vector2>> {
        let (n0, n1) = (self.back.rotated(self.a0 - FRAC_PI_2), self.back.rotated(self.a1 + FRAC_PI_2));
        let edge = |a: f32, n: Vector2| vec![self.ray(a, near) + n * self.margin, self.ray(a, far) + n * self.margin];
        let mut out = vec![edge(self.a0, n0), edge(self.a1, n1)];
        let sweep = PI - (self.a1 - self.a0);
        if far <= 0.0 && sweep > 0.0 {
            let steps = 12;
            out.push((0..=steps).map(|i| self.centre + self.back.rotated(self.a0 - FRAC_PI_2 - sweep * i as f32 / steps as f32) * self.margin).collect());
        }
        out
    }

    /// Grown by `n` of its own widths each side.
    pub fn widened(&self, n: f32) -> Column {
        let w = (self.a1 - self.a0) * n;
        Column { a0: (self.a0 - w).max(-PI), a1: (self.a1 + w).min(PI), ..*self }
    }

    /// Bearing from the midline in half-widths: 1 on the edges.
    pub fn off_mid(&self, p: Vector2) -> f32 {
        let half = (0.5 * (self.a1 - self.a0)).max(1e-6);
        (self.ang(p) - 0.5 * (self.a0 + self.a1)).abs() / half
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
    /// Counts re-deals of the sectors.
    pub dealt: u32,
}

impl Line {
    pub fn new(own: Vector2, enemy: Vector2, lo: Vector2, hi: Vector2) -> Self {
        let fwd = (enemy - own).normalized_or_zero();
        let mut l = Line { enemy, fwd, r: R_MAX, a0: 0.0, a1: 0.0, ids: Vec::new(), w0: None, w: 0.0, lo, hi, next: 0.0, dealt: 0 };
        (l.a0, l.a1) = l.span(&[], None);
        l
    }

    pub fn centre(&self) -> Vector2 {
        self.enemy + self.fwd * self.r
    }

    fn frame(&self) -> Column {
        Column { centre: self.centre(), back: -self.fwd, a0: self.a0, a1: self.a1, margin: SECTOR_MARGIN_M }
    }

    /// The enemy front (lateral offsets from the axis, FRONT_PAD_M added each side) as bearings at the enemy's line, kept
    /// on the map within SPAN_MAX; without a front, the map. A team spread past SPAN_MAX widens it to take in every ship.
    fn span(&self, own: &[Vector2], front: Option<(f32, f32)>) -> (f32, f32) {
        let f = self.frame();
        let (lo, hi) = (self.lo, self.hi);
        let a = [lo, hi, Vector2::new(lo.x, hi.y), Vector2::new(hi.x, lo.y)].map(|c| f.ang(c));
        let m0 = a.iter().copied().fold(f32::INFINITY, f32::min).max(-SPAN_MAX * 0.5);
        let m1 = a.iter().copied().fold(f32::NEG_INFINITY, f32::max).min(SPAN_MAX * 0.5);
        let (mut a0, mut a1) = front.map_or((m0, m1), |(u0, u1)| {
            ((u0 - FRONT_PAD_M).atan2(self.r).max(m0), (u1 + FRONT_PAD_M).atan2(self.r).min(m1))
        });
        let b = |p: &Vector2| (f.ang(*p), OWN_PAD_M.atan2(p.distance_to(f.centre)));
        let lo_b = own.iter().map(|p| { let (x, d) = b(p); x - d }).fold(f32::INFINITY, f32::min);
        let hi_b = own.iter().map(|p| { let (x, d) = b(p); x + d }).fold(f32::NEG_INFINITY, f32::max);
        if hi_b - lo_b > SPAN_MAX {
            (a0, a1) = (a0.min(lo_b), a1.max(hi_b));
        }
        (a0.max(-PI), a1.min(PI))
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
        let lat = enemies.iter().map(|e| (e.0 - self.enemy).dot(right));
        let front = lat.fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), u| (a.min(u), b.max(u)));
        (self.a0, self.a1) = self.span(own, Some(front));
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
        self.dealt += 1;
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
        assert!(!c.contains(Vector2::new(6000.0, 0.0)) && !c.contains(Vector2::new(-6000.0, 0.0)));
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
    fn sector_reaches_its_margin_past_the_edges_and_rounds_the_tip() {
        let mut l = line();
        l.r = 20000.0;
        let c = Column { a0: -0.1, a1: 0.1, ..l.frame() };
        let edge = c.ray(0.1, 10000.0);
        let out = edge + c.back.rotated(0.1 + FRAC_PI_2);
        assert!(c.contains(edge + (out - edge) * 1100.0) && !c.contains(edge + (out - edge) * 1300.0));
        let q = c.clamp(edge + (out - edge) * 5000.0);
        assert!((q.distance_to(edge) - SECTOR_MARGIN_M).abs() < 1.0);
        let beyond = c.centre - c.back * 2000.0;
        assert!(c.contains(c.centre - c.back * 1100.0) && !c.contains(beyond));
        assert!((c.clamp(beyond).distance_to(c.centre) - SECTOR_MARGIN_M).abs() < 1.0);
    }

    #[test]
    fn soft_sector_widens_by_its_width_and_measures_off_the_midline() {
        let c = Column { a0: 0.1, a1: 0.3, ..line().frame() };
        let w = c.widened(1.0);
        assert!((w.a0 + 0.1).abs() < 1e-6 && (w.a1 - 0.5).abs() < 1e-6);
        assert!(c.off_mid(c.ray(0.2, 5000.0)) < 1e-3 && (c.off_mid(c.ray(0.3, 5000.0)) - 1.0).abs() < 1e-3);
        assert!((c.off_mid(c.ray(-0.1, 5000.0)) - 3.0).abs() < 1e-3);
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

    #[test]
    fn fan_takes_in_a_team_spread_past_half_a_turn() {
        let mut l = line();
        l.enemy = Vector2::ZERO;
        l.r = 0.0;
        let own = [Vector2::new(-9000.0, -1000.0), Vector2::new(9000.0, 3000.0), Vector2::new(0.0, -9000.0)];
        let (a0, a1) = l.span(&own, Some((-1000.0, 1000.0)));
        let f = Column { a0, a1, ..l.frame() };
        assert!(a1 - a0 > SPAN_MAX && own.iter().all(|p| f.contains(*p)));
    }

    #[test]
    fn columns_span_the_enemy_front_not_the_map() {
        let mut l = line();
        let own: Vec<Vector2> = (-5..=5).map(|i| Vector2::new(i as f32 * 2000.0, -9000.0)).collect();
        let narrow: Vec<(Vector2, f32)> = (-2..=2).map(|i| (Vector2::new(i as f32 * 1000.0, 9000.0), 1.0)).collect();
        l.w0 = Some(4000.0);
        l.aim(&own, &narrow);
        let f = l.frame();
        let edge = |a: f32| (f.ray(a, l.r) - l.enemy).dot(l.fwd.rotated(-FRAC_PI_2));
        assert!((edge(l.a0) + 10000.0).abs() < 200.0 && (edge(l.a1) - 10000.0).abs() < 200.0);
    }
}
