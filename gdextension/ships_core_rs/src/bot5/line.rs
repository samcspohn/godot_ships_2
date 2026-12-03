use godot::prelude::*;

/// A strip of the map running from our spawn toward the enemy's, between two offsets across the battle line.
#[derive(Clone, Copy, Debug)]
pub struct Column {
    pub origin: Vector2,
    pub right: Vector2,
    pub u0: f32,
    pub u1: f32,
}

impl Column {
    pub fn lat(&self, p: Vector2) -> f32 {
        (p - self.origin).dot(self.right)
    }

    pub fn contains(&self, p: Vector2) -> bool {
        (self.u0..=self.u1).contains(&self.lat(p))
    }

    /// `p` moved straight across the line into the column.
    pub fn clamp(&self, p: Vector2) -> Vector2 {
        let u = self.lat(p);
        p + self.right * (u.clamp(self.u0, self.u1) - u)
    }

    pub fn centre(&self) -> f32 {
        0.5 * (self.u0 + self.u1)
    }
}

pub const UPDATE_S: f64 = 8.0;
const TURN_MAX: f32 = 15.0 * std::f32::consts::PI / 180.0;
const TURN_MIN: f32 = 5.0 * std::f32::consts::PI / 180.0;
/// Beyond the enemy's lateral span on each side.
const FRONT_PAD_M: f32 = 8000.0;
const SHIFT_MAX_M: f32 = 2000.0;
const SHIFT_MIN_M: f32 = 500.0;

/// The battle line: perpendicular to our centroid -> the enemy's, across the enemy front, split into one column per bot.
pub struct Line {
    pub origin: Vector2,
    pub fwd: Vector2,
    pub right: Vector2,
    pub u0: f32,
    pub u1: f32,
    /// Ship id per column, in lateral order.
    pub ids: Vec<i64>,
    lo: Vector2,
    hi: Vector2,
    pub next: f64,
}

impl Line {
    pub fn new(own: Vector2, enemy: Vector2, lo: Vector2, hi: Vector2) -> Self {
        let fwd = (enemy - own).normalized_or_zero();
        let mut l = Line { origin: own, fwd, right: Vector2::new(fwd.y, -fwd.x), u0: 0.0, u1: 0.0, ids: Vec::new(), lo, hi, next: 0.0 };
        (l.u0, l.u1) = l.map_span();
        l
    }

    fn map_span(&self) -> (f32, f32) {
        let (lo, hi) = (self.lo, self.hi);
        let us = [lo, hi, Vector2::new(lo.x, hi.y), Vector2::new(hi.x, lo.y)].map(|c| (c - self.origin).dot(self.right));
        (us.iter().copied().fold(f32::INFINITY, f32::min), us.iter().copied().fold(f32::NEG_INFINITY, f32::max))
    }

    /// Turns toward the enemy's weighted centre and spans its front, both rate-limited so held stations survive.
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
                self.right = Vector2::new(self.fwd.y, -self.fwd.x);
            }
        }
        let lat = |p: Vector2| (p - self.origin).dot(self.right);
        let (m0, m1) = self.map_span();
        let e0 = enemies.iter().map(|e| lat(e.0)).fold(f32::INFINITY, f32::min) - FRONT_PAD_M;
        let e1 = enemies.iter().map(|e| lat(e.0)).fold(f32::NEG_INFINITY, f32::max) + FRONT_PAD_M;
        let step = |cur: f32, to: f32| if (to - cur).abs() < SHIFT_MIN_M { cur } else { cur + (to - cur).clamp(-SHIFT_MAX_M, SHIFT_MAX_M) };
        self.u0 = step(self.u0, e0.max(m0)).max(m0);
        self.u1 = step(self.u1, e1.min(m1)).min(m1);
    }

    /// Living ships keep their lateral order; a change in who is alive re-deals the columns in that order.
    pub fn seat(&mut self, ships: &[(i64, Vector2)]) {
        let alive = |id: &i64| ships.iter().any(|s| s.0 == *id);
        let same = self.ids.len() == ships.len() && self.ids.iter().all(alive);
        if same {
            return;
        }
        let mut order: Vec<(i64, f32)> = ships.iter().map(|&(id, p)| {
            let kept = self.ids.iter().position(|x| *x == id);
            (id, kept.map_or_else(|| (p - self.origin).dot(self.right), |k| self.u0 + (k as f32 + 0.5) * self.width(self.ids.len())))
        }).collect();
        order.sort_by(|a, b| a.1.total_cmp(&b.1));
        self.ids = order.into_iter().map(|o| o.0).collect();
    }

    fn width(&self, n: usize) -> f32 {
        (self.u1 - self.u0) / n.max(1) as f32
    }

    pub fn column(&self, id: i64) -> Option<Column> {
        let k = self.ids.iter().position(|x| *x == id)?;
        let w = self.width(self.ids.len());
        Some(Column { origin: self.origin, right: self.right, u0: self.u0 + k as f32 * w, u1: self.u0 + (k + 1) as f32 * w })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line() -> Line {
        Line::new(Vector2::new(0.0, -10000.0), Vector2::new(0.0, 10000.0), Vector2::new(-12000.0, -12000.0), Vector2::new(12000.0, 12000.0))
    }

    #[test]
    fn columns_tile_the_line_in_lateral_order() {
        let mut l = line();
        l.seat(&[(1, Vector2::new(5000.0, -9000.0)), (2, Vector2::new(-5000.0, -9000.0)), (3, Vector2::new(0.0, -9000.0))]);
        let c = [2, 3, 1].map(|id| l.column(id).unwrap());
        assert!((c[0].u1 - c[1].u0).abs() < 1e-3 && (c[1].u1 - c[2].u0).abs() < 1e-3);
        assert!((c[0].u0 - l.u0).abs() < 1e-3 && (c[2].u1 - l.u1).abs() < 1e-3);
        assert!(c[1].contains(l.origin + l.right * c[1].centre() + l.fwd * 3000.0));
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
    fn aim_turns_capped_and_spans_the_enemy_front() {
        let mut l = line();
        let own = [Vector2::new(0.0, -9000.0)];
        let enemies = [(Vector2::new(-9000.0, 0.0), 1.0)];
        l.aim(&own, &enemies);
        assert!((l.fwd.angle_to(Vector2::new(0.0, 1.0)).abs() - TURN_MAX).abs() < 1e-3);
        for _ in 0..20 {
            l.aim(&own, &enemies);
        }
        let want = (enemies[0].0 - own[0]).normalized();
        assert!(l.fwd.angle_to(want).abs() < TURN_MIN);
        let e = (enemies[0].0 - l.origin).dot(l.right);
        assert!((l.u0 - (e - FRONT_PAD_M)).abs() < SHIFT_MIN_M + 1.0 || l.u0 >= l.map_span().0 - 1.0);
        assert!(l.u1 - l.u0 <= 2.0 * FRONT_PAD_M + 2.0 * SHIFT_MIN_M);
    }

    #[test]
    fn clamp_moves_across_only() {
        let l = line();
        let c = Column { origin: l.origin, right: l.right, u0: 0.0, u1: 1000.0 };
        let q = c.clamp(Vector2::new(-5000.0, 4000.0));
        assert!(c.contains(q));
        assert!(((q - Vector2::new(-5000.0, 4000.0)).dot(l.fwd)).abs() < 1e-2);
    }
}
