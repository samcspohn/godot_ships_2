use godot::prelude::*;

use std::collections::{HashMap, HashSet};

use super::enemies::EnemyService;
use super::params::Aptitude;
use super::snapshot::{HullClass, ShipState};
use super::cover::{self, CoverArgs};
use super::line::Column;
use super::station::{Found, Req, WINDOW_M};

const HOLD_S: f64 = 20.0;
/// Torpedo runs and disengages are searched afresh this often.
const REPLAN_FAST_S: f64 = 1.0;
/// SHIPS_BOT5_RESCAN_S: open-water engage stations are searched afresh this often and arriving does not end them;
/// unset or 0 keeps HOLD_S and re-plans on arrival.
fn rescan_s() -> Option<f64> {
    static S: std::sync::OnceLock<Option<f64>> = std::sync::OnceLock::new();
    *S.get_or_init(|| std::env::var("SHIPS_BOT5_RESCAN_S").ok().and_then(|v| v.parse::<f64>().ok()).filter(|&s| s > 0.0))
}
const ANCHOR_MOVE_M: f32 = 1200.0;
const BAND_SLACK_M: f32 = 500.0;
const OUT_OF_BAND_HOLD_S: f64 = 4.0;
const TARGET_SWITCH: f32 = 1.25;
const TARGET_SWITCH_FAST: f32 = 2.5;
const TARGET_HOLD_S: f64 = 8.0;
/// Threat (v4's scale): disengage at or above, re-engage at or below; past FORCE the cooldown is waived.
pub const DISENGAGE_THREAT: f32 = 0.4;
/// Threat that starts a disengage regardless of the race (DISENGAGE_THREAT only calibrates the horizon).
const DISENGAGE_AT: f32 = 0.5;
pub const REENGAGE_THREAT: f32 = 0.35;
const DISENGAGE_FORCE_THREAT: f32 = 0.6;
const DISENGAGE_COOLDOWN_S: f64 = 15.0;
/// Staying out, we must outlive the time to win by this.
pub const STAY_MARGIN: f32 = 1.25;
/// Full aggression shrinks the time to win a ship must outlive by e^this.
const AGGRESSION_STAY: f32 = 0.7;
const FOCUS_BONUS: f32 = 0.3;
/// A target our shells cannot clear terrain to from here keeps this share of its score.
const NO_SHOT_W: f32 = 0.2;
const HOLD_RADIUS_M: f32 = 400.0;
/// Where a kite plan points until drive's per-tick kite takes over.
const KITE_LEG_M: f32 = 3000.0;
/// v4 SkillDisengage.kite_dir: the leg's end is kept this far inside the map, the leg turned off straight away
/// in KITE_OFF_STEP steps up to KITE_OFF_MAX, our moving side first.
const KITE_EDGE_M: f32 = 500.0;
const KITE_OFF_STEP: f32 = 15.0 * std::f32::consts::PI / 180.0;
const KITE_OFF_MAX: f32 = 150.0 * std::f32::consts::PI / 180.0;
const BLOCKED_RELEASE_S: f32 = 3.0;
/// Guns blocked on the way are expected; only blocked at the station releases it.
const BLOCKED_AT_M: f32 = 1000.0;
/// Farthest a run station sits, as a share of torpedo range.
const TORP_RUN_RANGE: f32 = 0.7;
const TORP_EDGE_PAD_M: f32 = 100.0;
const SPOT_TARGET_W: f32 = 1.5;
/// Shooting outside our flank is worth this share: taken when nothing of ours is in reach.
const OFF_FLANK_W: f32 = 0.4;
/// An expired station that still scores this share of what it did when set is held again without a search.
const HOLD_AGAIN: f32 = 0.75;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Posture {
    Engage,
    TorpRun,
    Disengage,
}

impl Posture {
    pub fn name(self) -> &'static str {
        match self {
            Posture::Engage => "engage",
            Posture::TorpRun => "torp_run",
            Posture::Disengage => "disengage",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub posture: Posture,
    pub station: Vector2,
    pub anchor: Vector2,
    pub heading: f32,
    pub heading_weight: f32,
    pub hold_radius: f32,
    pub set_at: f64,
    pub hold_until: f64,
    pub serial: u32,
    /// Station checked navigable with a clear shot at the anchor.
    pub shot: bool,
    /// Station net when set (HP share per minute), to judge it again on expiry.
    pub score: f32,
    /// Hold fire: the station spots unseen.
    pub dark: bool,
    pub anchor_id: Option<i64>,
    /// Kiting: drive steers straight away from the guns on us each tick instead of to `station`.
    pub kite: bool,
    /// Heading to or holding hidden cover.
    pub cover: bool,
    /// Cover whose every neighbour is cover too.
    pub deep: bool,
    /// A dark destroyer closing on a belief to light it.
    pub hunt: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Assignment {
    /// Why a torpedo run was declined (torp_station).
    pub run_decline: Option<&'static str>,
    pub target: Option<i64>,
    pub target_since: f64,
    pub last_threat: f64,
    pub dis_since: f64,
    pub dis_left: f64,
    /// Our shells clear terrain to the target from where we are.
    pub clear: bool,
    pub cover: CoverState,
    /// v4 _dark_hold: left a disengage that was hiding us; guns stay quiet until firing from here is safe or we are pinned.
    pub dark_latch: bool,
    /// The disengage's cone: turned onto the station we could not reach alive, ahead only (a brawler's tuck).
    pub dis_toward: Vector2,
    pub dis_ahead: bool,
    pub shelter_until: f64,
    pub spot: super::spot::SpotState,
    /// Which branch made this pass's engage plan, for telemetry.
    pub source: Option<&'static str>,
    /// Telemetry: the test that dropped a held engage station after its anchor moved.
    pub moved_fail: Option<&'static str>,
    /// Telemetry: no enemy in reach of our sector to build the station on.
    pub pick: Option<&'static str>,
}

impl Default for Assignment {
    fn default() -> Self {
        Assignment { run_decline: None, target: None, target_since: f64::NEG_INFINITY, last_threat: f64::NEG_INFINITY, dis_since: f64::NEG_INFINITY,
            dis_left: f64::NEG_INFINITY, clear: false, cover: CoverState::default(), dark_latch: false, dis_toward: Vector2::INF, dis_ahead: false, shelter_until: f64::NEG_INFINITY,
            spot: Default::default(), source: None, moved_fail: None, pick: None }
    }
}

/// v4 SkillCover's and SkillFight._checkpoint's memory.
#[derive(Clone, Copy, Debug)]
pub struct CoverState {
    pub searched: f64,
    /// A station lost to its own test: the next search starts there.
    pub resume: Vector2,
    pub blocked_since: f64,
    pub target_at: f64,
    pub idle_since: f64,
    pub cp_d: f32,
    pub cp_at: Vector2,
    /// Held but never shot from: the bot keeps it out of searches a while.
    pub block: Option<Vector2>,
}

impl Default for CoverState {
    fn default() -> Self {
        CoverState { searched: f64::NEG_INFINITY, resume: Vector2::INF, blocked_since: f64::INFINITY, target_at: f64::NEG_INFINITY,
            idle_since: f64::INFINITY, cp_d: f32::INFINITY, cp_at: Vector2::INF, block: None }
    }
}

/// The enemies this bot answers for: belief contacts of its flank(s), and the nearest such group's centre.
pub struct FlankView {
    pub ids: HashSet<i64>,
    pub centre: Option<Vector2>,
}

/// What the hive knows about one bot when it resolves it.
pub fn engage_band(r: f32) -> (f32, f32) {
    ((r - super::trade::BAND_MIN_M).max(0.0), r)
}

pub struct Member<'a> {
    pub me: &'a ShipState,
    /// v4 smoothed_engagement_range: the ring with no enemy to trade against.
    pub engage_r: f32,
    pub aggression: f32,
    pub apt: Aptitude,
    pub plan: Option<Plan>,
    pub assign: Assignment,
    /// Seconds the guns recently could not clear terrain to the target.
    pub blocked_s: f32,
    /// Torpedo range and whether any launcher is loaded.
    pub torp: Option<(f32, bool)>,
    pub flank: Option<FlankView>,
    /// The bot's strip of the battle line: every station lies in it.
    pub column: Option<Column>,
    /// Enemies some cell of our sector shoots within their band; None without sectors.
    pub sector_targets: Option<HashSet<i64>>,
    /// Lattice cells in our sector (all of them without sectors) our hull clears.
    pub sector_cells: Vec<Vector2>,
    /// Soft sectors: our own sector inside the wider `column`.
    pub prefer: Option<Column>,
    /// v4 dueling(): a duel we expect to win holds Disengage off.
    pub dueling: bool,
    pub danger: Danger,
    /// Per enemy, the range band its trade (or our spot role) holds us to.
    pub bands: HashMap<i64, (f32, f32)>,
    /// Secondaries win this fight up close: push, never kite.
    pub brawl: bool,
    /// Bearing straight away from the enemies we are too close to by their trade; stations only within its cone.
    pub kite_axis: Option<f32>,
    /// v4 SkillDisengage._threat_axis toward the guns; None: the priority's bearing.
    pub threat_axis: Option<f32>,
    /// A gun is on us: its shells landed within ON_US_RELOADS, or shells aimed near us are in the air.
    pub fired_on: bool,
    /// Enemy shells aimed near us are in the air.
    pub under_fire: bool,
    /// Not a destroyer, brawler or its flank's spotter: may fight from, and fall back to, hidden cover.
    pub cover_ok: bool,
    /// Lit and seen at concealment by a known enemy: dark water is out and the guns stay on.
    pub pinned: bool,
    pub brawler: bool,
    /// v4 crossfire_arc: the arc holding the bearings of every lit enemy in range of us.
    pub crossfire: f32,
    /// Map min and max corners.
    pub bounds: Option<(Vector2, Vector2)>,
    /// A destroyer: v4 DDBehavior's Spot ladder.
    pub spot_dd: bool,
    /// Our spot contract.
    pub spot_for: Option<i64>,
    /// A spot point (contract: true, dark) or the belief a dark torpedo boat sails at until it lights something.
    pub hunt: Option<(i64, Vector2, bool, bool)>,
    /// v4 spot_holding's test: we light an enemy a friend has in gun range.
    pub spot_lights: bool,
    /// The torpedo rule's target (torp_pick); the torpedo run sails at it.
    pub torp_target: Option<i64>,
    /// Our smoke is still up: hold Disengage until it fades.
    pub smoke_hold: bool,
    /// In that smoke, an enemy will close inside SMOKE_LEAVE_M or its sensor reach within SMOKE_RUN_LEAD_S.
    pub smoke_run: bool,
    /// Offensive smoke: hold in the cloud at this point, fighting this target.
    pub smoke_fight: Option<(Vector2, i64)>,
    /// A ram leg runs for our cover plan and has not settled on the rock: hold the plan through going dark.
    pub ram_commit: bool,
}

/// The fire on one bot, v4's threat: 1 - exp(-horizon / time to die).
#[derive(Clone, Copy, Debug, Default)]
pub struct Danger {
    pub threat: f32,
    /// Seconds to die under the fire on us, and to sink our target alone; None with nothing to beat.
    pub ttd: f32,
    pub ttw: Option<f32>,
    /// Seconds to sink our target from where we sit, guns and tubes.
    pub ttw_hold: Option<f32>,
    /// Someone besides us lights our target.
    pub target_lit_by_other: bool,
    /// Island cover leads: open water is a fight we lose here.
    pub cover_first: bool,
    /// Alone in lighting our target: v4 needs_spot, never cover first.
    pub spotting: bool,
    /// Exposure (HP share per minute) a station may carry and still score under REENGAGE_THREAT.
    pub safe_x: f32,
    /// Telemetry: threat and ttd with lost contacts priced whether or not they shoot us.
    pub lost_threat: f32,
    pub lost_ttd: f32,
}

impl Danger {
    /// We outlive the time to win by `margin`, aggression shrinking it.
    pub fn winning(&self, margin: f32, aggression: f32) -> bool {
        self.ttw.is_some_and(|w| self.ttd >= w * margin * (-AGGRESSION_STAY * aggression).exp())
    }
}

/// Time to win must stay under time to die by this factor.
pub fn win_margin(aggression: f32) -> f32 {
    STAY_MARGIN * (-AGGRESSION_STAY * aggression).exp()
}

pub struct Committed {
    pub target: Option<i64>,
    pub clear: bool,
}

/// One bot's decision against the team's view and what earlier bots committed to.
/// `ev(target)`: point-table value per shot now, None without a table.
/// `shot(station, aim)`: station is navigable and our shells clear terrain to `aim`.
/// v4 SkillSpot: (station sailed for, bow-out heading, new or moved station) from the held state and a seed.
pub type SpotFn<'a> = dyn FnMut(&mut super::spot::SpotState, Vector2) -> Option<(Vector2, f32, bool)> + 'a;

#[allow(clippy::too_many_arguments)]
pub fn resolve(m: &Member, en: &EnemyService, committed: &[Committed], now: f64,
        ev: &mut dyn FnMut(&ShipState) -> Option<f32>, shot: &mut dyn FnMut(Vector2, Vector2) -> bool,
        scan: &mut dyn FnMut(&Req) -> Option<Found>, spot: &mut SpotFn, lane: &mut dyn FnMut(Vector2, &ShipState) -> bool)
        -> (Option<Plan>, Assignment, Option<&'static str>) {
    let me = m.me;
    let my = me.p2();
    let delay = m.apt.view_delay_s();
    let view: Vec<(&ShipState, Vector2)> = en.tracks()
        .filter_map(|t| en.pos_at(t.ship.id, now, delay).map(|p| (&t.ship, p)))
        .collect();

    let mut assign = m.assign;
    assign.source = None;
    assign.moved_fail = None;
    let threatened = view.iter().any(|(e, p)| p.distance_to(my) < e.gun_range * 1.05);
    if threatened {
        assign.last_threat = now;
    }

    let d = &m.danger;
    if let Some((at, id)) = m.smoke_fight {
        assign.target = Some(id);
        let tp = en.ship(id).map_or(at, |t| t.p2());
        let p = Plan { posture: Posture::Engage, station: at, anchor: tp, heading: broadside(my, tp, me.heading()), heading_weight: 0.0,
            hold_radius: super::SMOKE_HOLD_M, set_at: now, hold_until: now + HOLD_S, serial: 0, shot: true, score: 0.0, dark: false,
            anchor_id: Some(id), kite: false, cover: false, deep: false, hunt: false };
        let fresh = m.plan.is_none_or(|q| q.station != at);
        return (Some(p), assign, fresh.then_some("smoke_fight"));
    }
    // v4: Disengage runs only while we are lit; in our own smoke, only while the threat would keep a lit disengage going.
    let posture = if m.smoke_hold && (d.threat > REENGAGE_THREAT || m.smoke_run) {
        if !m.plan.is_some_and(|p| p.posture == Posture::Disengage) {
            assign.dis_since = now;
            (assign.dis_toward, assign.dis_ahead) = (Vector2::INF, false);
        }
        Posture::Disengage
    } else if m.plan.is_some_and(|p| p.posture == Posture::Disengage) {
        if m.ram_commit && m.plan.is_some_and(|p| p.cover) {
            Posture::Disengage
        } else if !me.seen || m.dueling {
            assign.dis_left = now;
            Posture::Engage
        } else if d.threat > REENGAGE_THREAT {
            Posture::Disengage
        } else {
            assign.dis_left = now;
            Posture::Engage
        }
    } else if me.seen && d.threat > DISENGAGE_AT && !m.dueling
            && (now - assign.dis_left >= DISENGAGE_COOLDOWN_S || d.threat >= DISENGAGE_FORCE_THREAT) {
        assign.dis_since = now;
        (assign.dis_toward, assign.dis_ahead) = (Vector2::INF, false);
        Posture::Disengage
    } else {
        Posture::Engage
    };
    match m.plan {
        _ if posture == Posture::Disengage => assign.dark_latch = false,
        Some(p) if p.posture == Posture::Disengage => assign.dark_latch = p.dark,
        _ => {}
    }
    if assign.dark_latch && (me.seen && m.pinned || d.threat < DISENGAGE_THREAT) {
        assign.dark_latch = false;
    }
    let dis = (assign.dis_toward, assign.dis_ahead);

    let ours = |e: &ShipState, _: Vector2| m.sector_targets.as_ref().is_none_or(|s| s.contains(&e.id));
    assign.target = pick_target(m, en, committed, now, &mut assign, ev, &mut |p| shot(my, p), &|e| ours(e, e.p2()));
    let (lo, hi) = engage_band(m.engage_r);
    let run_target = m.torp_target.and_then(|id| en.live_ship(id));
    let run = match (posture, m.torp, run_target) {
        (Posture::Engage, Some((range, _)), Some(t)) if me.torp_boat() => Some(if super::sector_fix_on() { torp_station(t, range, me, my, en, &m.sector_cells, m.prefer, lane) } else { torp_station_ring(t, range, me, my, en, m.column, lane) }),
        _ => None,
    };
    // Reached with tubes still loading: a dark destroyer hunts meanwhile instead of idling there.
    let run = run.map(|r| r.and_then(|st| if m.hunt.is_some() && m.torp.is_some_and(|t| !t.1) && st.distance_to(my) < HOLD_RADIUS_M { Err("torp_run_reloading") } else { Ok(st) }));
    assign.run_decline = run.and_then(|r| r.err());
    let run_station = run.and_then(|r| r.ok());
    let posture = if run_station.is_some() { Posture::TorpRun } else { posture };

    let nearest = |it: &mut dyn Iterator<Item = (Option<i64>, Vector2)>| it.min_by(|a, b| a.1.distance_to(my).total_cmp(&b.1.distance_to(my)));
    let in_view = |id: i64| view.iter().find(|(e, p)| e.id == id && ours(e, *p)).map(|&(e, p)| (Some(e.id), p));
    let spot_view = |id: i64| view.iter().find(|(e, _)| e.id == id).map(|&(e, p)| (Some(e.id), p));
    let picked = m.spot_for.filter(|_| me.class != HullClass::Dd).and_then(spot_view)
        .or_else(|| assign.target.and_then(in_view))
        .or_else(|| m.plan.and_then(|p| p.anchor_id).and_then(in_view))
        .or_else(|| nearest(&mut view.iter().filter(|(e, p)| ours(e, *p)).map(|&(e, p)| (Some(e.id), p))));
    assign.pick = picked.is_none().then_some("picked_none_in_sector");
    let contact = picked.map(|c| c.1);
    let anchor = m.flank.as_ref().and_then(|f| f.centre).or(contact).unwrap_or(my);
    let lost_shot = |p: &Plan, shot: &mut dyn FnMut(Vector2, Vector2) -> bool|
        !p.kite && p.shot && picked.and_then(|c| c.0).is_some() && !shot(p.station, contact.unwrap_or(anchor));

    let (lo, hi) = picked.and_then(|c| c.0).and_then(|id| m.bands.get(&id).copied()).unwrap_or((lo, hi));
    let threat_axis = m.threat_axis.or_else(|| contact.filter(|c| c.distance_to(my) > 1.0).map(|c| (c - my).x.atan2((c - my).y)));
    let cones = match threat_axis {
        Some(a) => vec![(wrap(a + std::f32::consts::PI), 1.0)],
        None => m.kite_axis.map(|a| (a, 1.0)).into_iter().collect(),
    };
    let kite = m.kite_axis.filter(|_| !m.brawl);
    // Under fire and seen, stations lie on the threat axis, toward or away: no broadside run across the guns.
    let fire_cones = threat_axis.filter(|_| me.seen && m.fired_on && super::env_on("SHIPS_BOT5_FIRE_CONES")).map(|a| vec![a, wrap(a + std::f32::consts::PI)]);
    let req = |keep: Option<Vector2>, avoid: Option<Vector2>, only: Option<Vector2>| Req {
        anchor, target: picked.and_then(|c| c.0), lo, hi, keep, avoid, only,
        cover: None, escape: false, cones: kite.filter(|_| only.is_none()).map(|a| (a, 1.0)).into_iter().collect(), hide: None,
        fire_cones: fire_cones.clone().filter(|_| only.is_none()).unwrap_or_default(), moved_from: None, loose: false, aim: contact,
    };
    // v4 SkillDisengage.execute: CONE on the threat axis toward the guns, the away end at AWAY_RATIO; once the bow points
    // off the threat only the away cone (ahead_only: only toward); the cone turned at most CONE onto `toward`.
    let defense = |(toward, ahead): (Vector2, bool)| {
        let half = super::station::CONE_HALF;
        let axis0 = threat_axis.unwrap_or(f32::INFINITY);
        let (mut axis, mut ratio) = (axis0, cover::AWAY_RATIO);
        if ahead {
            ratio = f32::INFINITY;
        } else if axis0.is_finite() && wrap(me.heading() - axis0).abs() > std::f32::consts::FRAC_PI_2 {
            axis = wrap(axis0 + std::f32::consts::PI);
            ratio = f32::INFINITY;
        }
        if toward.is_finite() && axis.is_finite() {
            let off = wrap((toward - my).x.atan2((toward - my).y) - axis);
            if off.abs() <= std::f32::consts::FRAC_PI_2 + half {
                axis = wrap(axis + off.clamp(-half, half));
            }
        }
        // v4 SkillCover clip_pos: lit, every enemy within our concealment keeps the station on its side of us.
        let clip = if me.seen { view.iter().map(|&(_, p)| p).filter(|p| p.distance_to(my) <= me.conceal).collect() } else { Vec::new() };
        CoverArgs { offense: false, axis, cone_half: half, away_ratio: ratio, near: None, clip, exclude: Vec::new(),
            shield_ok: true, from: my, deep_only: false, allow_dark: !m.pinned }
    };
    let off_cone = |p: &Plan| !p.kite && !p.cover && kite.is_some_and(|a| {
        let d = p.station - my;
        d.length() < p.hold_radius || wrap(d.x.atan2(d.y) - a).abs() > super::station::CONE_HALF
    });
    let kite_leg = |axis: f32| {
        let leg = |a: f32| my + Vector2::new(a.sin(), a.cos()) * KITE_LEG_M;
        let inside = |q: Vector2| m.column.is_none_or(|c| c.contains(q)) && m.bounds.is_none_or(|(lo, hi)|
            q.x >= lo.x + KITE_EDGE_M && q.x <= hi.x - KITE_EDGE_M && q.y >= lo.y + KITE_EDGE_M && q.y <= hi.y - KITE_EDGE_M);
        let v = Vector2::new(me.vel.x, me.vel.z);
        let moving = if v.length() > 2.0 { v.x.atan2(v.y) } else { me.heading() };
        let side = if wrap(moving - axis) >= 0.0 { 1.0 } else { -1.0 };
        let mut off = 0.0;
        while off <= KITE_OFF_MAX {
            if let Some(q) = [side, -side].into_iter().map(|s| leg(axis + s * off)).find(|&q| inside(q)) {
                return q;
            }
            off += KITE_OFF_STEP;
        }
        m.column.map_or(leg(axis), |c| c.clamp(leg(axis)))
    };
    let hide_req = |keep: Option<Vector2>, only: Option<Vector2>, a: CoverArgs| Req { anchor: my, target: None, lo: 0.0, hi: me.gun_range, keep,
        avoid: None, only, cover: None, escape: true, cones: Vec::new(), hide: Some(a), fire_cones: Vec::new(), moved_from: None, loose: false,
        aim: None };
    let escape = |scan: &mut dyn FnMut(&Req) -> Option<Found>, keep: Option<Vector2>, dis: (Vector2, bool)| {
        let hid = scan(&Req { cones: cones.clone(), ..hide_req(keep, None, defense(dis)) });
        if let Some(f) = hid {
            return Plan { posture: Posture::Disengage, station: f.station, anchor, heading: 0.0, heading_weight: 0.0,
                hold_radius: HOLD_RADIUS_M, set_at: now, hold_until: now + REPLAN_FAST_S, serial: 0, shot: false, score: f.net, dark: f.dark,
                anchor_id: None, kite: false, cover: true, deep: false, hunt: false };
        }
        if let Some(&(axis, _)) = cones.first().filter(|_| me.seen) {
            return Plan { posture: Posture::Disengage, station: kite_leg(axis), anchor, heading: 0.0, heading_weight: 0.0,
                hold_radius: HOLD_RADIUS_M, set_at: now, hold_until: now + REPLAN_FAST_S, serial: 0, shot: false, score: 0.0, dark: false,
                anchor_id: None, kite: true, cover: false, deep: false, hunt: false };
        }
        let f = scan(&Req { cones: if me.seen { cones.clone() } else { Vec::new() }, hide: None, ..hide_req(keep, None, defense(dis)) });
        let (station, dark) = f.map_or((m.column.map_or(my, |c| c.clamp(my)), false), |f| (f.station, f.dark));
        Plan { posture: Posture::Disengage, station, anchor, heading: 0.0, heading_weight: 0.0, hold_radius: HOLD_RADIUS_M,
            set_at: now, hold_until: now + REPLAN_FAST_S, serial: 0, shot: false, score: f.map_or(0.0, |f| f.net), dark, anchor_id: None,
            kite: f.is_some_and(|f| f.kite), cover: false, deep: false, hunt: false }
    };
    let went_dark = |p: &Plan| p.posture == Posture::Disengage && p.kite && m.cover_ok && !me.seen;
    let hold_fail = |p: &Plan, scan: &mut dyn FnMut(&Req) -> Option<Found>, loose: bool| -> Option<&'static str> {
        if p.cover {
            return scan(&hide_req(None, Some(p.station), defense(dis))).is_none().then_some("hidden_lost");
        }
        let r = if loose { Req { target: None, loose: true, ..req(None, None, Some(p.station)) } } else { req(None, None, Some(p.station)) };
        match scan(&r) {
            None => Some("unscored"),
            Some(f) if f.net < 0.0 => Some("negative"),
            Some(f) if f.net < HOLD_AGAIN * p.score => Some("weaker"),
            Some(f) if f.dark != p.dark => Some("dark_changed"),
            Some(_) => None,
        }
    };
    let still_good = |p: &Plan, scan: &mut dyn FnMut(&Req) -> Option<Found>| hold_fail(p, scan, false).is_none();
    let shot_target = picked.and_then(|c| c.0).filter(|&id| assign.target == Some(id));

    // v4 DDBehavior: a held spot station that lights a friend's target stands; else the torpedo boat pushes on its
    // run and the gunboat fights a shootable contact; else Spot. A torpedo boat Spot declines, lit with enemies seen,
    // disengages (dd_no_spot).
    if m.spot_dd && posture != Posture::Disengage {
        let was = assign.spot.on();
        let holding = was && m.spot_lights && d.threat < DISENGAGE_THREAT;
        let fights = if me.torp_boat() { posture == Posture::TorpRun } else { assign.target.is_some() };
        if holding || !fights {
            let seed = m.plan.filter(|_| !was).map_or(Vector2::INF, |p| p.station);
            let mut st = assign.spot;
            if let Some((station, heading, moved)) = spot(&mut st, seed) {
                assign.spot = st;
                let p = Plan { posture: Posture::Engage, station, anchor, heading, heading_weight: 0.0, hold_radius: me.length * 0.5,
                    set_at: now, hold_until: now + HOLD_S, serial: 0, shot: false, score: 0.0, dark: true, anchor_id: picked.and_then(|c| c.0),
                    kite: false, cover: false, deep: false, hunt: false };
                let reason = if !was { Some(if holding { "spot_hold" } else { "spot" }) } else if moved { Some("spot_moved") } else { None };
                return (Some(p), assign, reason);
            }
            assign.spot = Default::default();
            if me.torp_boat() && me.seen && view.iter().any(|(e, _)| e.seen) {
                assign.dis_since = now;
                (assign.dis_toward, assign.dis_ahead) = (Vector2::INF, false);
                return (Some(escape(scan, None, (Vector2::INF, false))), assign, Some("dd_no_spot"));
            }
        }
    }
    assign.spot = Default::default();

    if let Some((id, at, contract, dark)) = m.hunt.filter(|_| posture == Posture::Engage) {
        let why = match m.plan {
            Some(p) if p.hunt => (p.anchor_id != Some(id)).then_some("hunt_next").or((p.station.distance_to(at) >= HUNT_MOVE_M).then_some("hunt_moved")),
            Some(p) if !contract && p.posture == Posture::Engage && p.station.distance_to(my) >= p.hold_radius => None,
            _ => Some(if contract { "spot_contract" } else { "hunt" }),
        };
        if why.is_some() || m.plan.is_some_and(|p| p.hunt) {
            assign.source = Some("src_hunt");
            let p = Plan { posture, station: at, anchor: at, heading: broadside(my, at, me.heading()), heading_weight: 0.0, hold_radius: HOLD_RADIUS_M,
                set_at: now, hold_until: now + HOLD_S, serial: 0, shot: false, score: 0.0, dark, anchor_id: Some(id), kite: false,
                cover: false, deep: false, hunt: true };
            return (Some(p), assign, why);
        }
    }

    let out_of_band = |p: &Plan| p.posture == Posture::Engage && !p.cover && !p.kite
        && now - p.set_at >= OUT_OF_BAND_HOLD_S && contact.is_some_and(|c| p.station.distance_to(c) > hi + BAND_SLACK_M);
    // v4 _keep_mode STATION.
    if let Some(p) = m.plan {
        let blocked = blocked(m, &p, my, assign.target);
        let rescan = rescan_s().is_some() && p.posture == Posture::Engage && !p.cover;
        let arrived = p.posture == Posture::Engage && !rescan && p.station.distance_to(my) < p.hold_radius;
        let moved = p.posture == Posture::Engage && p.anchor.distance_to(anchor) >= ANCHOR_MOVE_M;
        let recheck = !p.kite && moved || p.cover && p.posture == Posture::Disengage;
        let committed = m.ram_commit && p.cover;
        let fail = if p.posture != posture { Some("posture") }
            else if committed { None }
            else if p.hunt { Some("hunt_found") }
            else if blocked { Some("blocked") }
            else if p.posture == Posture::Engage && m.column.is_some_and(|c| !c.contains(p.station)) { Some("column") }
            else if out_of_band(&p) { Some("out_of_band") }
            else if let Some(f) = recheck.then(|| hold_fail(&p, scan, moved && !p.kite)).flatten() { Some(f) }
            else if lost_shot(&p, shot) { Some("lost_shot") }
            else if off_cone(&p) { Some("off_cone") }
            else if p.posture == Posture::Engage && p.kite != kite.is_some() { Some("kite") }
            else if went_dark(&p) { Some("went_dark") }
            else if !(p.shot || p.posture != Posture::Engage || shot_target.is_none()) { Some("unshot") }
            else { None };
        let fine = fail.is_none();
        if moved && p.posture == Posture::Engage {
            assign.moved_fail = Some(fail.unwrap_or("kept"));
        }
        let again = fine && !rescan && (now >= p.hold_until || arrived) && posture == Posture::Engage
            && (p.kite || (!(arrived && !p.cover && assign.target.is_none()) && still_good(&p, scan)));
        if fine && (committed || (now < p.hold_until && !arrived) || again) {
            assign.source = if committed { Some("src_ram_hold") } else { (p.posture == Posture::Engage).then_some(if p.cover { "src_held_cover" } else { "src_held" }) };
            let mut p = p;
            if again {
                p.hold_until = now + HOLD_S;
            }
            if p.kite && (again || moved) {
                if let Some(a) = kite {
                    p.station = kite_leg(a);
                }
            }
            p.heading = broadside(my, anchor, me.heading());
            if moved || p.posture != Posture::Engage {
                p.anchor = anchor;
            }
            return (Some(p), assign, None);
        }
    }
    let blocked = m.plan.is_some_and(|p| blocked(m, &p, my, assign.target));
    let reason = match m.plan {
        None => "first",
        Some(p) if p.posture != posture => "posture",
        Some(p) if p.hunt => "hunt_found",
        Some(_) if blocked => "blocked",
        Some(p) if p.cover && p.posture == Posture::Disengage => "dis_cover_lost",
        Some(p) if p.posture == Posture::Engage && m.column.is_some_and(|c| !c.contains(p.station)) => "column",
        Some(p) if out_of_band(&p) => "out_of_band",
        Some(p) if p.posture == Posture::Engage && p.anchor.distance_to(anchor) >= ANCHOR_MOVE_M => "anchor_moved",
        Some(p) if off_cone(&p) => "ring_kite",
        Some(p) if went_dark(&p) => "went_dark",
        Some(p) if p.posture == Posture::Engage && !p.cover && p.kite != kite.is_some() => "kite_end",
        Some(p) if p.posture == Posture::Engage && !p.shot && shot_target.is_some() => "unshot",
        Some(p) if p.station.distance_to(my) < p.hold_radius && (rescan_s().is_none() || p.posture != Posture::Engage || p.cover) => "arrived",
        Some(p) if now < p.hold_until => "no_shot",
        Some(_) => "expired",
    };

    let plan = match posture {
        Posture::Engage => {
            let prev = m.plan.filter(|p| p.posture == Posture::Engage && !p.cover);
            let keep = prev.filter(|_| matches!(reason, "expired" | "anchor_moved")).map(|p| p.station);
            let avoid = prev.filter(|_| matches!(reason, "arrived" | "blocked")).map(|p| p.station);
            let station_plan = |f: &Found| Plan { posture, station: f.station, anchor, heading: broadside(my, anchor, me.heading()),
                heading_weight: 0.0, hold_radius: HOLD_RADIUS_M, set_at: now, hold_until: now + rescan_s().unwrap_or(HOLD_S), serial: 0,
                shot: f.shot, score: f.net, dark: f.dark, anchor_id: picked.and_then(|c| c.0), kite: false, cover: false, deep: false, hunt: false };
            if let Some(a) = kite {
                assign.source = Some("src_kite");
                return (Some(Plan { posture, station: kite_leg(a), anchor, heading: broadside(my, anchor, me.heading()),
                    heading_weight: 0.0, hold_radius: HOLD_RADIUS_M, set_at: now, hold_until: now + rescan_s().unwrap_or(HOLD_S), serial: 0, shot: true, score: 0.0,
                    dark: false, anchor_id: picked.and_then(|c| c.0), kite: true, cover: false, deep: false, hunt: false }), assign, Some(reason));
            }
            let moved_from = Some((my, prev.filter(|p| p.station.distance_to(my) <= WINDOW_M).map_or(0.0, |p| p.score)));
            if let Some(f) = scan(&Req { moved_from, ..req(keep, avoid, None) }) {
                assign.source = Some(if f.sit { "src_station_sit" } else if f.negative { "src_station_negative" } else { "src_station" });
                return (Some(station_plan(&f)), assign, Some(reason));
            }
            assign.source = Some("src_station_none");
            return (None, assign, None);
        }
        Posture::TorpRun => {
            let (t, station) = (run_target.unwrap(), run_station.unwrap());
            let tp = t.p2();
            Plan { posture, station, anchor: tp, heading: broadside(my, tp, me.heading()),
                heading_weight: 0.0, hold_radius: HOLD_RADIUS_M, set_at: now, hold_until: now + REPLAN_FAST_S, serial: 0, shot: false,
                score: 0.0, dark: true, anchor_id: Some(t.id), kite: false, cover: false, deep: false, hunt: false }
        }
        Posture::Disengage => {
            let keep = m.plan.filter(|p| p.posture == Posture::Disengage && reason == "expired").map(|p| p.station);
            escape(scan, keep, dis)
        }
    };
    (Some(plan), assign, Some(reason))
}

const TORP_RUN_TRIES: usize = 12;
const HUNT_MOVE_M: f32 = 500.0;

/// The nearest of our sector's cells from the target's threat radius (our detection by it, or its hydro/radar) out to
/// TORP_RUN_RANGE of the torpedoes, with a clear lane (v4 torp_mask) outside every seen enemy's sight of us or its sensor.
fn torp_station(t: &ShipState, range: f32, me: &ShipState, my: Vector2, en: &EnemyService, cells: &[Vector2], prefer: Option<Column>,
        lane: &mut dyn FnMut(Vector2, &ShipState) -> bool) -> Result<Vector2, &'static str> {
    let sight = me.conceal * crate::bot5::snapshot::SPOT_SAFE;
    let (tp, band) = (t.p2(), torp_band(t, me, range).ok_or("torp_run_reach")?);
    let dark = |st: Vector2| en.live().all(|e| e.p2().distance_to(st) > sight.max(e.sensor_reach()));
    let mut near: Vec<Vector2> = cells.iter().copied().filter(|c| band.contains(&c.distance_to(tp))).collect();
    if near.is_empty() {
        return Err("torp_run_no_cell");
    }
    let key = |c: &Vector2| c.distance_to(my) * (1.0 + prefer.map_or(0.0, |s| crate::bot5::station::SOFT_SECTOR_W * s.off_mid(*c)));
    near.sort_unstable_by(|a, b| key(a).total_cmp(&key(b)));
    let (mut lit, mut blocked) = (false, false);
    for st in near.into_iter().take(TORP_RUN_TRIES) {
        if !dark(st) {
            lit = true;
        } else if !lane(st, t) {
            blocked = true;
        } else {
            return Ok(st);
        }
    }
    Err(if blocked { "torp_run_no_lane" } else if lit { "torp_run_lit" } else { "torp_run_none" })
}

/// Run distances from `t`: outside its sight of us and its sensors, inside TORP_RUN_RANGE of the torpedoes; None if empty.
pub fn torp_band(t: &ShipState, me: &ShipState, range: f32) -> Option<std::ops::RangeInclusive<f32>> {
    let edge = (me.conceal * crate::bot5::snapshot::SPOT_SAFE).max(t.sensor_reach()) + TORP_EDGE_PAD_M;
    (edge <= TORP_RUN_RANGE * range).then_some(edge..=TORP_RUN_RANGE * range)
}

const TORP_LANE_BEARINGS: usize = 16;
const TORP_RUN_LEAD: f32 = 0.7;

/// SHIPS_BOT5_SECTOR_FIX=0 (A/B): the run on bearings around the target's threat radius, the sector a reject.
fn torp_station_ring(t: &ShipState, range: f32, me: &ShipState, my: Vector2, en: &EnemyService, column: Option<Column>,
        lane: &mut dyn FnMut(Vector2, &ShipState) -> bool) -> Result<Vector2, &'static str> {
    let sight = me.conceal * crate::bot5::snapshot::SPOT_SAFE;
    let edge = sight.max(t.sensor_reach()) + TORP_EDGE_PAD_M;
    if edge > TORP_RUN_RANGE * range {
        return Err("torp_run_reach");
    }
    let range = edge;
    let tp = t.p2();
    let away = dir_or(my - tp, Vector2::new(0.0, 1.0));
    let tf = dir_or(Vector2::new(t.vel.x, t.vel.z), Vector2::ZERO);
    let base = dir_or(away + tf * TORP_RUN_LEAD, away);
    let step = std::f32::consts::TAU / TORP_LANE_BEARINGS as f32;
    let dark = |st: Vector2| en.live().all(|e| e.p2().distance_to(st) > sight.max(e.sensor_reach()));
    let (mut lit, mut blocked, mut off) = (false, false, false);
    for k in 0..=TORP_LANE_BEARINGS / 4 {
        for a in if k == 0 { vec![0.0] } else { vec![k as f32 * step, -(k as f32) * step] } {
            let st = tp + base.rotated(a) * range;
            if column.is_some_and(|c| !c.contains(st)) {
                off = true;
            } else if !dark(st) {
                lit = true;
            } else if !lane(st, t) {
                blocked = true;
            } else {
                return Ok(st);
            }
        }
    }
    Err(if blocked { "torp_run_no_lane" } else if lit { "torp_run_lit" } else if off { "torp_run_column" } else { "torp_run_none" })
}

fn dir_or(v: Vector2, fallback: Vector2) -> Vector2 {
    let l = v.length();
    if l > 1e-3 { v / l } else { fallback }
}

fn blocked(m: &Member, p: &Plan, my: Vector2, target: Option<i64>) -> bool {
    m.blocked_s >= BLOCKED_RELEASE_S && target.is_some() && p.station.distance_to(my) < BLOCKED_AT_M
}

fn pick_target(m: &Member, en: &EnemyService, committed: &[Committed], now: f64, assign: &mut Assignment,
        ev: &mut dyn FnMut(&ShipState) -> Option<f32>, clear: &mut dyn FnMut(Vector2) -> bool, ours: &dyn Fn(&ShipState) -> bool)
        -> Option<i64> {
    let me = m.me;
    let team_w = m.apt.team_weight();
    let mut clear_of: Vec<(i64, bool)> = Vec::new();
    let mut score = |e: &ShipState, mult: f32| -> Option<f32> {
        if e.pos.distance_to(me.pos) > me.gun_range {
            return None;
        }
        let v = ev(e)?;
        let hp = (e.hp_frac * e.hp_max).max(1.0);
        let c = clear(e.p2());
        clear_of.push((e.id, c));
        let focus = committed.iter().filter(|c| c.clear && c.target == Some(e.id)).count() as f32;
        let off = if ours(e) { 1.0 } else { OFF_FLANK_W } * if m.spot_for == Some(e.id) { SPOT_TARGET_W } else { 1.0 };
        Some(mult * off * v / hp * if c { 1.0 } else { NO_SHOT_W } * (1.0 + team_w * FOCUS_BONUS * focus))
    };
    let cur = assign.target.and_then(|id| en.shootable(id, now, m.apt));
    let cur_ours = cur.as_ref().is_some_and(|(e, _)| ours(e));
    let cur_score = cur.as_ref().and_then(|(e, mult)| score(e, *mult));
    let mut best: Option<(i64, f32, bool)> = None;
    for (e, mult) in en.shootables(now, m.apt) {
        if let Some(s) = score(&e, mult) {
            if best.is_none_or(|(_, b, _)| s > b) {
                best = Some((e.id, s, ours(&e)));
            }
        }
    }
    let pick = match (cur_score, best) {
        (Some(c), Some((id, b, b_ours))) if id != assign.target.unwrap_or(-1) && b > c * TARGET_SWITCH
            && (now - assign.target_since >= TARGET_HOLD_S || b > c * TARGET_SWITCH_FAST || (!cur_ours && b_ours)) => Some(id),
        (Some(_), _) => assign.target,
        (None, Some((id, _, _))) => Some(id),
        (None, None) => None,
    };
    if pick != assign.target {
        assign.target_since = now;
    }
    drop(score);
    assign.clear = pick.is_some_and(|id| clear_of.iter().any(|&(e, c)| e == id && c));
    pick
}

fn broadside(my: Vector2, anchor: Vector2, heading: f32) -> f32 {
    let d = anchor - my;
    let bearing = d.x.atan2(d.y);
    let a = wrap(bearing + std::f32::consts::FRAC_PI_2);
    let b = wrap(bearing - std::f32::consts::FRAC_PI_2);
    if wrap(a - heading).abs() <= wrap(b - heading).abs() { a } else { b }
}

pub fn wrap(a: f32) -> f32 {
    let t = std::f32::consts::TAU;
    let mut a = (a + std::f32::consts::PI) % t;
    if a < 0.0 {
        a += t;
    }
    a - std::f32::consts::PI
}

