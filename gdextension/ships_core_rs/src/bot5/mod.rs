//! Bot controller v5: team hive + per-bot controllers. See doc/BOT_V5_DESIGN.md.

pub mod cover;
pub mod enemies;
pub mod dodge;
pub mod edge;
pub mod shell_read;
pub mod trade;
pub mod features;
mod field;
pub mod flank;
pub mod gunnery;
pub mod hive;
pub mod params;
pub mod shot;
pub mod snapshot;
pub mod spot;
pub mod stance;
pub mod station;
pub mod telemetry;
pub mod torpedo;
pub mod torp_pick;

use godot::classes::{PhysicsDirectSpaceState3D, Resource};
use godot::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::nav::gun_matrix::GunMatrix;
use crate::nav::hpa::HpaGraph;
use crate::nav::map::NavigationMap;
use crate::nav::navigator::hull::Hull;
use crate::nav::navigator::ShipNavigator;
use crate::nav::types::NavState;
use crate::nav::reach::{ReachField, Shell};
use crate::nav::ships::ShipRegistry;
use crate::nav::visibility::VisibilityGrid;
use crate::projectile::manager::point_store::Store;
use crate::projectile::manager::ProjectileManager;
use crate::variant_cast::VariantCast;

use enemies::EnemyService;
use field::{Layout, TeamField};
use flank::{Flanks, Role, Seat};
use gunnery::{Clear, Gunnery, PairTables, TargetLive};
use hive::{Assignment, Committed, Danger, FlankView, Member, Plan, Posture};
use params::{Aptitude, Kinematics, Playstyle};
use shot::{Gun, ShotMap};
use snapshot::{HullClass, ShipState, Snapshot};
use stance::{Rates, Stance};
use station::{Curves, Fire, Scan, Target, Threat};
use telemetry::Telemetry;
use torpedo::{TorpAim, TorpSpec, Tracks};

/// v4 SkillCover BLOCKED_TTL_S.
const COVER_BLOCK_TTL_S: f64 = 60.0;
const HIVE_INTERVAL_S: f64 = 1.0;
const EVENT_MIN_GAP_S: f64 = 0.25;
const HP_EVENT_DROP: f32 = 0.15;
const NAV_STATE_EVERY: i64 = 2;
const NAV_PUSH_EVERY: i64 = 12;
/// New stations pushed to navigators per frame; a hive pass can move many bots at once.
const JUMP_PUSHES_PER_FRAME: u32 = 4;
/// Bots that re-plan per frame; a team pass resumes in its aptitude order on the next frame.
const REPLANS_PER_FRAME: u32 = 2;
const AIM_EVERY: i64 = 3;
const ALT_HOLD_S: f64 = 4.0;
const WALL_SHORT_M: f32 = 200.0;
/// Walls are re-sent to the navigator (a replan) only when one moves this much.
const WALL_MOVE_M: f32 = 500.0;
const STANCE_EVERY: i64 = 4;
const DODGE_EVERY: i64 = 3;
/// v4's torpedo_track_range and obstacle id namespace.
const TORP_TRACK_M: f32 = 3000.0;
const TORP_ID: i32 = -100000;
const TORP_RADIUS_M: f32 = 5.0;
/// A torpedo is tracked if it passes within a hull length plus this many seconds of our top speed.
const TORP_SLACK_S: f32 = 30.0;
/// Gear vetoes re-priced this often per bot.
const VETO_EVERY_S: f64 = 1.0;
const LAND_TRIES: usize = 4;
const LAND_GAP_BINS: usize = 2;
/// Faster, the navigator brakes and turns itself.
const LAND_SLOW: f32 = 0.3;
/// Mount arcs are sampled toward a point this far off.
const ARC_PROBE_M: f32 = 20000.0;
const STATION_JUMP_M: f32 = 1000.0;
const OSC_S: f64 = 1.0;
const OSC_GAP_S: f64 = 3.0;
const BOT_INPUT_STRIDE: usize = 26;
const SMOKE_MARGIN: f32 = 1.5;
/// Offensive smoke ends when an enemy closes inside this.
const SMOKE_LEAVE_M: f32 = 1500.0;
const SMOKE_LKP_S: f64 = 30.0;
/// Hold radius inside our own cloud (puffs are 300 m).
pub const SMOKE_HOLD_M: f32 = 200.0;
/// update_torpedo_aim rejects an intercept beyond this share of tube range.
const TORP_REACH: f32 = 0.9;

#[derive(Clone, Copy, Debug)]
enum SmokeUse {
    Escape,
    Fight(i64),
}
const SMOKE_LAST_TTD_S: f32 = 30.0;
const SMOKE_ENDGAME_S: f32 = 120.0;
/// ConcealmentParams.assured_acquisition_range: spotted through smoke inside this.
const ASSURED_M: f32 = 1000.0;
/// Opening speed below this never gets us dark.
const OPEN_MIN_MPS: f32 = 0.5;
/// v4 BehaviorBase._should_use_hydro / _should_use_radar.
const HYDRO_TORP_M: f32 = 3000.0;
const HYDRO_DD_M: f32 = 8000.0;
const HYDRO_LKP_S: f64 = 45.0;
const HYDRO_LKP_LEAD_M: f32 = 1000.0;
const RADAR_TRIGGER_M: f32 = 8000.0;
const RADAR_LKP_S: f64 = 30.0;
const SENSOR_ON_STATION_M: f32 = 600.0;
/// v4 fight_search torp_lane spares the last cell: a hull hugging a coast is still hit.
const TORP_LANE_SPARE_M: f32 = 300.0;
const BLOCKED_DECAY_S: f32 = 10.0;
pub const CMD_STRIDE: usize = 22;
const TORP_EVERY: i64 = 8;
const TORP_MIN_CHANCE: [f32; 4] = [0.1, 0.2, 0.25, 0.3];
const TORP_FRESH_SALVO_S: f64 = 5.0;
const SPOT_MAX_AGE_S: f64 = 45.0;
const SPOT_DETECT_USE: f32 = 0.8;
/// An ally whose guns already have a lit target counts this share of its fire on an enemy waiting on a spotter.
const SPOT_BUSY_W: f32 = 0.25;
const SPOT_KEEP_SHARE: f32 = 0.3;
/// Bearings (rad) off the line to the spotter tried for a spot point with line of sight.
const SPOT_SWING: [f32; 5] = [0.0, 0.35, -0.35, 0.7, -0.7];
const SPOT_POINT_CLEAR_M: f32 = 200.0;
/// Exposure price per class [DD, CA, BB]: the CA/BB spot-share knob.
const SPOT_CLASS_RISK: [f32; 3] = [1.0, 1.0, 1.0];
const LANE_CLEARANCE_M: f32 = 300.0;
/// Time to die under this share of the match left scores DISENGAGE_THREAT.
const DISENGAGE_TTD_SHARE: f32 = 0.2;

#[derive(Clone, Copy, Default)]
struct BotInputs {
    ready_guns: i32,
    max_lag_s: f32,
    healable: f32,
    heal_per_use: f32,
    fires: i32,
    floods: i32,
    repair_ready: bool,
    dc_ready: bool,
    rudder: f32,
    engine_power: f32,
    grounded: bool,
    torp_ready: i32,
    torp_live: i32,
    launch_from: Vector2,
    spot_ready: bool,
    spot_active: bool,
    hydro_ready: bool,
    radar_ready: bool,
    hydro_range: f32,
    radar_range: f32,
    /// det_hydro or det_radar.
    pinged: bool,
    smoke_ready: bool,
    smoke_left: i32,
    /// Emission plus puff lifetime.
    smoke_hold_s: f32,
}

#[derive(Clone, Copy, Default)]
struct Command {
    throttle: i32,
    rudder: f32,
    aim: Option<Vector3>,
    ammo: i32,
    fire: bool,
    use_repair: bool,
    use_dc: bool,
    use_hydro: bool,
    use_radar: bool,
    use_smoke: bool,
    torp_aim: Option<Vector2>,
    torp_fire: bool,
    spot: Option<Vector2>,
}

struct Bot {
    ship_id: i64,
    name: String,
    team: i32,
    style: Playstyle,
    /// v4 brawler(): its secondaries rival its mains on a hull like its own.
    brawler: bool,
    /// Last pass: pushing as a brawler, the enemy spotted for the flank, the trade band on the target.
    brawl: bool,
    spot_for: Option<i64>,
    trade_band: Option<(f32, f32)>,
    /// Last pass, per enemy: (ring, trade range), for metrics.
    ring_log: Vec<(i64, f32, f32)>,
    ease: Ease,
    /// v4 smoothed_engagement_range state.
    range_held: f32,
    range_at: f64,
    apt: Aptitude,
    nav: Gd<ShipNavigator>,
    plan: Option<Plan>,
    assign: Assignment,
    pushed: Option<(u32, Vector2)>,
    gun: Gunnery,
    gun_range: f32,
    /// Terrain clearance table for station search; built by prepare().
    shot_gun: Option<Gun>,
    flight: Option<edge::Flight>,
    inputs: BotInputs,
    cmd: Command,
    hp_at_pass: f32,
    serial: u32,
    blocked_s: f32,
    blocked_serial: u32,
    /// v4 SkillCover _blocked: stations the exact shot refuted, until the time given.
    cover_blocked: Vec<(Vector2, f64)>,
    /// Lit and a known enemy sees us at concealment: holding fire cannot hide us.
    pinned: bool,
    fired_at: f64,
    opened: Option<(f64, bool, Posture, bool)>,
    /// The last defensive cover search: from, toward-cone axis, half angle, away-cone ratio.
    def_cone: Option<(Vector2, f32, f32, f32)>,
    ring_kiting: bool,
    last_release: Option<(&'static str, f64)>,
    last_gate: &'static str,
    gates: std::collections::BTreeMap<&'static str, u32>,
    torp: Option<TorpSpec>,
    torp_aim: Option<TorpAim>,
    torp_idx: usize,
    torp_last_fire: f64,
    torp_gate: &'static str,
    danger: Danger,
    spot_lights: bool,
    smoked_at: f64,
    /// Offensive smoke: where we laid it and whom we fight from it.
    smoke_fight: Option<(Vector2, i64)>,
    torp_target: Option<i64>,
    /// Spotter tether; 0 = no spotter plane.
    spot_reach: f32,
    spot_target: Option<i64>,
    spot_point: Option<Vector2>,
    role: Option<Role>,
    role_since: f64,
    /// Point-table keys of each enemy's AP/HE against our hull.
    threats: HashMap<i64, [Option<String>; 2]>,
    dmg: Option<DmgSample>,
    /// An open stance probe: (key, raw parts, closes at, HP when opened).
    probe: Option<(String, stance::Parts, f64, f32)>,
    hull: crate::nav::types::ShipParams,
    /// Per main-battery mount: bit b set when it bears on a point b stance bins off the bow.
    mounts: Vec<u128>,
    gun_nodes: Vec<Gd<Node3D>>,
    stance: Stance,
    /// Kiting: the quarter (+1/-1) the guns on us sit on, and this tick's heading and point.
    kite_side: f32,
    kite: Option<(f32, Vector2)>,
    /// Enemy shells aimed near us are in the air until then.
    fired_on_until: f64,
    /// Navigator throttle sign, first and last flip of the current forward/reverse run, flips in it.
    osc: (i32, f64, f64, u32),
    kite_fired: bool,
    veto_at: f64,
    dodge: dodge::Dodge,
    citadel: Rect2,
    reads: shell_read::ShellReads,
    /// Route walls (at, radius, seen-through-land radius), each pulled in short of the station.
    walls: Vec<(Vector2, f32, f32)>,
    walls_new: bool,
    rings: Vec<(Vector2, f32)>,
    /// Shooting this instead of the assigned target until then.
    alt: Option<(i64, f64)>,
}

/// Last damage sample: cumulative main-battery damage, and the raw predicted rates (per minute) booked until the next.
struct DmgSample {
    at: f64,
    dealt: f32,
    taken: f32,
    rate_in: f32,
    rate_out: f32,
    key_out: Option<String>,
}

struct Pass {
    order: Vec<usize>,
    next: usize,
    committed: Vec<Committed>,
    spot: HashMap<i64, SpotNeed>,
    /// Bot index -> its spot contract. Every destroyer is a key; None runs the Spot ladder on any wanted contact.
    spotters: HashMap<usize, Option<i64>>,
}

/// Who lights an enemy, and each ally's fire on it (HP share per minute) that depends on it being lit.
#[derive(Default)]
struct SpotNeed {
    lit_by: Vec<i64>,
    fire: Vec<(i64, f32)>,
}

#[derive(Default)]
struct TeamHive {
    enemies: EnemyService,
    flanks: Option<Flanks>,
    field: TeamField,
    /// A pass still resolving, spread over frames.
    pass: Option<Pass>,
    next_pass: f64,
    last_pass: f64,
    event: bool,
    alive: usize,
    /// v4 SkillSpot._spot_claims: enemy id -> (spotter ship id, when).
    spot_claims: HashMap<i64, (i64, f64)>,
    /// Spot contracts this pass: enemy id -> spotter ship id.
    contracts: HashMap<i64, i64>,
}

#[derive(Default)]
pub struct World {
    map: Option<Gd<NavigationMap>>,
    hpa: Option<Gd<HpaGraph>>,
    space: Option<Gd<PhysicsDirectSpaceState3D>>,
    registry: Option<Gd<ShipRegistry>>,
    pm: Option<Gd<ProjectileManager>>,
    /// Enemy torpedoes the hub saw this frame: [owner team, x, z, vx, vz].
    torps_in: Vec<[f32; 5]>,
    vis: Option<Gd<VisibilityGrid>>,
    reach: Option<Gd<ReachField>>,
    layout: Option<Layout>,
    features: Option<features::Features>,
    matrices: HashMap<i64, Arc<GunMatrix>>,
    curves: Curves,
    store: Option<Store>,
    snap: Snapshot,
    bots: Vec<Bot>,
    teams: HashMap<i32, TeamHive>,
    live: HashMap<i64, TargetLive>,
    tel: Telemetry,
    allies: Vec<ShipState>,
    tracks: Tracks,
    torp_pick: Option<torp_pick::Pick>,
    smoke_fight_on: Option<bool>,
    shots: ShotMap,
    island: Option<edge::IslandMesh>,
    frame: i64,
    time_mult: f64,
    time_us: [u64; 4],
    jump_pushes: u32,
    /// Station scan: [cells and scoring, exact rays, curve refresh], µs.
    scan_us: [u64; 4],
    /// This frame's µs per Phase, and every frame's.
    ph: [u32; PHASES],
    phases: Vec<[u32; PHASES]>,
    calib_in: HashMap<String, f32>,
    calib_out: HashMap<String, f32>,
    /// "class|turn" / "class|astern" -> real over predicted, per stance::damage part.
    calib_stance: HashMap<String, stance::Parts>,
    time_left: f32,
    /// Each ship's main-battery aim point.
    aim_points: HashMap<i64, Vector2>,
}

/// `gun`'s fire on `ship`, posed as `ship` lies.
fn fire_of<'a>(curves: &'a Curves, gun: &'a ShipState, ship: &'a ShipState, keys: Option<&[Option<String>; 2]>) -> Option<Fire<'a>> {
    let k = keys?;
    let c = [0, 1].map(|a| k[a].as_deref().and_then(|k| curves.get(k)));
    c.iter().any(|c| c.is_some()).then(|| Fire::new(c, gun, ship))
}

/// The threat this far off the stern while kiting; opened to KITE_ANGLE_FIRED while its shells are in the air, which
/// angles the belt further and throws its lead off the stern citadel.
const KITE_ANGLE: f32 = 30.0 * std::f32::consts::PI / 180.0;
const KITE_ANGLE_FIRED: f32 = 35.0 * std::f32::consts::PI / 180.0;
const KITE_EVERY: i64 = 3;
/// Summed sine of the turrets' swing off the centreline below which no beam is trained.
const TRAINED_MIN: f32 = 0.5;
/// Stance's window about the kite heading.
const KITE_TOL: f32 = 0.0;
const KITE_REACH_M: f32 = 3000.0;
const KITE_REACH_TURNS: f32 = 8.0;
const KITE_SWING: f32 = 15.0 * std::f32::consts::PI / 180.0;
const KITE_SWING_MAX: f32 = 150.0 * std::f32::consts::PI / 180.0;
const KITE_SAMPLES: usize = 12;
/// Open legs priced for a shot, nearest the wanted heading first.
const KITE_LEGS: usize = 4;

/// Short of the trade range a station may sit, and past it.
const BAND_OUT_M: f32 = 1500.0;
/// v4 _brawl: push to this, while the guns on us lie within BRAWL_CROSSFIRE.
const BRAWL_CROSSFIRE: f32 = std::f32::consts::FRAC_PI_2;
/// v4 FightStation ring kite: start this far inside our ring of the lit priority, stop this far short of it,
/// never with the guns on us spread wider than RING_KITE_ARC.
const RING_KITE_IN_M: f32 = 1000.0;
/// v4 GUNFIRE_ACTIVE_RELOADS: shells landed on us this recently mark the shooter as on us.
const ON_US_RELOADS: f64 = 1.5;
/// v4 SalvoClock AIM_RADIUS and FightStation ENGAGED_AGGRO.
const AIM_AT_US_M: f32 = 500.0;
const ENGAGED_AGGRO: f32 = 0.25;
/// v4 COVER_FIRST_SHOOTERS.
const DANGEROUS_SHOOTERS: usize = 2;
const RING_KITE_OUT_M: f32 = 200.0;
const RING_KITE_ARC: f32 = std::f32::consts::FRAC_PI_2;
/// The ring sits this far inside the band.
const RING_IN_M: f32 = 500.0;
/// v4 BotDoctrine engagement range: gun-range shares at threat 1 and 0.5; secondaries pull in from SEC_COMMIT of gun
/// range, to SEC_ENGAGE of their own, below SEC_YIELD_THREAT.
const ENGAGE_FAR: f32 = 0.99;
const ENGAGE_MID: f32 = 0.65;
const SEC_COMMIT: f32 = 0.5;
const SEC_ENGAGE: f32 = 0.9;
const SEC_YIELD_THREAT: f32 = 0.6;
const RANGE_TAU_S: f32 = 45.0;
const RANGE_RATE_SPEEDS: f32 = 2.0;
const RANGE_DEADBAND: f32 = 0.03;

/// v4 engagement_range; a torpedo boat's is its undetected launch band, whatever the threat.
fn engagement_range(me: &ShipState, threat: f32) -> f32 {
    if let Some(r) = me.threat_free_range() {
        return r;
    }
    let p = (ENGAGE_MID / ENGAGE_FAR).ln() / 0.5f32.ln();
    let gun = (me.gun_range * ENGAGE_FAR * threat.clamp(0.0, 1.0).powf(p)).max(trade::POINT_BLANK_M);
    if threat >= SEC_YIELD_THREAT || me.sec_range < me.gun_range * SEC_COMMIT {
        return gun;
    }
    gun.min(me.sec_range * SEC_ENGAGE)
}

/// v4 smoothed_engagement_range.
fn smoothed_engagement_range(b: &mut Bot, me: &ShipState, target: f32, now: f64) -> f32 {
    if b.range_held < 0.0 {
        (b.range_held, b.range_at) = (target, now);
        return target;
    }
    let dt = (now - b.range_at) as f32;
    if dt <= 0.0 {
        return b.range_held;
    }
    b.range_at = now;
    if (target - b.range_held).abs() < RANGE_DEADBAND * me.gun_range {
        return b.range_held;
    }
    let eased = b.range_held + (target - b.range_held) * (1.0 - (-dt / RANGE_TAU_S).exp());
    let step = RANGE_RATE_SPEEDS * me.max_speed * dt;
    b.range_held += (eased - b.range_held).clamp(-step, step);
    b.range_held
}

/// v4 SkillFight easing: the destination walks the route to the goal at EASE_RATE x (top speed + EASE_GAIN_MPS per
/// second the goal has held), restarting from the goal after EASE_GAP_S unshown, from the hull once EASE_BEHIND_M behind it.
const EASE_GAP_S: f64 = 1.0;
const EASE_GAIN_MPS: f32 = 1.0;
const EASE_RATE: f32 = 2.0;
const EASE_SAME_M: f32 = 50.0;
const EASE_BEHIND_M: f32 = 200.0;

struct Ease {
    shown: Vector2,
    at: f64,
    goal: Vector2,
    goal_since: f64,
    path: Vec<Vector2>,
    i: usize,
    path_goal: Vector2,
}

impl Default for Ease {
    fn default() -> Self {
        Ease { shown: Vector2::INF, at: f64::NEG_INFINITY, goal: Vector2::INF, goal_since: f64::NEG_INFINITY, path: Vec::new(), i: 0,
            path_goal: Vector2::INF }
    }
}

impl Ease {
    fn step(&mut self, goal: Vector2, here: Vector2, max_speed: f32, clearance: f32, now: f64, hpa: Option<&Gd<HpaGraph>>) -> Vector2 {
        let dt = now - self.at;
        self.at = now;
        if !self.goal.is_finite() || self.goal.distance_to(goal) > EASE_SAME_M {
            self.goal_since = now;
        }
        self.goal = goal;
        let speed = EASE_RATE * (max_speed + EASE_GAIN_MPS * (now - self.goal_since) as f32);
        if self.shown.is_finite() && (self.shown - here).dot((goal - here).try_normalized().unwrap_or(Vector2::ZERO)) < -EASE_BEHIND_M {
            self.shown = here;
            self.path_goal = Vector2::INF;
        }
        if !self.shown.is_finite() || dt > EASE_GAP_S {
            self.shown = goal;
            return goal;
        }
        if !self.path_goal.is_finite() || self.path_goal.distance_to(goal) > EASE_SAME_M {
            self.path = hpa.map(|h| h.bind()).filter(|h| h.is_built())
                .map(|h| h.find_path(self.shown, goal, clearance, -1.0, None).waypoints).unwrap_or_default();
            self.i = 1;
            self.path_goal = goal;
        }
        let mut d = speed * dt.max(0.0) as f32;
        while d > 0.0 && self.i < self.path.len() {
            let seg = self.shown.distance_to(self.path[self.i]);
            if seg > d {
                self.shown = self.shown.move_toward(self.path[self.i], d);
                return self.shown;
            }
            self.shown = self.path[self.i];
            d -= seg;
            self.i += 1;
        }
        self.shown = self.shown.move_toward(goal, d);
        self.shown
    }
}

/// Spotting short of the target's detection by this much.
const SPOT_INSET_M: f32 = 500.0;

struct Hold {
    trade: trade::Trade,
    band: (f32, f32),
    ring: f32,
    brawl: bool,
}

/// Inside the target's detection, past our own when it sees farther than we hide; at its detection when it hides better.
fn spot_band(me: &snapshot::ShipState, e: &snapshot::ShipState) -> (f32, f32) {
    let hi = (e.conceal - SPOT_INSET_M).max(0.0);
    let dark = (me.conceal * snapshot::SPOT_SAFE).max(e.sensor_reach());
    if dark >= hi { ((hi - BAND_OUT_M).max(0.0), hi) } else { (dark, hi) }
}

/// Each enemy once, with its fire on `bot` priced at the service's weight and its gun-matrix row from its cell.
fn threats_of<'a>(field: &'a TeamField, bot: &Bot, en: &'a EnemyService, curves: &'a Curves,
        matrices: &'a HashMap<i64, Arc<GunMatrix>>, tel: &mut Vec<&'static str>, ahead: bool) -> Vec<Threat<'a>> {
    let mut out = Vec::new();
    for (id, now_i, ahead_i) in by_id(&field.sources) {
        let s = &field.sources[if ahead { ahead_i } else { now_i }];
        let Some(e) = en.ship(id) else { continue };
        let Some(f) = fire_of(curves, e, e, bot.threats.get(&s.id)) else {
            tel.push("threat_no_table");
            continue;
        };
        let f = if shell_read_on() { f.read(bot.reads.read(s.id)) } else { f };
        let row = matrices.get(&s.id).and_then(|m| m.row(s.cell));
        out.push(Threat { at: s.at, range: f.ship.gun_range, row, fire: f, aim: 1.0, ring: 0.0, spread: s.spread, certainty: s.certainty,
            seen: s.seen, presumed: s.presumed, weight: s.weight,
            front: f32::INFINITY, front_hp: 0.0, aggro: 1.0, focus: None });
    }
    out
}

/// v4 wants_stealth: route around every enemy's detection, not just its guns.
fn stealthy(p: Plan, me: &snapshot::ShipState) -> bool {
    p.posture == Posture::TorpRun || p.dark || (p.posture == Posture::Disengage && !me.seen)
}

/// Per enemy id its source now, and its source ahead (the same one when not forecast).
fn by_id(list: &[field::Source]) -> Vec<(i64, usize, usize)> {
    let mut out: Vec<(i64, usize, usize)> = Vec::new();
    for (i, s) in list.iter().enumerate() {
        match out.iter_mut().find(|o| o.0 == s.id) {
            Some(o) if s.ahead => o.2 = i,
            Some(_) => {}
            None => out.push((s.id, i, i)),
        }
    }
    out
}

/// The navigator's rollout_limit.
fn land_limit(clearance: f32, sdf_here: f32) -> f32 {
    let hard = if sdf_here < clearance { clearance * 0.5 } else if sdf_here < clearance * 1.5 { clearance * 0.75 } else { clearance };
    hard.min(sdf_here - 10.0)
}

fn bin_gap(a: usize, b: usize) -> usize {
    let d = (a as i32 - b as i32).rem_euclid(stance::BINS as i32) as usize;
    d.min(stance::BINS - d)
}

/// (heading, weight, prefer reverse, forbid reverse) for the navigator; off leaves it its own gear.
fn helm(s: &Stance) -> (f32, f32, bool, bool) {
    if s.active { (s.heading, 1.0, s.astern, !s.astern) } else { (s.heading, 0.0, false, false) }
}

/// The beam (+1/-1, as `stance::best_in` signs it off `hdg`) the live main turrets point to now, each weighted by how far
/// it is swung off the centreline; None when they sit fore and aft.
fn trained_beam(guns: &[Gd<Node3D>], hdg: f32) -> Option<f32> {
    let s: f32 = guns.iter().filter(|g| g.is_instance_valid()).filter(|g| !crate::combat::turret::Turret::load((*g).clone()).is_disabled())
        .map(|g| {
            let f = -g.get_global_transform().basis.col_c();
            stance::wrap(f.x.atan2(f.z) - hdg).sin()
        }).sum();
    (s.abs() >= TRAINED_MIN).then(|| s.signum())
}

fn mount_masks(cfg: &VarDictionary) -> Vec<u128> {
    let (Some(guns), Some(hull)) = (cfg.get("guns").and_then(|v| v.try_to::<AnyArray>().ok()),
        cfg.get("hull").and_then(|v| v.try_to::<Gd<Node3D>>().ok())) else { return Vec::new() };
    let xf = hull.get_global_transform();
    let f = -xf.basis.col_c();
    let h0 = f.x.atan2(f.z);
    guns.iter_shared().filter_map(|g| g.try_to::<Gd<Node3D>>().ok()).map(|g| {
        let t = crate::combat::turret::Turret::load(g);
        (0..stance::BINS).filter(|&b| {
            let a = h0 + stance::heading_of(b);
            let at = xf.origin + Vector3::new(a.sin(), 0.0, a.cos()) * ARC_PROBE_M;
            t.in_fire_arcs(stance::wrap((t.rot_y() + t.angle_to_target(at)) as f32) as f64)
        }).fold(0u128, |m, b| m | 1 << b)
    }).filter(|&m| m != 0).collect()
}

/// Per shell, dodge::ASPECTS weights: its shooter's damage per hit on us by the aspect it arrives at (AP or HE as the
/// shell is), over that row's mean; 1 where no shooter lies within SOURCE_MATCH of where it came from or no table.
fn shell_aspects(en: &EnemyService, curves: &Curves, threats: &HashMap<i64, [Option<String>; 2]>,
        shells: &[(crate::projectile::manager::ShellLandingEntry, f32)]) -> Vec<f32> {
    let step = 180.0 / (dodge::ASPECTS - 1) as f32;
    let mut out = Vec::with_capacity(shells.len() * dodge::ASPECTS);
    for (e, _) in shells {
        let land = Vector2::new(e.landing_x, e.landing_z);
        let src = shell_source(en, e);
        let curve = src.and_then(|s| threats.get(&s.id)?[e.is_he as usize].as_deref().and_then(|k| curves.get(k)));
        let row: Vec<f32> = match (src, curve) {
            (Some(s), Some(c)) => {
                let r = s.p2().distance_to(land);
                (0..dodge::ASPECTS).map(|a| c.hit_at(r, a as f32 * step)).collect()
            }
            _ => Vec::new(),
        };
        let mean = row.iter().sum::<f32>() / dodge::ASPECTS as f32;
        if mean > 0.0 {
            out.extend(row.iter().map(|v| v / mean));
        } else {
            out.extend(std::iter::repeat_n(1.0, dodge::ASPECTS));
        }
    }
    out
}

/// The enemy believed within SOURCE_MATCH of the bearing a shell arrives from (its landing velocity), in gun range.
fn shell_source<'a>(en: &'a EnemyService, e: &crate::projectile::manager::ShellLandingEntry) -> Option<&'a ShipState> {
    const SOURCE_MATCH: f32 = 10.0 * std::f32::consts::PI / 180.0;
    let land = Vector2::new(e.landing_x, e.landing_z);
    let from = (-e.landing_vx).atan2(-e.landing_vz);
    en.tracks().map(|t| &t.ship).filter(|s| s.p2().distance_to(land) <= s.gun_range * 1.1)
        .map(|s| (stance::wrap(stance::bearing(land, s.p2()) - from).abs(), s))
        .filter(|(d, _)| *d <= SOURCE_MATCH)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, s)| s)
}

/// Whether a torpedo at `at` running `v` passes within `reach` of us at any point ahead, our course held.
fn torp_closes(my: Vector2, my_v: Vector2, at: Vector2, v: Vector2, reach: f32) -> bool {
    let (d, rv) = (at - my, v - my_v);
    let t = (-d.dot(rv) / rv.length_squared().max(1e-3)).max(0.0);
    (d + rv * t).length() <= reach
}

fn shell_read_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SHIPS_BOT5_SHELL_READ").map_or(true, |v| v != "0"))
}

fn dodge_aspect() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SHIPS_BOT5_DODGE_ASPECT").map_or(true, |v| v != "0"))
}

fn dodge_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_DODGE_TRACE").is_some())
}

/// v4 SkillStance.AXIS_ADVANCE_M and BYSTANDER_WEIGHT.
const AXIS_ADVANCE_M: f32 = 2000.0;
const BYSTANDER_WEIGHT: f32 = 0.5;

/// Trace only: the cover a search held within this of the bow would have found.
const BOW_CONE_HALF: f32 = 60.0 * std::f32::consts::PI / 180.0;

fn fire_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_FIRE_TRACE").is_some())
}

fn helm_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_HELM_TRACE").is_some())
}

fn stance_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_STANCE_TRACE").is_some())
}

/// Share of an enemy's aim (at `at`, reaching `range`) we draw against our lit allies it reaches, nearer pulling as 1/d².
fn aim_share(snap: &Snapshot, team: i32, me: &ShipState, at: Vector2, range: f32) -> f32 {
    let w = |p: Vector2| 1.0 / p.distance_squared_to(at).max(1.0);
    let mine = w(me.p2());
    let rest: f32 = snap.allies_of(team).filter(|a| a.alive && a.seen && a.id != me.id && a.p2().distance_to(at) <= range).map(|a| w(a.p2())).sum();
    mine / (mine + rest)
}

/// A spot station re-snapped further than this is a new plan, re-validated.
const SPOT_MOVED_M: f32 = 1000.0;

/// Inside `t`'s reach from `p`, its secondaries' or its mains'.
fn d_ok(t: &Threat, p: Vector2) -> bool {
    t.at.distance_to(p) <= t.range.max(t.fire.ship.sec_range)
}

fn class_key(c: HullClass) -> String {
    format!("{c:?}")
}

impl World {
    /// Books the raw predicted rates since the last sample against what landed, then predicts from here.
    fn damage_sample(&mut self, i: usize, now: f64, dealt: f32, taken: f32) {
        let Some(bot) = self.bots.get(i) else { return };
        let (Some(me), Some(vis), Some(h)) = (self.snap.get(bot.ship_id), &self.vis, self.teams.get(&bot.team)) else { return };
        if let Some(d) = &bot.dmg {
            let dt = (now - d.at) as f32 / 60.0;
            self.tel.calib(format!("in|{:?}", me.class), d.rate_in * dt, taken - d.taken, dt);
            if let Some(k) = &d.key_out {
                self.tel.calib(k.clone(), d.rate_out * dt, dealt - d.dealt, dt);
            }
        }
        let vis = vis.bind();
        let mut tel = Vec::new();
        let mut threats = threats_of(&h.field, bot, &h.enemies, &self.curves, &self.matrices, &mut tel, false);
        for t in threats.iter_mut() {
            t.fire.sec_on = false;
        }
        let p = me.p2();
        let rate_in = vis.cell_of(p).map_or(0.0, |k| station::exposure_at(&threats, h.field.seen_at(&vis, k, me.conceal.max(me.gun_range)), k, p));
        let tgt = bot.assign.target.and_then(|id| h.enemies.live_ship(id)).filter(|t| t.p2().distance_to(p) <= me.gun_range);
        let out = tgt.and_then(|t| fire_of(&self.curves, me, t, bot.gun.pairs.get(&t.id).map(|q| &q.keys))
            .map(|f| (Target { ship: t, at: t.p2(), fire: f.mains() }.value_at(p), format!("out|{:?}>{:?}", me.class, t.class))));
        let s = DmgSample { at: now, dealt, taken, rate_in, rate_out: out.as_ref().map_or(0.0, |o| o.0), key_out: out.map(|o| o.1) };
        self.bots[i].dmg = Some(s);
    }
}

/// beliefs, tracks, flanks, field, curves, spot_needs, resolve, scans, spotters, drive, guns, torps, consumables, tel, valid_station, stance
const PHASES: usize = 16;

fn us(t: std::time::Instant) -> u32 {
    t.elapsed().as_micros() as u32
}

/// Unset or anything but "0" is on.
pub(crate) fn env_on(k: &str) -> bool {
    std::env::var(k).map_or(true, |v| v != "0")
}

fn scan_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_SCAN_TRACE").is_some())
}

impl World {
    fn add_bot(&mut self, cfg: &VarDictionary) -> i32 {
        let g = |k: &str| cfg.get(k).map_or(0.0, |v| v.to_f32());
        let ship_id = cfg.get("ship_id").map_or(0, |v| v.to_i64());
        let name = cfg.get("name").map_or_else(String::new, |v| v.to_string());
        let team = g("team") as i32;
        let class = HullClass::from_i32(g("hull_class") as i32);
        let kin = Kinematics {
            turning_circle_radius: g("turning_circle_radius"),
            rudder_response_time: g("rudder_response_time"),
            acceleration_time: g("acceleration_time"),
            deceleration_time: g("deceleration_time"),
            max_speed: g("max_speed"),
            reverse_speed_ratio: g("reverse_speed_ratio"),
            length: g("length"),
            beam: g("beam"),
            turn_speed_loss: g("turn_speed_loss"),
            linear_drag: g("linear_drag"),
            turn_tightening: g("turn_tightening"),
        };
        let mut nav = ShipNavigator::new_gd();
        let hull;
        {
            let mut n = nav.bind_mut();
            n.map = self.map.clone();
            n.hpa_graph = self.hpa.clone();
            n.set_ship_params_impl(kin.turning_circle_radius, kin.rudder_response_time, kin.acceleration_time,
                kin.deceleration_time, kin.max_speed, kin.reverse_speed_ratio, kin.length, kin.beam,
                kin.turn_speed_loss, kin.linear_drag, kin.turn_tightening);
            if let Some(r) = &self.registry {
                n.ship_source = Some(r.bind().ships.clone());
                n.own_ship_id = ship_id;
                n.own_team = team;
            }
            n.bot_id = self.bots.len() as i32;
            hull = n.params;
            if let Some(h) = &self.hpa {
                let h = h.bind();
                if h.is_built() {
                    h.region_labels(n.get_ship_clearance());
                }
            }
        }
        let shell = |k: &str| cfg.get(k).and_then(|v| v.try_to::<Gd<Resource>>().ok());
        let gun = Gunnery::new([shell("shell_ap"), shell("shell_he")], [g("damage_ap"), g("damage_he")], g("reload").max(0.1), g("gun_h"));
        let torp = (g("torp_range") > 0.0).then(|| TorpSpec {
            speed: g("torp_speed"),
            range: g("torp_range"),
            tubes: g("torp_tubes").max(1.0) as i32,
            detect: g("torp_detect"),
            damage: g("torp_damage"),
            reload: g("torp_reload").max(1.0),
        });
        self.teams.entry(team).or_default();
        if g("brawler") > 0.5 {
            self.tel.count("brawler_ship");
        }
        self.bots.push(Bot {
            ship_id,
            name,
            team,
            style: if g("brawler") > 0.5 { Playstyle::Brawler } else { Playstyle::from_i32(cfg.get("playstyle").map_or(-1, |v| v.to_i32()), class) },
            brawler: g("brawler") > 0.5,
            brawl: false,
            spot_for: None,
            trade_band: None,
            ring_log: Vec::new(),
            ease: Ease::default(),
            range_held: -1.0,
            range_at: f64::NEG_INFINITY,
            apt: Aptitude { level: g("aptitude") as i32 },
            nav,
            plan: None,
            assign: Assignment::default(),
            pushed: None,
            gun,
            gun_range: g("gun_range"),
            shot_gun: None,
            flight: None,
            inputs: BotInputs::default(),
            cmd: Command::default(),
            hp_at_pass: 1.0,
            serial: 0,
            blocked_s: 0.0,
            cover_blocked: Vec::new(),
            pinned: false,
            fired_at: f64::NEG_INFINITY,
            opened: None,
            def_cone: None,
            ring_kiting: false,
            blocked_serial: 0,
            last_release: None,
            last_gate: "",
            gates: Default::default(),
            torp,
            torp_aim: None,
            torp_idx: 0,
            torp_last_fire: f64::NEG_INFINITY,
            torp_gate: "",
            danger: Danger::default(),
            spot_lights: false,
            smoked_at: f64::NEG_INFINITY,
            smoke_fight: None,
            torp_target: None,
            spot_reach: g("spot_reach"),
            spot_target: None,
            spot_point: None,
            role: None,
            role_since: 0.0,
            threats: HashMap::new(),
            dmg: None,
            probe: None,
            hull,
            mounts: mount_masks(cfg),
            gun_nodes: cfg.get("guns").and_then(|v| v.try_to::<AnyArray>().ok())
                .map_or_else(Vec::new, |a| a.iter_shared().filter_map(|g| g.try_to::<Gd<Node3D>>().ok()).collect()),
            stance: Stance::default(),
            kite_side: 0.0,
            kite: None,
            fired_on_until: f64::NEG_INFINITY,
            osc: (0, 0.0, f64::NEG_INFINITY, 0),
            kite_fired: false,
            veto_at: f64::NEG_INFINITY,
            dodge: dodge::Dodge::default(),
            reads: shell_read::ShellReads::default(),
            citadel: cfg.get("citadel").and_then(|v| v.try_to::<Rect2>().ok()).unwrap_or_default(),
            walls: Vec::new(),
            walls_new: false,
            rings: Vec::new(),
            alt: None,
        });
        (self.bots.len() - 1) as i32
    }

    /// Terrain copy and per-bot clearance tables, at match setup rather than on the first hive pass.
    fn prepare(&mut self) -> bool {
        if !self.shots.ready(&self.map) {
            return false;
        }
        if self.layout.is_none() {
            let Some(v) = &self.vis else { return false };
            let v = v.bind();
            if !v.is_ready() {
                return false;
            }
            let lay = Layout::new(&v);
            let t = std::time::Instant::now();
            self.features = Some(features::Features::build(&v, &lay));
            let f = self.features.as_ref().unwrap();
            godot_print!("bot5 features: {} islands, {} berths, {} gaps, {} lattice in {} ms", f.islands.len(),
                f.islands.iter().map(|i| i.berths.len()).sum::<usize>(), f.gaps.len(), f.lattice.len(), t.elapsed().as_millis());
            self.layout = Some(lay);
        }
        if self.island.is_none() {
            let Some(m) = &self.map else { return false };
            let t = std::time::Instant::now();
            let isl = edge::IslandMesh::build(&m.bind().collider_tris);
            godot_print!("bot5 island mesh: {} tris in {} ms", m.bind().collider_tris.len(), t.elapsed().as_millis());
            self.island = Some(isl);
        }
        for b in self.bots.iter_mut().filter(|b| b.shot_gun.is_none()) {
            let spec = b.gun.spec(b.gun_range);
            b.shot_gun = spec.and_then(|g| self.shots.gun(g));
            b.flight = spec.and_then(|g| edge::Flight::new(g.speed, g.drag, g.gun_h, g.range));
        }
        true
    }

    fn tick(&mut self, now: f64, dt: f32, time_mult: f64) {
        self.frame += 1;
        self.time_mult = time_mult;
        self.ph = [0; PHASES];
        let t0 = std::time::Instant::now();
        self.update_beliefs(now);
        self.ph[0] = us(t0);
        let t = std::time::Instant::now();
        self.tracks.update(now, &self.snap.ships);
        self.ph[1] = us(t);
        self.hive(now);
        let t = std::time::Instant::now();
        for i in 0..self.bots.len() {
            if self.frame % STANCE_EVERY == i as i64 % STANCE_EVERY {
                self.stance(i, now);
            }
        }
        for i in 0..self.bots.len() {
            if self.frame % DODGE_EVERY == i as i64 % DODGE_EVERY {
                self.dodge(i, now);
            }
        }
        self.ph[15] = us(t);
        let t1 = std::time::Instant::now();
        self.jump_pushes = 0;
        for i in 0..self.bots.len() {
            self.drive(i, dt, now);
        }
        if scan_trace() && self.frame % 36 == 0 {
            for b in &self.bots {
                let Some(me) = self.snap.get(b.ship_id).filter(|s| s.alive) else { continue };
                let Some(e) = self.teams.get(&b.team).and_then(|h| h.enemies.tracks().map(|t| &t.ship).min_by(|x, y| x.pos.distance_to(me.pos).total_cmp(&y.pos.distance_to(me.pos)))) else { continue };
                let away = me.p2() - e.p2();
                let off = stance::wrap(me.heading() - away.x.atan2(away.y)).to_degrees();
                let st = b.plan.map(|p| p.station - me.p2()).map_or(f32::NAN, |d| stance::wrap(d.x.atan2(d.y) - away.x.atan2(away.y)).to_degrees());
                godot_print!("move5 t={:.0} {} pos=({:.0},{:.0}) eseen={} gr={} st=({:.0},{:.0}) d={:.0} v={:.1} hdg_off_away={:.0} station_off_away={:.0} st_d={:.0} posture={:?} dodge={} thr={}",
                    now, b.name, me.pos.x, me.pos.z, e.seen, b.inputs.grounded, b.plan.map_or(0.0, |p| p.station.x), b.plan.map_or(0.0, |p| p.station.y), away.length(), me.speed(), off, st, b.plan.map_or(0.0, |p| p.station.distance_to(me.p2())),
                    b.plan.map(|p| p.posture), b.dodge.active(now).map_or("-", |p| p.kind), b.cmd.throttle);
                let n = b.nav.bind();
                godot_print!("nav5 t={:.0} {} state={} fail={} reason={} path={} wp=({:.0},{:.0}) walls={}", now, b.name, n.get_nav_state(), n.get_path_failure_count(),
                    n.get_last_path_failure_reason_name(), n.get_current_path().len(), n.get_current_waypoint().x, n.get_current_waypoint().z, b.walls.len());
            }
        }
        let t2 = std::time::Instant::now();
        self.ph[9] = (t2 - t1).as_micros() as u32;
        for i in 0..self.bots.len() {
            let t = std::time::Instant::now();
            self.bots[i].pinned = self.pinned(i, now);
            self.opened_lit(i, now);
            self.guns(i, now, dt, time_mult);
            if self.guns_dark(i) {
                self.bots[i].cmd.fire = false;
            }
            if self.bots[i].cmd.fire {
                self.open_fire(i, now);
                self.bots[i].fired_at = now;
            }
            let g = std::time::Instant::now();
            self.torps(i, now);
            let c = std::time::Instant::now();
            self.consumables(i, now);
            self.spot_cmd(i);
            self.ph[10] += (g - t).as_micros() as u32;
            self.ph[11] += (c - g).as_micros() as u32;
            self.ph[12] += us(c);
        }
        let t = std::time::Instant::now();
        self.tel.resolve(now, &self.snap);
        self.ph[13] = us(t);
        let t3 = std::time::Instant::now();
        self.time_us[0] += (t1 - t0).as_micros() as u64;
        self.time_us[1] += (t2 - t1).as_micros() as u64;
        self.time_us[2] += (t3 - t2).as_micros() as u64;
        self.phases.push(self.ph);
    }

    fn update_beliefs(&mut self, now: f64) {
        let map = self.map.as_ref().map(|m| m.bind());
        let water = |p: Vector2| map.as_ref().is_none_or(|m| m.is_navigable_impl(p.x, p.y, LANE_CLEARANCE_M));
        let vis = self.vis.as_ref().map(|v| v.bind());
        let los = |a: Vector2, b: Vector2| vis.as_ref().is_none_or(|v| v.cell_of(a).zip(v.cell_of(b)).is_none_or(|(i, j)| v.visible_idx(i, j)));
        for (&team, h) in self.teams.iter_mut() {
            if h.enemies.update(now, &self.snap, team, &water, &los) > 0 {
                h.event = true;
            }
            if let (Some(lay), Some(vis)) = (&self.layout, &vis) {
                h.enemies.route(lay, vis);
            }
            if h.enemies.unrouted > 0 {
                self.tel.count("presumed_unrouted");
            }
            let alive = self.snap.allies_of(team).count();
            if alive < h.alive {
                h.event = true;
            }
            h.alive = alive;
        }
        for b in &self.bots {
            let Some(me) = self.snap.get(b.ship_id) else { continue };
            if me.alive && b.hp_at_pass - me.hp_frac >= HP_EVENT_DROP {
                if let Some(h) = self.teams.get_mut(&b.team) {
                    h.event = true;
                }
            }
        }
    }

    fn hive(&mut self, now: f64) {
        if let Some(team) = self.teams.iter().find(|(_, h)| h.pass.is_some()).map(|(&t, _)| t) {
            self.run_pass(team, now);
            return;
        }
        let mut teams: Vec<i32> = self.teams.keys().copied().collect();
        // One pass per frame, most overdue first: two teams' passes in one frame stack their cost.
        teams.sort_by(|a, b| self.teams[a].next_pass.total_cmp(&self.teams[b].next_pass));
        for team in teams {
            let h = self.teams.get_mut(&team).unwrap();
            if h.last_pass == 0.0 && h.next_pass == 0.0 {
                // Teams half an interval apart, so their passes never share a frame on the clock.
                h.next_pass = now + HIVE_INTERVAL_S * 0.5 * team.rem_euclid(2) as f64;
            }
            let due = now >= h.next_pass || (h.event && now - h.last_pass >= EVENT_MIN_GAP_S);
            if !due {
                continue;
            }
            if h.event {
                self.tel.count("hive_event_pass");
            }
            h.event = false;
            h.last_pass = now;
            h.next_pass = now + HIVE_INTERVAL_S;
            self.tel.count("hive_pass");
            self.solve_team(team, now);
            break;
        }
    }

    fn update_flanks(&mut self, team: i32, now: f64) {
        let h = self.teams.get_mut(&team).unwrap();
        if h.flanks.is_none() {
            if let (Some(o), Some(e)) = (h.enemies.own_spawn, h.enemies.enemy_spawn) {
                h.flanks = Some(Flanks::new(o, e, h.enemies.len()));
            }
        }
        let Some(f) = h.flanks.as_mut() else { return };
        f.update(&h.enemies, now);
        let mut seats: Vec<Seat> = self.bots.iter().enumerate()
            .filter(|(_, b)| b.team == team)
            .filter_map(|(i, b)| self.snap.get(b.ship_id).filter(|s| s.alive).map(|s| Seat {
                idx: i, pos: s.p2(), hp: s.hp_frac, apt: b.apt.level, style: b.style, role: b.role, since: b.role_since,
            }))
            .collect();
        for w in f.assign(&mut seats, now) {
            self.tel.count(w);
        }
        let p: Vec<f32> = f.groups.iter().filter(|g| g.live()).map(|g| g.pressure()).collect();
        if p.len() > 1 && p.iter().copied().fold(0.0, f32::max) > flank::IMBALANCED * p.iter().copied().fold(f32::INFINITY, f32::min) {
            self.tel.count("flank_imbalanced_pass");
        }
        for s in seats {
            self.bots[s.idx].role = s.role;
            self.bots[s.idx].role_since = s.since;
        }
    }

    fn update_field(&mut self, team: i32) {
        let (Some(lay), Some(vis)) = (&self.layout, &self.vis) else { return };
        let vis = vis.bind();
        let reach = self.reach.as_ref().map(|r| r.bind());
        let (snap, matrices) = (&self.snap, &mut self.matrices);
        let mut matrix = |id: i64| -> Option<Arc<GunMatrix>> {
            if let Some(m) = matrices.get(&id) {
                return Some(m.clone());
            }
            let s = snap.get(id)?;
            let m = reach.as_ref()?.ensure_matrix(Shell { speed: s.shell_speed, drag: s.shell_drag, range: s.gun_range, gun_h: s.gun_h })?;
            matrices.insert(id, m.clone());
            Some(m)
        };
        let h = self.teams.get_mut(&team).unwrap();
        h.field.build(lay, &vis, &h.enemies, &mut matrix);
        // Enemy cells: their own gun's rows (fire on us) and our guns' columns (our fire on them).
        type Want = (Arc<GunMatrix>, Vec<u32>, Vec<u32>, Vec<Vector2>);
        let mut want: HashMap<*const GunMatrix, Want> = HashMap::new();
        fn entry(want: &mut HashMap<*const GunMatrix, Want>, m: Arc<GunMatrix>) -> &mut Want {
            want.entry(Arc::as_ptr(&m)).or_insert_with(|| (m, Vec::new(), Vec::new(), Vec::new()))
        }
        let own: Vec<Arc<GunMatrix>> = snap.allies_of(team).filter(|s| s.alive).filter_map(|s| matrix(s.id)).collect();
        let aim_cells: Vec<usize> = h.field.sources.iter().filter(|g| !g.ahead && !g.seen).map(|g| g.cell)
            .chain(h.flanks.iter().flat_map(|f| f.groups.iter()).filter_map(|g| vis.cell_of(g.centre))).collect();
        for &c in &aim_cells {
            for m in &own {
                entry(&mut want, m.clone()).2.push(c as u32);
            }
        }
        for s in h.field.sources.iter() {
            if let Some(m) = matrix(s.id) {
                let w = entry(&mut want, m);
                w.1.push(s.cell as u32);
                w.3.push(s.at);
            }
            for m in &own {
                entry(&mut want, m.clone()).2.push(s.cell as u32);
            }
        }
        let slot = team.clamp(0, 1) as usize;
        for (m, mut rows, mut cols, at) in want.into_values() {
            rows.dedup();
            cols.sort_unstable();
            cols.dedup();
            m.demand(slot, rows, cols);
            m.set_sites(slot, at);
        }
        for _ in 0..h.field.missing_rows {
            self.tel.count("field_row_missing");
        }
    }

    /// Ascending aptitude: weaker bots commit first; stronger ones plan around them.
    fn solve_team(&mut self, team: i32, now: f64) {
        let t = std::time::Instant::now();
        self.update_flanks(team, now);
        self.ph[2] += us(t);
        let t0 = std::time::Instant::now();
        self.update_field(team);
        self.time_us[3] += t0.elapsed().as_micros() as u64;
        self.ph[3] += us(t0);
        let mut order: Vec<usize> = (0..self.bots.len())
            .filter(|&i| self.bots[i].team == team && self.snap.get(self.bots[i].ship_id).is_some_and(|s| s.alive))
            .collect();
        order.sort_by_key(|&i| (self.bots[i].apt.level, self.bots[i].ship_id));
        let store = self.store.clone();
        let tc = std::time::Instant::now();
        if let Some(s) = &store {
            let mut budget = station::REBUILDS_PER_PASS;
            'keys: for &i in &order {
                let b = &self.bots[i];
                for k in b.gun.pairs.values().flat_map(|p| p.keys.iter()).chain(b.threats.values().flat_map(|t| t.iter())).flatten() {
                    if self.curves.refresh(s, k, now) {
                        budget -= 1;
                        if budget == 0 {
                            break 'keys;
                        }
                    }
                }
            }
        }
        self.scan_us[2] += tc.elapsed().as_micros() as u64;
        self.ph[4] += us(tc);
        let n = order.len();
        let ts = std::time::Instant::now();
        let spot = self.spot_needs(team);
        self.ph[5] += us(ts);
        let t = std::time::Instant::now();
        self.plane_spotters(team, &spot, now);
        let spotters = if env_on("SHIPS_BOT5_SPOTTERS") { self.match_spotters(team, &spot) } else { HashMap::new() };
        self.ph[8] += us(t);
        self.teams.get_mut(&team).unwrap().pass = Some(Pass { order, next: 0, committed: Vec::with_capacity(n), spot, spotters });
        self.run_pass(team, now);
    }

    /// Per enemy in the field, the band v4's trade holds bot `i` to, and whether its secondaries win it up close.
    /// Per believed enemy not shooting us: the farm value of the ally it last hit, else of the best seen ally in its
    /// reach, as a mean_at level on us (INFINITY: we never outbid it); None when we would be its only target.
    fn focus_of(&self, i: usize, team: i32, now: f64) -> HashMap<i64, Option<f32>> {
        let b = &self.bots[i];
        let mut out = HashMap::new();
        let Some(me) = self.snap.get(b.ship_id) else { return out };
        let cap_us = (me.hp_frac * me.hp_max).max(1.0) * station::FARM_CAP_PER_MIN;
        let (field, en) = (&self.teams[&team].field, &self.teams[&team].enemies);
        let mates: Vec<&Bot> = self.bots.iter().filter(|o| o.team == team && o.ship_id != me.id).collect();
        for (id, now_i, _) in by_id(&field.sources) {
            let Some(e) = en.ship(id) else { continue };
            let s = e.reload as f64 * ON_US_RELOADS;
            if b.reads.on_us(id, now, s) {
                continue;
            }
            let at = field.sources[now_i].at;
            let value = |o: &Bot| {
                let a = self.snap.get(o.ship_id).filter(|a| a.alive)?;
                let f = fire_of(&self.curves, e, a, o.threats.get(&id))?;
                Some(station::farm(&f, a.p2().distance_to(at), (a.hp_frac * a.hp_max).max(1.0)))
            };
            let hit = mates.iter().filter(|o| o.reads.on_us(id, now, s))
                .max_by(|a, b| a.reads.last_land(id).unwrap_or(0.0).total_cmp(&b.reads.last_land(id).unwrap_or(0.0)));
            let v = match hit {
                Some(o) => {
                    let Some(v) = value(o) else { continue };
                    Some(v)
                }
                None => mates.iter().filter(|o| self.snap.get(o.ship_id).is_some_and(|a| a.alive && a.seen && a.p2().distance_to(at) <= e.gun_range))
                    .filter_map(|o| value(o)).reduce(f32::max),
            };
            out.insert(id, v.map(|v| if v >= cap_us { f32::INFINITY } else { v }));
        }
        out
    }

    fn aggression(&self, i: usize) -> f32 {
        self.bots[i].style.style().aggression
    }

    fn holds(&self, i: usize, team: i32, me: &snapshot::ShipState) -> HashMap<i64, Hold> {
        let bot = &self.bots[i];
        let aggression = self.aggression(i);
        let field = &self.teams[&team].field;
        let en = &self.teams[&team].enemies;
        let theirs = threats_of(field, bot, en, &self.curves, &self.matrices, &mut Vec::new(), false);
        let k_in = *self.calib_in.get(&class_key(me.class)).unwrap_or(&1.0);
        let my_hp = (me.hp_frac * me.hp_max).max(1.0);
        let budget = trade::TTK_BUDGET_SHARE * self.time_left.max(60.0);
        let mut bearings: Vec<f32> = field.sources.iter().filter(|s| !s.ahead && !s.presumed)
            .filter(|s| en.ship(s.id).is_some_and(|e| s.at.distance_to(me.p2()) <= e.gun_range * 1.05))
            .map(|s| (s.at.x - me.pos.x).atan2(s.at.y - me.pos.z)).collect();
        let crossfire = station::arc_of(&mut bearings);
        // Gun ships' torpedoes are for close quarters they fall into, not a range to seek.
        let me = &if me.torp_boat() { *me } else { snapshot::ShipState { torp_range: 0.0, ..*me } };
        let mut out = HashMap::new();
        for (id, _, _) in by_id(&field.sources) {
            let Some(e) = en.ship(id) else { continue };
            let ours = fire_of(&self.curves, me, e, bot.gun.pairs.get(&id).map(|q| &q.keys));
            let k_out = *self.calib_out.get(&format!("{:?}>{:?}", me.class, e.class)).unwrap_or(&1.0);
            let us = trade::Side { ship: me, fire: ours.as_ref(), k: k_out, hp: my_hp };
            let them = trade::Side { ship: e, fire: theirs.iter().find(|t| t.fire.ship.id == id).map(|t| &t.fire), k: k_in,
                hp: (e.hp_frac * e.hp_max).max(1.0) };
            let t = trade::desired(&us, &them, me.hp_frac, aggression, budget);
            let brawl = bot.brawler && crossfire <= BRAWL_CROSSFIRE;
            let (lo, hi) = if brawl { (0.0, trade::BRAWL_RANGE_M.min(t.range)) } else { t.band };
            out.insert(id, Hold { trade: t, band: (lo, hi), ring: if brawl || !e.threatens() { 0.0 } else { (lo - RING_IN_M).max(0.0) }, brawl });
        }
        out
    }

    /// Per-enemy spot contracts: planes on task and allies already lighting an enemy (now or from their held station)
    /// cover it; the rest go greedily to the (ship, enemy) pair whose spot point unlocks the most allied fire (our own we
    /// would fire anyway) for the least exposure. A held contract keeps SPOT_KEEP_SHARE. Every destroyer is a key.
    fn match_spotters(&mut self, team: i32, spot: &HashMap<i64, SpotNeed>) -> HashMap<usize, Option<i64>> {
        struct Cand { i: usize, id: i64, p: Vector2, score: f32 }
        let mut out = HashMap::new();
        let Some(vis) = &self.vis else { return out };
        let vis = vis.bind();
        let (field, en) = (&self.teams[&team].field, &self.teams[&team].enemies);
        let mates: Vec<usize> = (0..self.bots.len()).filter(|&i| self.bots[i].team == team
            && self.snap.get(self.bots[i].ship_id).is_some_and(|s| s.alive && s.class != HullClass::Cv)).collect();
        let foes: Vec<(&field::Source, &ShipState)> = field.sources.iter().filter(|s| !s.ahead).filter_map(|s| Some((s, en.ship(s.id)?))).collect();
        let sees = |from: Vector2, s: &field::Source, e: &ShipState| from.distance_to(s.at) <= e.conceal
            && vis.cell_of(from).is_some_and(|k| vis.visible_idx(k, s.cell));
        let holder = |id: i64| mates.iter().map(|&i| &self.bots[i]).find(|b| b.spot_for == Some(id)).map(|b| b.ship_id);
        let planes: Vec<i64> = self.bots.iter().filter(|b| b.team == team && (b.inputs.spot_active || b.inputs.spot_ready))
            .filter_map(|b| b.spot_target).collect();
        let mut covered: HashSet<i64> = foes.iter().filter(|(s, e)| {
            let h = holder(s.id);
            planes.contains(&s.id) || spot.get(&s.id).is_some_and(|n| n.lit_by.iter().any(|&l| Some(l) != h))
                || mates.iter().map(|&i| &self.bots[i]).filter(|b| Some(b.ship_id) != h)
                    .filter_map(|b| b.plan.filter(|p| p.posture != Posture::Disengage)).any(|p| sees(p.station, s, e))
        }).map(|(s, _)| s.id).collect();
        let open = foes.len() - covered.len();
        let mut cands: Vec<Cand> = Vec::new();
        for &i in &mates {
            let b = &self.bots[i];
            let Some(me) = self.snap.get(b.ship_id) else { continue };
            if b.plan.is_some_and(|p| p.posture == Posture::Disengage) {
                continue;
            }
            let dark = me.class == HullClass::Dd;
            let my_hp = (me.hp_frac * me.hp_max).max(1.0);
            let k_in = *self.calib_in.get(&class_key(me.class)).unwrap_or(&1.0);
            let risk = b.style.style().risk * SPOT_CLASS_RISK[match me.class { HullClass::Dd => 0, HullClass::Ca => 1, _ => 2 }];
            let shooters: Vec<(Vector2, f32, f32, f32, Fire)> = foes.iter()
                .filter_map(|(s, e)| Some((s.at, s.weight, e.sensor_reach(), e.gun_range, fire_of(&self.curves, e, e, b.threats.get(&s.id))?))).collect();
            for (s, e) in foes.iter().filter(|(s, _)| !covered.contains(&s.id)) {
                let (lo, hi) = spot_band(me, e);
                let r = me.p2().distance_to(s.at).clamp(lo, hi.max(lo));
                let dir = Some(me.p2() - s.at).filter(|d| d.length() > 1.0).map_or(Vector2::new(0.0, 1.0), |d| d.normalized());
                let Some(p) = SPOT_SWING.iter().map(|&a| s.at + dir.rotated(a) * r)
                    .find(|&q| vis.cell_of(q).is_some_and(|k| vis.sdf_c[k] >= SPOT_POINT_CLEAR_M && vis.visible_idx(k, s.cell))) else { continue };
                let seen = !dark || shooters.iter().any(|f| f.0.distance_to(p) <= (me.conceal * snapshot::SPOT_SAFE).max(f.2));
                let cost = if seen {
                    shooters.iter().filter(|f| f.0.distance_to(p) <= f.3).map(|f| f.4.mean_at(f.0.distance_to(p)) * f.1).sum::<f32>() * k_in / my_hp
                } else { 0.0 };
                let others: f32 = spot.get(&s.id).map_or(0.0, |n| n.fire.iter().filter(|f| f.0 != me.id).map(|f| f.1).sum());
                let keep = if b.spot_for == Some(s.id) { 1.0 + SPOT_KEEP_SHARE } else { 1.0 };
                let score = others * keep - risk * cost;
                if score > 0.0 {
                    cands.push(Cand { i, id: s.id, p, score });
                }
            }
        }
        cands.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut contracts: HashMap<i64, i64> = HashMap::new();
        let mut tel: Vec<&'static str> = Vec::new();
        for c in cands {
            if out.contains_key(&c.i) || covered.contains(&c.id) {
                continue;
            }
            out.insert(c.i, Some(c.id));
            covered.insert(c.id);
            for (s, e) in &foes {
                if sees(c.p, s, e) {
                    covered.insert(s.id);
                }
            }
            let b = &self.bots[c.i];
            contracts.insert(c.id, b.ship_id);
            tel.push(match self.snap.get(b.ship_id).map(|s| s.class) {
                Some(HullClass::Dd) => "spot_contract_dd",
                Some(HullClass::Ca) => "spot_contract_ca",
                _ => "spot_contract_bb",
            });
            if b.spot_for != Some(c.id) {
                tel.push("spot_contract_new");
            }
        }
        let unmatched = foes.iter().filter(|(s, _)| !covered.contains(&s.id)).count();
        for &i in &mates {
            if self.snap.get(self.bots[i].ship_id).is_some_and(|s| s.class == HullClass::Dd) {
                out.entry(i).or_insert(None);
            }
        }
        drop(vis);
        self.teams.get_mut(&team).unwrap().contracts = contracts;
        for _ in 0..open {
            tel.push("spot_open");
        }
        for _ in 0..unmatched {
            tel.push("spot_unmatched");
        }
        for k in tel {
            self.tel.count(k);
        }
        out
    }

    /// Per enemy in the field: allies lighting it now (eyes with line of sight, or radar/hydro), and bots' fire on it.
    fn spot_needs(&self, team: i32) -> HashMap<i64, SpotNeed> {
        let mut out: HashMap<i64, SpotNeed> = HashMap::new();
        let Some(vis) = &self.vis else { return out };
        let vis = vis.bind();
        let (field, en) = (&self.teams[&team].field, &self.teams[&team].enemies);
        for s in field.sources.iter().filter(|s| !s.ahead) {
            let Some(e) = en.ship(s.id) else { continue };
            let n = out.entry(s.id).or_default();
            let hp = (e.hp_frac * e.hp_max).max(1.0);
            for a in self.snap.allies_of(team).filter(|a| a.alive) {
                let d = a.p2().distance_to(s.at);
                let eyes = d <= e.conceal && vis.cell_of(a.p2()).is_some_and(|k| vis.visible_idx(k, s.cell));
                if eyes || d <= a.force_spot {
                    n.lit_by.push(a.id);
                }
                if d > a.gun_range {
                    continue;
                }
                let Some(b) = self.bots.iter().find(|b| b.ship_id == a.id) else { continue };
                let w = if b.assign.target.is_none_or(|t| t == s.id) { 1.0 } else { SPOT_BUSY_W };
                if let Some(f) = fire_of(&self.curves, a, e, b.gun.pairs.get(&s.id).map(|q| &q.keys)) {
                    let k = *self.calib_out.get(&format!("{:?}>{:?}", a.class, e.class)).unwrap_or(&1.0);
                    n.fire.push((a.id, w * f.mean_at(d) * k * s.weight / hp));
                }
            }
        }
        out
    }

    /// Resolves the pass's bots in order until REPLANS_PER_FRAME of them re-planned; the rest wait for the next frame.
    fn run_pass(&mut self, team: i32, now: f64) {
        let Some(mut p) = self.teams.get_mut(&team).and_then(|h| h.pass.take()) else { return };
        let t_pass = std::time::Instant::now();
        let contracted: HashSet<i64> = p.spotters.values().flatten().copied().collect();
        let (mut scan_sum, mut valid_sum) = (0u32, 0u32);
        let store = self.store.clone();
        let mut scan_t = [0u64; 3];
        let time_mult = self.time_mult;
        let mut replans = 0u32;
        while p.next < p.order.len() && replans < REPLANS_PER_FRAME {
            let i = p.order[p.next];
            p.next += 1;
            let snap = &self.snap;
            let Some(me) = snap.get(self.bots[i].ship_id).filter(|s| s.alive) else { continue };
            let en = &self.teams[&team].enemies;
            let bot = &self.bots[i];
            let flank = bot.role.zip(self.teams[&team].flanks.as_ref()).map(|(r, f)| {
                let (ids, centre) = f.view(r, me.p2());
                FlankView { ids, centre }
            });
            let mut holds = self.holds(i, team, me);
            let focus = self.focus_of(i, team, now);
            let (mut danger, dtel) = self.danger(i, team, &p.spot, &holds, &focus, now);
            let engage_r = smoothed_engagement_range(&mut self.bots[i], me, engagement_range(me, danger.threat), now);
            for w in dtel {
                self.tel.count(w);
            }
            if let Some(pl) = self.bots[i].plan {
                self.tel.count(match pl.posture { Posture::Engage => "posture_engage", Posture::TorpRun => "posture_torp", Posture::Disengage => "posture_disengage" });
            }
            if danger.cover_first {
                self.tel.count("cover_first");
            }
            if danger.threat >= hive::DISENGAGE_THREAT {
                self.tel.count("threat_high");
            }
            let spot_on = p.spotters.get(&i).copied().flatten();
            // v4 _cover_first: DANGEROUS_SHOOTERS in range of us we lose the trade to.
            let dangerous = holds.iter().filter(|(id, h)| h.trade.desire == trade::Desire::Lose
                && en.ship(**id).is_some_and(|e| e.p2().distance_to(me.p2()) <= e.gun_range)).count();
            if !danger.spotting && dangerous >= DANGEROUS_SHOOTERS && !danger.cover_first {
                danger.cover_first = true;
                self.tel.count("cover_first_shooters");
            }
            if let Some(e) = spot_on.and_then(|id| en.ship(id)) {
                let (s, h) = (spot_band(me, e), holds.get_mut(&e.id));
                if let Some(h) = h {
                    h.band = if h.band.0 <= s.1 { (h.band.0, h.band.1.min(s.1)) } else { s };
                    h.ring = h.ring.min((h.band.0 - RING_IN_M).max(0.0));
                }
            }
            if scan_trace() {
                for (id, h) in &holds {
                    godot_print!("trade5 t={:.0} {} vs {} {:?} r={:.0} band={:.0}-{:.0} ring={:.0} brawl={} spot={}", now, self.bots[i].name,
                        en.ship(*id).map_or(0.0, |e| e.conceal), h.trade.desire, h.trade.range, h.band.0, h.band.1, h.ring, h.brawl, spot_on == Some(*id));
                }
            }
            let bands: HashMap<i64, (f32, f32)> = holds.iter().map(|(&id, h)| (id, h.band)).collect();
            self.bots[i].ring_log = holds.iter().map(|(&id, h)| (id, h.ring, h.trade.range)).collect();
            let bot = &self.bots[i];
            let brawl = bot.assign.target.and_then(|t| holds.get(&t)).is_some_and(|h| h.brawl);
            let tgt_band = bot.assign.target.and_then(|t| holds.get(&t)).map(|h| h.band);
            let b = &mut self.bots[i];
            (b.brawl, b.spot_for, b.trade_band) = (brawl, spot_on, tgt_band);
            let my = me.p2();
            let mut on_us: Vec<f32> = en.live().filter(|e| e.p2().distance_to(my) <= e.gun_range)
                .map(|e| stance::bearing(my, e.p2())).collect();
            let prio = b.assign.target.and_then(|id| en.live_ship(id))
                .and_then(|t| holds.get(&t.id).filter(|h| h.ring > 0.0).map(|h| (t.p2(), h.ring)));
            let inside = if b.ring_kiting { RING_KITE_OUT_M } else { RING_KITE_IN_M };
            let crossfire = station::arc_of(&mut on_us);
            b.ring_kiting = crossfire <= RING_KITE_ARC && prio.is_some_and(|(at, r)| r - at.distance_to(my) > inside);
            let kite_axis = prio.filter(|_| b.ring_kiting).map(|(at, _)| stance::bearing(at, my));
            if kite_axis.is_some() {
                self.tel.count("ring_in");
            }
            if brawl {
                self.tel.count("brawl");
            }
            let threat_axis = self.threat_axis(i, team, now);
            let bot = &self.bots[i];
            let fired_on = now < bot.fired_on_until || en.tracks().any(|t| bot.reads.on_us(t.ship.id, now, t.ship.reload as f64 * ON_US_RELOADS));
            if fired_on && me.seen {
                self.tel.count("fire_cones");
            }
            let m = Member { threat_axis, fired_on, me, engage_r, aggression: self.aggression(i), apt: bot.apt, plan: bot.plan, assign: bot.assign, blocked_s: bot.blocked_s,
                torp: bot.torp.map(|t| (t.range, bot.inputs.torp_ready > 0)), flank, danger, bands: bands.clone(), brawl, kite_axis,
                under_fire: now < bot.fired_on_until, pinned: bot.pinned, brawler: bot.brawler, crossfire,
                bounds: self.map.as_ref().map(|m| { let m = m.bind(); (Vector2::new(m.min_x, m.min_z), Vector2::new(m.max_x, m.max_z)) }),
                cover_ok: me.class != HullClass::Dd && !brawl && spot_on.is_none(),
                spot_dd: me.class == HullClass::Dd && p.spotters.contains_key(&i),
                spot_for: spot_on,
                spot_lights: p.spot.iter().any(|(id, n)| n.lit_by.contains(&me.id) && en.ship(*id).is_some_and(|e| snap.allies_of(team)
                    .any(|a| a.alive && a.id != me.id && a.p2().distance_to(e.p2()) <= a.gun_range))),
                torp_target: bot.torp_target, smoke_hold: bot.smoke_fight.is_none() && now - bot.smoked_at < bot.inputs.smoke_hold_s as f64,
                smoke_fight: bot.smoke_fight };
            self.bots[i].danger = m.danger;
            self.bots[i].spot_lights = m.spot_lights;
            let bot = &self.bots[i];
            let live = &self.live;
            let gun = &bot.gun;
            let mut no_table = 0u32;
            let mut ev = |t: &snapshot::ShipState| -> Option<f32> {
                let s = store.as_ref()?;
                let l = live.get(&t.id).cloned().unwrap_or_default();
                let tof = gun.flight_time(me.pos, t.pos, time_mult).unwrap_or(0.0);
                let r = (0..2).filter_map(|a| gun.best(s, me, t, &l, a, tof)).map(|b| b.value).fold(None, |m: Option<f32>, v| Some(m.map_or(v, |m| m.max(v))));
                if r.is_none() {
                    no_table += 1;
                }
                r
            };
            let shots = &self.shots;
            let island = self.island.as_ref();
            let nav = bot.nav.bind();
            let clearance = nav.get_ship_clearance();
            let map = self.map.as_ref().map(|m| m.bind());
            let nav_ok = |q: Vector2| map.as_ref().is_some_and(|m| m.is_navigable_impl(q.x, q.y, clearance));
            let land = |q: Vector2| map.as_ref().map_or(0.0, |m| m.get_distance_impl(q.x, q.y));
            let shot = |st: Vector2, aim: Vector2| -> bool {
                let (Some(g), Some(m)) = (&bot.shot_gun, &map) else { return false };
                m.is_navigable_impl(st.x, st.y, clearance)
                    && (shots.clear(g, st, aim) || island.zip(bot.flight).is_some_and(|(i, f)| i.shot(&f, st, aim)))
            };
            let field = &self.teams[&team].field;
            let (curves, matrices) = (&self.curves, &self.matrices);
            let (calib_in, calib_out) = (&self.calib_in, &self.calib_out);
            let vis = self.vis.as_ref().map(|v| v.bind());
            let mut scan_tel: Vec<&'static str> = Vec::new();
            let mates: Vec<Vector2> = self.bots.iter()
                .filter(|o| o.team == team && o.ship_id != me.id && o.role.is_some() && o.role == bot.role
                    && snap.get(o.ship_id).is_some_and(|s| s.alive))
                .filter_map(|o| o.plan.filter(|p| p.posture == Posture::Engage).map(|p| p.station)).collect();
            let taken: Vec<Vector2> = self.bots.iter()
                .filter(|o| o.team == team && o.ship_id != me.id && snap.get(o.ship_id).is_some_and(|s| s.alive))
                .filter_map(|o| o.plan.filter(|p| p.posture == Posture::Engage).map(|p| p.station)).collect();
            let front = self.teams[&team].flanks.as_ref().map(|f| f.axis());
            // v4 _engaged_elsewhere: its shells land on an ally, not on us, and its guns are not on us.
            let busy: HashSet<i64> = en.tracks().map(|t| &t.ship).filter(|e| {
                let s = e.reload as f64 * ON_US_RELOADS;
                !bot.reads.on_us(e.id, now, s)
                    && !(me.seen && self.aim_points.get(&e.id).is_some_and(|a| a.distance_to(me.p2()) < AIM_AT_US_M))
                    && self.bots.iter().any(|o| o.team == team && o.ship_id != me.id && snap.get(o.ship_id).is_some_and(|s| s.alive)
                        && o.reads.on_us(e.id, now, s))
            }).map(|e| e.id).collect();
            let my_hp = (me.hp_frac * me.hp_max).max(1.0);
            let k_in = *calib_in.get(&class_key(me.class)).unwrap_or(&1.0);
            let rings: Vec<(Vector2, f32)> = threats_of(field, bot, en, curves, matrices, &mut Vec::new(), false).iter()
                .filter(|t| t.fire.ship.threatens()).map(|t| (t.at, holds.get(&t.fire.ship.id).map_or(0.0, |h| (h.ring - t.spread).max(0.0)))).collect();
            let mut refuted: Vec<Vector2> = Vec::new();
            let mut def_cone = None;
            let mut scan = |req: &station::Req| -> Option<station::Found> {
                let ts = std::time::Instant::now();
                let (Some(lay), Some(vis), Some(feats)) = (&self.layout, &vis, &self.features) else { return None };
                let mut threats = [threats_of(field, bot, en, curves, matrices, &mut scan_tel, false),
                    threats_of(field, bot, en, curves, matrices, &mut Vec::new(), true)];
                for ts in threats.iter_mut() {
                    ts.retain(|t| t.fire.ship.threatens());
                }
                let lit: Vec<&ShipState> = snap.allies_of(team).filter(|a| a.alive && a.seen && a.id != me.id).collect();
                for t in threats.iter_mut().flatten() {
                    t.aim = aim_share(snap, team, me, t.at, t.range);
                    let near = lit.iter().min_by(|a, b| a.p2().distance_to(t.at).total_cmp(&b.p2().distance_to(t.at)));
                    (t.front, t.front_hp) = near.map_or((f32::INFINITY, 0.0), |a| {
                        let ratio = my_hp / (a.hp_frac * a.hp_max).max(1.0);
                        (a.p2().distance_to(t.at), if a.hp_frac > 0.0 && ratio > 1.0 { ratio } else { 0.0 })
                    });
                    t.aggro = if bot.reads.on_us(t.fire.ship.id, now, t.fire.ship.reload as f64 * ON_US_RELOADS) { 1.0 }
                        else { 1.0 / (1 + lit.iter().filter(|a| a.p2().distance_to(t.at) <= t.range).count()) as f32 };
                    if busy.contains(&t.fire.ship.id) {
                        (t.aggro, t.front, t.front_hp) = (ENGAGED_AGGRO, f32::INFINITY, 0.0);
                    }
                    t.focus = focus.get(&t.fire.ship.id).copied().flatten();
                    t.ring = holds.get(&t.fire.ship.id).map_or(0.0, |h| (h.ring - t.spread).max(0.0));
                }
                if req.moved_from.is_some() {
                    for t in &threats[0] {
                        scan_tel.push("harm_threat");
                        if busy.contains(&t.fire.ship.id) {
                            scan_tel.push("harm_busy");
                        } else if t.aggro >= 1.0 {
                            scan_tel.push("harm_on_us");
                        }
                        if t.front_hp > 0.0 {
                            scan_tel.push("harm_tankier");
                        }
                    }
                }
                let own = matrices.get(&me.id);
                let mut foes: Vec<station::Foe> = Vec::new();
                let list = &field.sources;
                for (id, now_i, ahead_i) in by_id(list) {
                    let Some(e) = en.ship(id) else { continue };
                    let theirs = m.flank.as_ref().is_some_and(|f| !f.ids.contains(&id)) && req.target != Some(id) && spot_on != Some(id)
                        && list[now_i].at.distance_to(me.p2()) > e.gun_range * 1.05;
                    if theirs {
                        continue;
                    }
                    let Some(fire) = fire_of(curves, me, e, bot.gun.pairs.get(&id).map(|q| &q.keys)) else {
                        if req.target == Some(id) {
                            scan_tel.push("station_no_value");
                        }
                        continue;
                    };
                    let pos = |i: usize| {
                        let s = &list[i];
                        station::Pos { at: if req.target == Some(id) && !s.ahead { req.aim.unwrap_or(s.at) } else { s.at }, cell: s.cell, col: own.and_then(|m| m.col(s.cell)) }
                    };
                    if req.target == Some(id) && own.and_then(|m| m.col(list[now_i].cell)).is_none() {
                        scan_tel.push("station_no_column");
                    }
                    let spot = p.spot.get(&id).filter(|n| !n.lit_by.iter().any(|&l| l != me.id))
                        .map_or(0.0, |n| n.fire.iter().filter(|f| f.0 != me.id).map(|f| f.1).sum());
                    let w = if contracted.contains(&id) { 1.0 } else { list[now_i].weight };
                    let k_out = *calib_out.get(&format!("{:?}>{:?}", me.class, fire.ship.class)).unwrap_or(&1.0) * w;
                    let hp = (fire.ship.hp_frac * fire.ship.hp_max).max(1.0);
                    let band = bands.get(&id).copied().unwrap_or((req.lo, req.hi));
                    let must = spot_on == Some(id) && !req.escape;
                    foes.push(station::Foe { hp, k_out, primary: req.target == Some(id), spot, band, must, at: [pos(now_i), pos(ahead_i)], fire });
                }
                let bloom = me.conceal.max(me.gun_range);
                let seen = [false, true].map(|later| [bloom, me.conceal * snapshot::SPOT_SAFE].map(|r| field.seen_by(lay, vis, r, |s| later || !s.ahead)));
                let aims: Vec<(Vector2, Arc<[u64]>)> = field.sources.iter().filter(|g| !g.ahead && !g.seen).map(|g| g.at)
                    .chain(m.flank.as_ref().and_then(|f| f.centre))
                    .filter_map(|q| Some((q, own?.col(vis.cell_of(q)?)?))).collect();
                let sc = Scan { lay, vis, feats, foes, threats, seen, shot: &field.shot, field, island: self.island.as_ref(), arc: bot.flight, nav_ok: &nav_ok, land: &land, aims, route: Default::default(), moved: Default::default(), window: Default::default(), why: Default::default(), my: me.p2(), speed: me.max_speed, conceal: me.conceal,
                    clearance, turn_radius: me.turn_radius, risk: bot.style.style().risk, reach: me.gun_range, my_hp, k_in, mates: mates.clone(), taken: taken.clone(), front,
                    dark_ok: me.class == HullClass::Dd,
                    needs_los: me.class == HullClass::Dd && !me.torp_boat(),
                    allies: {
                        let a: Vec<Vector2> = snap.allies_of(team).filter(|a| a.alive && a.id != me.id).map(|a| a.p2()).collect();
                        (!a.is_empty()).then(|| a.iter().copied().sum::<Vector2>() / a.len() as f32)
                    } };
                let aim = req.aim.unwrap_or(req.anchor);
                let tcell = vis.cell_of(aim);
                let t0 = std::time::Instant::now();
                scan_t[2] += (t0 - ts).as_micros() as u64;
                if let Some(a) = &req.hide {
                    let mut a = a.clone();
                    a.exclude.extend(bot.cover_blocked.iter().map(|&(q, _)| (q, cover::BLOCK_M)));
                    if !req.escape {
                        a.exclude.extend(taken.iter().map(|&q| (q, station::MATE_SEP_M)));
                    }
                    let mut cd = cover::CoverDiag::default();
                    let (hit, why) = match req.only {
                        Some(q) => match sc.cover_eval(&a, q) {
                            Ok((h, shot, soft)) => (Some((h, shot, soft)), soft.unwrap_or("ok")),
                            Err(w) => (None, w),
                        },
                        None => (sc.cover(&a, &mut cd).map(|h| (h, true, None)), "none"),
                    };
                    let us = t0.elapsed().as_micros() as u64;
                    scan_t[0] += us;
                    if scan_trace() {
                        let near = a.near.map_or("-".to_string(), |(_, r)| format!("{:.0}", r));
                        godot_print!("cover5 t={:.0} {} {} {} from=({:.0},{:.0}) near={} clip={} excl={} foes={} aims={} cells={} why={:?} mesh={:?} tries={} refuted={} us={} | {}",
                            now, bot.name, if a.offense { "off" } else { "def" }, if req.only.is_some() { "hold" } else if a.deep_only { "deep" } else { "search" },
                            a.from.x, a.from.y, near, a.clip.len(), a.exclude.len(), sc.foes.len(), sc.aims.len(), cd.cells,
                            cd.why.each_ref().map(|c| c.get()), cd.mesh.each_ref().map(|c| c.get()), cd.tries, cd.refuted.len(), us,
                            hit.map_or(format!("none {}", why), |(h, shot, _)| format!("at=({:.0},{:.0}) r={:.0} route={:.0} deep={} dark={} shielded={} targets={} shot={} quarter={} {}",
                                h.station.x, h.station.y, h.station.distance_to(me.p2()), h.route, h.deep, h.dark, h.shielded, h.targets, shot, cd.quarter, why)));
                    }
                    if !a.offense && req.only.is_none() {
                        def_cone = Some((a.from, a.axis, a.cone_half, a.away_ratio));
                        if scan_trace() {
                            let rel = |q: Vector2| { let d = q - me.p2(); (hive::wrap(d.x.atan2(d.y) - me.heading()).to_degrees(), d.length()) };
                            let bow = cover::CoverArgs { axis: me.heading(), cone_half: BOW_CONE_HALF, away_ratio: f32::INFINITY, ..a.clone() };
                            let alt = sc.cover(&bow, &mut cover::CoverDiag::default());
                            let away = req.cones.first().map_or(f32::NAN, |c| hive::wrap(c.0 - me.heading()).to_degrees());
                            godot_print!("dcone5 t={:.0} {} class={:?} away_rel_bow={:.0} axis_rel_bow={:.0} ratio={} pick={} bow_alt={}", now, bot.name, me.class, away,
                                if a.axis.is_finite() { hive::wrap(a.axis - me.heading()).to_degrees() } else { f32::NAN }, a.away_ratio,
                                hit.map_or("none".into(), |(h, _, _)| { let (b, d) = rel(h.station); format!("{:.0}/{:.0}/{}{}", b, d, if h.deep { "deep" } else { "edge" }, if h.dark { "-dark" } else { "" }) }),
                                alt.map_or("none".into(), |h| { let (b, d) = rel(h.station); format!("{:.0}/{:.0}/{}{}", b, d, if h.deep { "deep" } else { "edge" }, if h.dark { "-dark" } else { "" }) }));
                        }
                    }
                    refuted.extend(cd.refuted.iter().copied());
                    scan_tel.push(match (req.only.is_some(), hit.is_some()) {
                        (true, true) if hit.is_some_and(|h| h.2.is_some()) => "cover_hold_soft",
                        (true, true) => "cover_hold_ok",
                        (true, false) => "cover_hold_fail",
                        (false, true) => "cover_found",
                        (false, false) => "cover_none",
                    });
                    return hit.map(|(h, shot, soft)| station::Found { station: h.station, shot, value: 0.0, exposure: 0.0, net: 0.0,
                        dark: !a.offense && !h.shielded, negative: false, candidates: cd.cells, kite: false, deep: h.deep, targets: h.targets, soft, route: h.route });
                }
                let mut exact_us = 0u64;
                let centre = tcell.map(|c| vis.centres[c]);
                let mut diag = scan_trace().then(station::Diag::default);
                let f = sc.run(req, &mut |p| {
                    let t = std::time::Instant::now();
                    let r = shot(p, aim);
                    if !r {
                        if let (Some(g), Some(mp)) = (&bot.shot_gun, &map) {
                            scan_tel.push(if !mp.is_navigable_impl(p.x, p.y, clearance) { "exact_nav_fail" }
                                else if centre.is_some_and(|c| shots.clear(g, p, c)) { "exact_ray_fail_centre_ok" }
                                else { "exact_ray_fail" });
                        }
                    }
                    exact_us += t.elapsed().as_micros() as u64;
                    r
                }, diag.as_mut());
                scan_tel.extend(sc.why.take());
                if let Some(d) = diag.as_ref().filter(|_| req.only.is_none()) {
                    let c = |c: &station::DiagCell| format!("r={:.0} v={:.4} x={:.4} t={:.0}s s={:.4} at=({:.0},{:.0})",
                        c.range, c.value, c.exposure, c.transit_s, c.score, c.p.x, c.p.y);
                    let tgt = req.target.and_then(|id| en.ship(id));
                    godot_print!("scan5 t={:.0} {} {:?}/{} hp={:.2}/{:.0} conceal={:.0} gun={:.0} tgt={} band={:.0}-{:.0} my_r={:.0} foes={} cands berth={} gap={} other={} passing={} hidden={} shielded={} us={} | pick {} dark={} neg={} | cover {}",
                        now, bot.name, me.class, bot.style.name(), me.hp_frac, me.hp_max, me.conceal, me.gun_range,
                        tgt.map_or("-".to_string(), |t| format!("{:?}", t.class)), req.lo, req.hi, me.p2().distance_to(req.anchor),
                        sc.foes.len(), d.kinds[0], d.kinds[1], d.kinds[2], d.passing, d.hidden, d.shielded, d.us,
                        d.pick.map_or("none".to_string(), |(p, shot)| format!("{} shot={}", c(&p), shot)),
                        f.is_some_and(|f| f.dark), f.is_some_and(|f| f.negative),
                        d.cover.map_or("none".to_string(), |(p, why)| format!("{} why={}", c(&p), why)));
                }
                scan_t[0] += t0.elapsed().as_micros() as u64 - exact_us;
                scan_t[1] += exact_us;
                if req.only.is_some() {
                    scan_tel.push(if f.is_some() { "station_hold_ok" } else { "station_hold_check" });
                    return f;
                }
                scan_tel.push(if f.is_some() { "station_scan" } else { "station_scan_empty" });
                if let (Some((from, _)), Some(f)) = (req.moved_from, f.as_ref()) {
                    let d = f.station.distance_to(from);
                    scan_tel.push(if from == me.p2() { "move_from_us" } else if d < 1000.0 { "move_stay" } else if d < 3000.0 { "move_near" } else { "move_far" });
                }
                if f.is_some_and(|f| f.negative) {
                    scan_tel.push("station_negative");
                }
                if f.is_some_and(|f| f.dark) {
                    scan_tel.push("station_dark");
                }
                if req.target.is_some() && f.is_some_and(|f| !f.shot) {
                    scan_tel.push("station_no_shot");
                }
                f
            };
            let old = m.plan;
            let (kite_axis, n_src, n_holds) = (m.kite_axis, field.sources.len(), holds.len());
            let claims = &self.teams[&team].spot_claims;
            let mut claimed: Vec<i64> = Vec::new();
            let mut spot_d = spot::Diag::default();
            let spot_need = &p.spot;
            let mut spot_fn = |st: &mut spot::SpotState, seed: Vector2| -> Option<(Vector2, f32, bool)> {
                let vis = vis.as_deref()?;
                let my = me.p2();
                let sm = spot::Me { conceal: me.conceal + 2.0 * me.turn_radius, hp_frac: me.hp_frac, sensor: me.force_spot };
                let lit_by_other = |id: i64| en.live_ship(id).is_some() && spot_need.get(&id).is_some_and(|n| n.lit_by.iter().any(|&l| l != me.id));
                let claim_ok = |id: i64| claims.get(&id).is_none_or(|&(s, t)| s == me.id || now - t > spot::CLAIM_TTL_S
                    || snap.get(s).is_none_or(|s| !s.alive));
                let mut entries: Vec<spot::Entry> = Vec::new();
                let mut lit: Vec<(Vector2, Vector2)> = Vec::new();
                for t in en.tracks() {
                    let e = &t.ship;
                    let v = Vector2::new(e.vel.x, e.vel.z);
                    let spread = match t.know {
                        enemies::Know::Live => 0.0,
                        enemies::Know::Lost => ((now - t.last_seen) as f32 * spot::SPREAD_MPS).min(spot::SPREAD_MAX_M),
                        enemies::Know::Never => t.spread,
                    };
                    let pos = if e.seen { t.pos() + v * spot::LEAD_S } else { t.pos() };
                    if e.seen {
                        lit.push((e.p2(), v));
                    }
                    let mine = spot_on == Some(e.id) && !e.seen;
                    let wanted = if t.know == enemies::Know::Never { mine } else { !lit_by_other(e.id) && claim_ok(e.id) };
                    entries.push(sm.contact(e.id, pos, e.seen, spread, e.conceal, e.force_spot, mine, wanted));
                }
                entries.truncate(64);
                if entries.is_empty() {
                    return None;
                }
                if !entries.iter().any(|e| e.wanted) {
                    for e in entries.iter_mut() {
                        e.wanted = true;
                    }
                }
                let allies: Vec<Vector2> = snap.allies_of(team).filter(|a| a.alive).map(|a| a.p2()).collect();
                let ec = entries.iter().map(|e| e.pos).sum::<Vector2>() / entries.len() as f32;
                let spawn_fwd = en.enemy_spawn.zip(en.own_spawn).map_or(Vector2::ZERO, |(e, o)| e - o);
                let gun = me.gun_range.max(1.0);
                let danger = entries.iter().find(|e| e.id.is_some() && e.id == spot_on).map(|e| e.pos).unwrap_or_else(|| {
                    let (sum, w) = entries.iter().fold((Vector2::ZERO, 0.0), |(s, w), e| {
                        let k = if e.id.is_some() { 1.0 } else { 0.5 } * (-e.pos.distance_to(my) / gun).exp();
                        (s + e.pos * k, w + k)
                    });
                    if w > 0.0 { sum / w } else { ec }
                });
                let ask = spot::Ask { vis, entries: &entries, clearance, flank: spot::flank_dir(my, &allies, Some(ec), spawn_fwd), danger, here: my, seed };
                let before = st.station;
                let mask = ask.run(st, &mut spot_d)?;
                claimed.extend((0..entries.len()).filter(|&i| mask & (1 << i) != 0).filter_map(|i| entries[i].id).filter(|&id| claim_ok(id)));
                let run = spot::run_out(&lit, st.station);
                let to = st.station + run;
                let to = if run != Vector2::ZERO && nav_ok(to) { to } else { st.station };
                let out = st.station - danger;
                let heading = if out.length() > 1.0 { out.x.atan2(out.y) } else { me.heading() };
                Some((to, heading, !before.is_finite() || before.distance_to(st.station) > SPOT_MOVED_M))
            };
            let torp_speed = bot.torp.map_or(1.0, |t| t.speed.max(1.0));
            let mut lane = |st: Vector2, t: &ShipState| -> bool {
                let Some(m) = &map else { return false };
                let to = t.p2() + Vector2::new(t.vel.x, t.vel.z) * (st.distance_to(t.p2()) / torp_speed);
                let short = to - (to - st).normalized_or_zero() * TORP_LANE_SPARE_M;
                m.is_navigable_impl(st.x, st.y, clearance) && !m.raycast_internal(st, short, torpedo::SHELF_M).hit
            };
            let (plan, assign, reason) = hive::resolve(&m, en, &p.committed, now, &mut ev, &mut |a, b| shot(a, b), &mut scan, &mut spot_fn, &mut lane);
            drop(spot_fn);
            if let Some(k) = assign.run_decline {
                self.tel.count(k);
            }
            if let Some(k) = assign.source {
                self.tel.count(k);
            }
            if let Some(k) = assign.moved_fail {
                self.tel.count(match k {
                    "kept" => "moved_kept", "posture" => "moved_posture", "blocked" => "moved_blocked", "hidden_lost" => "moved_hidden_lost",
                    "unscored" => "moved_unscored", "negative" => "moved_negative", "weaker" => "moved_weaker", "dark_changed" => "moved_dark_changed",
                    "lost_shot" => "moved_lost_shot", "off_cone" => "moved_off_cone", "kite" => "moved_kite", "went_dark" => "moved_went_dark",
                    _ => "moved_unshot",
                });
            }
            if m.me.class == HullClass::Bb {
                let d = &m.danger;
                let my = m.me.p2();
                let near = |q: Vector2| en.tracks().map(|t| &t.ship).filter(|e| e.threatens()).map(|e| e.p2().distance_to(q)).fold(f32::INFINITY, f32::min);
                let toward = |st: Vector2| near(st) < near(my) - 1000.0;
                let would_hold = d.lost_threat > hive::REENGAGE_THREAT || d.ttw.is_some_and(|w| d.lost_ttd < w * hive::STAY_MARGIN);
                let hid = d.lost_threat - d.threat > 0.1;
                let mut c: Vec<&'static str> = vec!["bb_pass"];
                if hid {
                    c.push("bb_lost_hidden");
                }
                if engagement_range(m.me, d.threat) < engagement_range(m.me, d.lost_threat) - 1000.0 {
                    c.push("bb_engr_short_lost");
                }
                let was_dis = m.plan.is_some_and(|p| p.posture == Posture::Disengage);
                if let Some(p) = plan {
                    if was_dis && p.posture != Posture::Disengage {
                        c.push(if !m.me.seen { "bb_dis_exit_dark" } else { "bb_dis_exit_calm" });
                        if would_hold {
                            c.push(if !m.me.seen { "bb_dis_exit_dark_would_hold" } else { "bb_dis_exit_calm_would_hold" });
                        }
                        if toward(p.station) {
                            c.push("bb_dis_exit_toward");
                            if would_hold {
                                c.push("bb_dis_exit_toward_would_hold");
                            }
                        }
                    }
                    if reason.is_some() && p.posture == Posture::Engage {
                        c.push("bb_engage_replan");
                        if toward(p.station) {
                            c.push("bb_engage_toward");
                            if hid {
                                c.push("bb_engage_toward_lost");
                            }
                            if en.tracks().any(|t| busy.contains(&t.ship.id) && t.pos().distance_to(my) <= t.ship.gun_range) {
                                c.push("bb_engage_toward_busy");
                            }
                        }
                    }
                }
                for k in c {
                    self.tel.count(k);
                }
            }
            for (k, on) in [("spot_pass", m.spot_dd), ("spot_held", spot_d.held), ("spot_snapped", spot_d.snapped), ("spot_plus", spot_d.plus), ("spot_fresh", spot_d.fresh)] {
                if on {
                    self.tel.count(k);
                }
            }
            if assign.spot.on() {
                self.tel.count("spot_station");
            }

            if scan_trace() {
                godot_print!("pass5 t={:.0} {} id={} my=({:.0},{:.0}) fc={:?} cover={} pkite={} st={:?} kite={:?} src={} holds={} tgt={:?} reason={:?} posture={:?} spot={:?} seen={}", now, self.bots[i].name,
                    m.me.id, m.me.pos.x, m.me.pos.z, m.flank.as_ref().and_then(|f| f.centre).map(|c| (c.x as i32, c.y as i32)),
                    plan.is_some_and(|p| p.cover), plan.is_some_and(|p| p.kite), plan.map(|p| (p.station.x as i32, p.station.y as i32)), kite_axis.map(|a| a.to_degrees() as i32),
                    n_src, n_holds, assign.target, reason, plan.map(|p| p.posture), spot_on, m.me.seen);
                if let (Some(p), Some(vis)) = (plan.filter(|p| p.posture == Posture::Disengage || p.dark), vis.as_deref()) {
                    let my = m.me.p2();
                    let mk = vis.cell_of(my);
                    let near: Vec<String> = en.tracks().map(|t| &t.ship).filter(|e| e.p2().distance_to(my) <= m.me.conceal.max(m.me.gun_range))
                        .map(|e| format!("{}:{:.0}{}{}", e.id, e.p2().distance_to(my), if e.seen { "s" } else { "u" },
                            if mk.zip(vis.cell_of(e.p2())).is_some_and(|(a, b)| vis.visible_idx(b, a)) { "L" } else { "-" })).collect();
                    let away: Vector2 = en.live().filter(|e| e.p2().distance_to(my) < e.gun_range * 1.05)
                        .map(|e| (my - e.p2()).normalized()).sum();
                    let sd = p.station - my;
                    godot_print!("dis5 t={:.0} {} reason={:?} posture={:?} pinned={} seen={} conceal={:.0} gun={:.0} cover={} kite={} dark={} st_r={:.0} st_off_away={:.0} my_seen_conceal={} my_seen_bloom={} threat={:.2} ttd={:.0} ttw={:?} near=[{}]",
                        now, self.bots[i].name, reason, p.posture, m.pinned, m.me.seen, m.me.conceal, m.me.gun_range, p.cover, p.kite, p.dark, sd.length(),
                        if away.length() > 1e-3 && sd.length() > 1.0 { hive::wrap(sd.x.atan2(sd.y) - away.x.atan2(away.y)).to_degrees() } else { f32::NAN },
                        mk.is_some_and(|k| field.seen_at(&vis, k, m.me.conceal)), mk.is_some_and(|k| field.seen_at(&vis, k, m.me.conceal.max(m.me.gun_range))),
                        m.danger.threat, m.danger.ttd, m.danger.ttw.map(|w| w as i32), near.join(" "));
                }
            }
            drop(scan);
            drop(vis);
            for w in scan_tel {
                self.tel.count(w);
            }
            scan_sum += (scan_t[0] + scan_t[1] + scan_t[2]) as u32;
            self.scan_us[0] += scan_t[0];
            self.scan_us[1] += scan_t[1];
            self.scan_us[3] += scan_t[2];
            scan_t = [0; 3];
            drop(map);
            drop(nav);
            if def_cone.is_some() {
                self.bots[i].def_cone = def_cone;
            }
            let cb = &mut self.bots[i].cover_blocked;
            cb.retain(|b| now < b.1);
            cb.extend(refuted.iter().chain(&assign.cover.block).map(|&q| (q, now + COVER_BLOCK_TTL_S)));
            let hp = me.hp_frac;
            for _ in 0..no_table {
                self.tel.count("target_no_table");
            }
            if assign.dark_latch {
                self.tel.count("dark_latch");
            }
            if plan.is_some_and(|p| p.posture == Posture::Engage && assign.target.is_some() && !p.shot) {
                self.tel.count("engage_no_shot");
            }
            if let Some(r) = reason {
                self.tel.release(r);
                if let (Some(o), Some(n)) = (old, plan) {
                    self.tel.shift(r, o.station.distance_to(n.station), o.anchor.distance_to(n.anchor), o.station.distance_to(me.p2()));
                }
            }
            let sight = me.conceal * snapshot::SPOT_SAFE;
            let sight_walls: Vec<(Vector2, f32, f32)> = if plan.is_some_and(|p| stealthy(p, &me)) {
                self.tel.count("stealth_route");
                en.tracks().filter(|t| t.know != enemies::Know::Never).map(|t| (t.ship.p2(), sight.max(t.ship.sensor_reach()), t.ship.sensor_reach())).collect()
            } else { Vec::new() };
            let hive = self.teams.get_mut(&team).unwrap();
            for id in claimed {
                hive.spot_claims.insert(id, (me.id, now));
            }
            let bot = &mut self.bots[i];
            if let Some(r) = reason {
                bot.last_release = Some((r, now));
            }
            bot.hp_at_pass = hp;
            bot.assign = assign;
            bot.rings = rings.iter().copied().filter(|r| r.1 > 0.0).collect();
            if let Some(st) = plan.map(|p| p.station) {
                let short = |at: Vector2, r: f32| r.min(at.distance_to(st) - WALL_SHORT_M).max(0.0);
                let mut walls: Vec<(Vector2, f32, f32)> = rings.iter().map(|&(at, r)| (at, short(at, r), 0.0)).filter(|w| w.1 > 0.0).collect();
                walls.extend(sight_walls.iter().map(|&(at, r, f)| (at, short(at, r), f)).filter(|w| w.1 > 0.0));
                if walls.len() != bot.walls.len() || walls.iter().zip(&bot.walls).any(|(a, b)| a.0.distance_to(b.0) > WALL_MOVE_M || (a.1 - b.1).abs() > WALL_MOVE_M) {
                    bot.walls = walls;
                    bot.walls_new = true;
                }
            }
            if let Some(mut p) = plan {
                if reason.is_some() {
                    bot.serial += 1;
                    if !p.shot {
                        let tv = std::time::Instant::now();
                        p.station = self.valid_station(i, me.p2(), p.station);
                        valid_sum += us(tv);
                    }
                }
                p.serial = self.bots[i].serial;
                self.bots[i].plan = Some(p);
            }
            p.committed.push(Committed { target: assign.target, clear: assign.clear });
            replans += reason.is_some() as u32;
        }
        let rest = us(t_pass);
        self.ph[7] += scan_sum;
        self.ph[14] += valid_sum;
        self.ph[6] += rest.saturating_sub(scan_sum + valid_sum);
        if p.next < p.order.len() {
            self.tel.count("hive_pass_resumed");
            self.teams.get_mut(&team).unwrap().pass = Some(p);
            return;
        }
    }

    /// Spotter planes, ascending aptitude; team-aware bots skip contacts an earlier plane took. Value: our fire on it
    /// plus, by team weight, the fire it unlocks for allies.
    fn plane_spotters(&mut self, team: i32, spot: &HashMap<i64, SpotNeed>, now: f64) {
        let mut order: Vec<usize> = (0..self.bots.len())
            .filter(|&i| self.bots[i].team == team && self.bots[i].spot_reach > 0.0)
            .collect();
        order.sort_by_key(|&i| (self.bots[i].apt.level, self.bots[i].ship_id));
        let mut claimed: Vec<i64> = Vec::new();
        for i in order {
            let b = &self.bots[i];
            let Some(me) = self.snap.get(b.ship_id).filter(|s| s.alive) else { continue };
            let en = &self.teams[&team].enemies;
            let tw = b.apt.team_weight();
            let my = me.p2();
            let mut best: Option<(i64, Vector2, f32)> = None;
            for t in en.tracks().filter(|t| t.know != enemies::Know::Never) {
                let (id, e) = (t.ship.id, &t.ship);
                let current = b.spot_target == Some(id);
                if (t.seen() && !current) || (!t.seen() && now - t.last_seen > SPOT_MAX_AGE_S)
                    || (tw > 0.0 && claimed.contains(&id)) {
                    continue;
                }
                let Some(p) = en.pos_at(id, now, if current { 0.0 } else { b.apt.view_delay_s() }) else { continue };
                let d = p.distance_to(my);
                if d > b.spot_reach + SPOT_DETECT_USE * e.air_radius {
                    continue;
                }
                let hp = (e.hp_frac * e.hp_max).max(1.0);
                let k = *self.calib_out.get(&format!("{:?}>{:?}", me.class, e.class)).unwrap_or(&1.0);
                let own = if d <= me.gun_range {
                    fire_of(&self.curves, me, e, b.gun.pairs.get(&id).map(|q| &q.keys)).map_or(0.0, |f| f.mean_at(d) * k / hp)
                } else { 0.0 };
                let others: f32 = spot.get(&id).map_or(0.0, |n| n.fire.iter().filter(|f| f.0 != me.id).map(|f| f.1).sum());
                let v = (own + tw * others) * if current { 1.0 + SPOT_KEEP_SHARE } else { 1.0 };
                if v > 0.0 && best.is_none_or(|(_, _, bv)| v > bv) {
                    best = Some((id, p, v));
                }
            }
            if let Some((id, _, _)) = best {
                claimed.push(id);
                if self.bots[i].spot_target != Some(id) {
                    self.tel.count("spot_task");
                }
            }
            let reach = self.bots[i].spot_reach;
            let b = &mut self.bots[i];
            b.spot_target = best.map(|x| x.0);
            b.spot_point = best.map(|(_, p, _)| {
                let off = p - my;
                my + off * (reach / off.length().max(1.0)).min(1.0)
            });
        }
    }

    fn spot_cmd(&mut self, i: usize) {
        let b = &mut self.bots[i];
        let up = b.inputs.spot_active;
        b.cmd.spot = b.spot_point.filter(|_| up || b.inputs.spot_ready);
        if b.cmd.spot.is_some() && !up {
            self.tel.count("spot_launch");
        }
    }

    /// The torpedo rule (SHIPS_BOT5_TORP_PICK) over seen enemies and fresh last-known ones.
    fn torp_target(&mut self, i: usize, me: &ShipState, spec: &TorpSpec, now: f64) {
        let pick = *self.torp_pick.get_or_insert_with(|| torp_pick::by_name(&std::env::var("SHIPS_BOT5_TORP_PICK").unwrap_or_default()));
        let Some(h) = self.teams.get(&me.team) else { return };
        let b = &self.bots[i];
        let lkp_age = b.apt.lkp_target_max_age();
        let (my, island) = (me.p2(), self.island.as_ref());
        let clear = |p: Vector2| b.shot_gun.as_ref().is_some_and(|g| self.shots.clear(g, my, p) || island.zip(b.flight).is_some_and(|(i, f)| i.shot(&f, my, p)));
        let cands: Vec<torp_pick::Cand> = h.enemies.tracks().filter_map(|t| {
            let e = &t.ship;
            let (pos, heading, lkp) = if e.seen {
                (e.p2(), e.heading(), false)
            } else {
                if t.know == enemies::Know::Never || now - t.last_seen > lkp_age {
                    return None;
                }
                let v = t.seen_vel();
                (t.reckoned(now), if v.length() > 1.0 { v.x.atan2(v.y) } else { e.heading() }, true)
            };
            Some(torp_pick::Cand { id: e.id, pos, heading, length: e.length, class: e.class, lkp, gun_target: b.assign.target == Some(e.id),
                clear: clear(pos) })
        }).collect();
        let allies: Vec<Vector2> = self.snap.allies_of(me.team).filter(|a| a.alive).map(|a| a.p2()).collect();
        let ctx = torp_pick::Ctx { my, gun_range: me.gun_range, torp_range: spec.range, torp_boat: me.torp_boat(), detected: me.seen,
            own_spawn: h.enemies.own_spawn, enemy_spawn: h.enemies.enemy_spawn,
            team_avg: (!allies.is_empty()).then(|| allies.iter().copied().sum::<Vector2>() / allies.len() as f32) };
        let target = pick(&ctx, &cands);
        self.bots[i].torp_target = target;
    }

    fn torps(&mut self, i: usize, now: f64) {
        let frame = self.frame;
        let Some(spec) = self.bots[i].torp else { return };
        let Some(me) = self.snap.get(self.bots[i].ship_id).copied().filter(|s| s.alive) else {
            self.bots[i].cmd.torp_aim = None;
            return;
        };
        if frame % TORP_EVERY == i as i64 % TORP_EVERY {
            self.torp_target(i, &me, &spec, now);
        }
        let b = &mut self.bots[i];
        b.cmd.torp_fire = false;
        let inp = b.inputs;
        if inp.torp_ready == 0 {
            b.torp_aim = None;
            b.torp_idx = 0;
            b.torp_gate = "torp_reloading";
            b.cmd.torp_aim = None;
            return;
        }
        if inp.torp_ready == inp.torp_live && now - b.torp_last_fire > TORP_FRESH_SALVO_S {
            b.torp_idx = 0;
        }
        if b.torp_aim.is_none() || frame % TORP_EVERY == i as i64 % TORP_EVERY {
            let Some(map) = self.map.clone() else { return };
            let map = map.bind();
            self.allies.clear();
            self.allies.extend(self.snap.allies_of(me.team).copied());
            let b = &mut self.bots[i];
            let from = inp.launch_from;
            let target = b.torp_target;
            let gate = TORP_MIN_CHANCE[b.apt.level.clamp(0, 3) as usize];
            let mut best: Option<TorpAim> = None;
            let mut why = if target.is_some() { "torp_target_dark" } else { "torp_no_target" };
            let live = |id: i64| self.teams.get(&me.team).and_then(|h| h.enemies.live_ship(id));
            if let Some(t) = target.and_then(live).filter(|t| t.p2().distance_to(from) <= spec.range) {
                why = "torp_no_track";
                if let Some(tr) = self.tracks.get(t.id) {
                    match torpedo::solve(&spec, inp.torp_ready, from, t, tr, &self.allies, me.id, &map) {
                        Ok(a) => best = Some(a),
                        Err(e) => why = e,
                    }
                }
            } else if target.and_then(live).is_some() {
                why = "torp_out_of_range";
            }
            if best.map(|a| a.target) != b.torp_aim.map(|a| a.target) {
                b.torp_idx = 0;
            }
            b.torp_aim = best;
            b.torp_gate = match best {
                Some(a) if a.chance >= gate => "torp_fire",
                Some(_) => "torp_low_chance",
                None => why,
            };
            self.tel.count(b.torp_gate);
        }
        let b = &mut self.bots[i];
        b.cmd.torp_aim = b.torp_aim.map(|a| a.point(b.torp_idx));
        b.cmd.torp_fire = b.torp_aim.is_some() && b.torp_gate == "torp_fire";
    }

    fn stance(&mut self, i: usize, now: f64) {
        let me = self.snap.get(self.bots[i].ship_id).copied();
        let hp = me.filter(|s| s.alive).map_or(0.0, |s| s.hp_frac * s.hp_max);
        if let Some((k, parts, until, hp0)) = self.bots[i].probe.take() {
            if now < until && hp > 0.0 {
                self.bots[i].probe = Some((k, parts, until, hp0));
            } else {
                self.tel.stance_calib(k, &parts, hp0 - hp);
            }
        }
        let (st, vetoed) = self.stance_for(i, now);
        if let (Some((parts, w, astern)), None, Some(me)) = (st.probe, &self.bots[i].probe, me.filter(|_| hp > 0.0)) {
            let key = format!("{:?}|{}", me.class, if astern { "astern" } else { "turn" });
            self.bots[i].probe = Some((key, parts, now + w as f64, hp));
        }
        if let Some(astern) = vetoed {
            self.bots[i].veto_at = now;
            self.tel.count(if astern { "stance_veto_astern" } else { "stance_veto_turn" });
            if let Some(w) = st.why_astern {
                self.tel.count(w);
            }
        }
        if st.active {
            self.tel.count(st.why);
            if st.holding && st.astern && !st.land {
                self.tel.count("stance_hold_astern");
            }
        }
        self.set_stance(i, st);
    }

    /// v4's threat on bot i: each enemy whose shells land on us while we are seen (firing), at our aspect to it, now or
    /// FORECAST_S ahead, times the share of its aim we draw against lit allies in its range (nearer pulls harder).
    fn danger(&self, i: usize, team: i32, spot: &HashMap<i64, SpotNeed>, holds: &HashMap<i64, Hold>,
            focus: &HashMap<i64, Option<f32>>, now: f64) -> (Danger, Vec<&'static str>) {
        let b = &self.bots[i];
        let (Some(me), Some(vis)) = (self.snap.get(b.ship_id), &self.vis) else { return Default::default() };
        let vis = vis.bind();
        let Some(k) = vis.cell_of(me.p2()) else { return Default::default() };
        let (field, en) = (&self.teams[&team].field, &self.teams[&team].enemies);
        let my = me.p2();
        let hp = (me.hp_frac * me.hp_max).max(1.0);
        let k_in = *self.calib_in.get(&class_key(me.class)).unwrap_or(&1.0);
        let horizon = -(1.0 - hive::DISENGAGE_THREAT).ln() * DISENGAGE_TTD_SHARE * self.time_left.max(0.0);
        // Disengage reads the threat we would draw firing from here: only hidden cover lets it end.
        let bloom = if b.plan.is_some_and(|p| p.dark && p.posture != Posture::Disengage) { me.conceal } else { me.conceal.max(me.gun_range) };
        let seen = field.seen_at(&vis, k, bloom);
        let mut tel = Vec::new();
        let now_t = threats_of(field, b, en, &self.curves, &self.matrices, &mut tel, false);
        let ahead_t = threats_of(field, b, en, &self.curves, &self.matrices, &mut tel, true);
        let lands = |t: &Threat| t.row.is_none_or(|r| r[k / 64].load(std::sync::atomic::Ordering::Relaxed) >> (k % 64) & 1 != 0);
        let aim = |at: Vector2, range: f32| aim_share(&self.snap, team, me, at, range);
        // v4 _threat_from, plus: an unseen identified ship counts where we would outbid its focus.
        let drawn = |t: &Threat| focus.get(&t.fire.ship.id)
            .is_some_and(|v| v.is_none_or(|v| t.fire.mean_at(t.at.distance_to(my).max(t.fire.ship.conceal)) > v));
        let share = |t: &Threat| {
            let e = t.fire.ship;
            let (w, floor) = if t.seen || t.presumed { (t.weight, 0.0) }
                else if b.reads.on_us(e.id, now, e.reload as f64 * ON_US_RELOADS) || drawn(t) { (t.weight, e.conceal) } else { (0.0, 0.0) };
            let d = t.at.distance_to(my).max(floor);
            if w <= 0.0 || !seen || d > t.range || !lands(t) {
                return 0.0;
            }
            let aspect = stance::wrap(stance::bearing(my, t.at) - me.heading()).abs().to_degrees();
            w * t.fire.at(d, aspect) * k_in / hp / 60.0 * aim(t.at, t.range)
        };
        let rate: f32 = now_t.iter().zip(&ahead_t).map(|(a, f)| share(a).max(share(f))).sum();
        let threat = 1.0 - (-horizon * rate).exp();
        let share_lost = |t: &Threat| {
            if t.seen || t.presumed {
                return share(t);
            }
            let d = t.at.distance_to(my).max(t.fire.ship.conceal);
            if !seen || d > t.range || !lands(t) {
                return 0.0;
            }
            let aspect = stance::wrap(stance::bearing(my, t.at) - me.heading()).abs().to_degrees();
            t.weight * t.fire.at(d, aspect) * k_in / hp / 60.0 * aim(t.at, t.range)
        };
        let lost_rate: f32 = now_t.iter().zip(&ahead_t).map(|(a, f)| share_lost(a).max(share_lost(f))).sum();
        let ttd = if rate > 0.0 { 1.0 / rate } else { f32::INFINITY };
        let kill = |t: &ShipState, d: f32| fire_of(&self.curves, me, t, b.gun.pairs.get(&t.id).map(|q| &q.keys)).map(|f| {
            f.mean_at(d) * *self.calib_out.get(&format!("{:?}>{:?}", me.class, t.class)).unwrap_or(&1.0) / (t.hp_frac * t.hp_max).max(1.0) / 60.0
        });
        let tgt = b.assign.target.and_then(|id| en.ship(id));
        // Every enemy in ttd, killed one after another: the nearest close, then each kill time in turn.
        let mut shooters: Vec<i64> = now_t.iter().zip(&ahead_t).filter(|(a, f)| share(a) > 0.0 || share(f) > 0.0).map(|(a, _)| a.fire.ship.id).collect();
        shooters.sort_unstable();
        shooters.dedup();
        let mut close = f32::INFINITY;
        let mut kills = 0.0f32;
        for t in shooters.iter().filter_map(|id| en.ship(*id)) {
            let Some(want) = holds.get(&t.id).map(|h| h.trade.range) else { tel.push("ttw_shooter_no_hold"); continue };
            let Some(r) = kill(t, want).filter(|&r| r > 0.0) else { tel.push("ttw_shooter_no_kill"); continue };
            close = close.min((my.distance_to(t.p2()) - me.gun_range.max(want)).max(0.0));
            kills += 1.0 / r;
        }
        let ttw = (kills > 0.0).then(|| close / me.max_speed.max(1.0) + kills);
        // v4 torpedo_rate on top of the guns, from where we sit; tubes only on the target they would be launched at.
        let ttw_hold = tgt.and_then(|t| {
            let d = my.distance_to(t.p2());
            let gun = if d <= me.gun_range { kill(t, d).unwrap_or(0.0) } else { 0.0 };
            let torp = b.torp.filter(|s| d <= s.range * TORP_REACH && b.torp_target == Some(t.id)).map_or(0.0, |s| {
                let chance = b.torp_aim.filter(|a| a.target == t.id).map_or(TORP_MIN_CHANCE[b.apt.level.clamp(0, 3) as usize], |a| a.chance);
                let salvo = (b.inputs.torp_live * s.tubes) as f32 * s.damage * chance;
                if salvo <= 0.0 {
                    return 0.0;
                }
                let wait = if b.inputs.torp_ready > 0 { 0.0 } else { s.reload };
                1.0 / (wait + d / s.speed.max(1.0) + s.reload * ((t.hp_frac * t.hp_max).max(1.0) / salvo - 1.0).max(0.0))
            });
            let r = gun + torp;
            (r > 0.0).then(|| 1.0 / r)
        });
        let target_lit_by_other = tgt.and_then(|t| spot.get(&t.id)).is_some_and(|n| n.lit_by.iter().any(|&l| l != me.id));
        let d = Danger { threat, ttd, ttw, ttw_hold, target_lit_by_other, cover_first: false, spotting: false,
            safe_x: -(1.0 - hive::REENGAGE_THREAT).ln() / horizon.max(1.0) * 60.0,
            lost_threat: 1.0 - (-horizon * lost_rate).exp(), lost_ttd: if lost_rate > 0.0 { 1.0 / lost_rate } else { f32::INFINITY } };
        let alone_spotting = tgt.and_then(|t| spot.get(&t.id)).is_some_and(|n| !n.lit_by.is_empty() && n.lit_by.iter().all(|&l| l == me.id));
        let out_traded = now_t.iter().any(|t| {
            let dist = t.at.distance_to(my);
            seen && dist <= t.range && lands(t) && kill(t.fire.ship, dist)
                .is_some_and(|ours| t.fire.mean_at(dist) * k_in / hp / 60.0 > ours)
        });
        let losing = threat >= hive::REENGAGE_THREAT && !d.winning(hive::STAY_MARGIN, self.aggression(i));
        let mut tel = Vec::new();
        if !alone_spotting && losing {
            tel.push("cover_first_losing");
        }
        if !alone_spotting && out_traded {
            tel.push("cover_first_out_traded");
        }
        (Danger { cover_first: !alone_spotting && (losing || out_traded), spotting: alone_spotting, ..d }, tel)
    }

    /// Heading and gear for bot i: damage in minus out by hull heading, within the progress cone; stance alone
    /// decides whether a station behind is reached by turning or backing. Some(gear) when the veto was priced.
    fn stance_for(&self, i: usize, now: f64) -> (Stance, Option<bool>) {
        use std::f32::consts::{FRAC_PI_2, PI};
        let b = &self.bots[i];
        let me = self.snap.get(b.ship_id).copied().filter(|s| s.alive);
        let (Some(me), Some(p), Some(vis), Some(h)) = (me, b.plan, &self.vis, self.teams.get(&b.team)) else {
            return (Stance::default(), None);
        };
        let vis = vis.bind();
        let my = me.p2();
        let mut tel = Vec::new();
        let threats = threats_of(&h.field, b, &h.enemies, &self.curves, &self.matrices, &mut tel, false);
        let tgt = b.assign.target.and_then(|id| h.enemies.live_ship(id))
            .filter(|t| !p.dark && t.p2().distance_to(my) <= me.gun_range);
        let bloom = if tgt.is_some() { me.conceal.max(me.gun_range) } else { me.conceal };
        let mut rates = Rates::default();
        let mut shooters = Vec::new();
        if let Some(k) = vis.cell_of(my).filter(|&k| h.field.seen_at(&vis, k, bloom)) {
            let k_in = *self.calib_in.get(&class_key(me.class)).unwrap_or(&1.0);
            let w = b.style.style().risk * k_in / (me.hp_frac * me.hp_max).max(1.0);
            for t in &threats {
                let d = t.at.distance_to(my);
                let lands = t.row.is_none_or(|row| row[k / 64].load(std::sync::atomic::Ordering::Relaxed) >> (k % 64) & 1 != 0);
                if d <= t.range && lands {
                    rates.add_threat(stance::bearing(my, t.at), |a| t.fire.at(d, a) * w * t.weight);
                }
                shooters.push(self.shooter(b, &me, t, &vis, now));
            }
        }
        if let Some(t) = tgt {
            if let Some(f) = fire_of(&self.curves, &me, t, b.gun.pairs.get(&t.id).map(|q| &q.keys)) {
                let k_out = *self.calib_out.get(&format!("{:?}>{:?}", me.class, t.class)).unwrap_or(&1.0);
                let v = Target { ship: t, at: t.p2(), fire: f }.value_at(my) * k_out / (t.hp_frac * t.hp_max).max(1.0);
                rates.add_target(stance::bearing(my, t.p2()), v, &b.mounts);
            }
        }
        rates.finish();
        if rates.idle() {
            return (Stance::default(), None);
        }
        let wp = b.nav.bind().get_current_waypoint_impl();
        let wp = Vector2::new(wp.x, wp.z);
        let to = if wp.distance_to(my) > 1.0 { wp } else { p.station };
        let route = b.kite.map_or_else(|| stance::bearing(my, to), |k| k.0);
        let half = if b.kite.is_some() { KITE_TOL } else { stance::CONE };
        let side_ref = tgt.map(|t| stance::bearing(my, t.p2()))
            .or_else(|| threats.iter().min_by(|a, b| a.at.distance_to(my).total_cmp(&b.at.distance_to(my))).map(|t| stance::bearing(my, t.at)));
        let (hdg, speed) = (me.heading(), me.speed());
        let omega = stance::swing_rate(&b.hull, speed);
        let lag = b.hull.rudder_response_time * 0.5;
        let prev = b.stance;
        let holding = p.station.distance_to(my) < p.hold_radius;
        let mut st = Stance { active: true, holding, gear_at: prev.gear_at, turn_loss: prev.turn_loss,
            ..Stance::default() };
        let mut vetoed = None;
        let trained = trained_beam(&b.gun_nodes, hdg);
        let best_ok = |c: f32, half: f32, keep: Option<f32>, ok: &dyn Fn(f32) -> bool|
            stance::best_in(&rates, c, half, hdg, omega, lag, keep, side_ref, trained, ok);
        let best = |c: f32, half: f32, keep: Option<f32>| best_ok(c, half, keep, &|_| true).0;
        let hull0 = Hull { pos: my, vel: Vector2::new(me.vel.x, me.vel.z), heading: hdg, yaw: me.yaw_rate, rudder: b.inputs.rudder,
            power: b.inputs.engine_power };
        let map = self.map.as_ref().map(|m| m.bind());
        let sdf = |q: Vector2| map.as_ref().map_or(f32::INFINITY, |m| m.get_distance_impl(q.x, q.y));
        let (clearance, sdf_here) = (b.nav.bind().get_ship_clearance(), sdf(my));
        let run_m = b.hull.turning_circle_radius;
        let near = sdf_here < run_m * 1.5 + clearance;
        let limit = land_limit(clearance, sdf_here);
        let clear = |x: f32| !near || stance::turn_clear(&b.hull, hull0, x, run_m, limit, &sdf);
        let behind = stance::wrap(route - hdg).abs() > FRAC_PI_2;
        let back_c = stance::wrap(route + PI);
        let esc = holding.then(|| self.hold_escapes(i, &me, &vis, h, &threats, &sdf, limit));
        let opens = |x: f32| esc.as_ref().and_then(|e| e.1).is_none_or(|a| stance::wrap(x - a).abs() <= FRAC_PI_2);
        let esc_ok = |x: f32| esc.as_ref().is_none_or(|(e, _)| {
            let k = stance::bin(x);
            e.ahead_cover[k] || e.ahead[k] && opens(x) || e.astern[k]
        });
        if let Some((e, _)) = &esc {
            let keep = prev.active.then_some(prev.heading);
            let free = best(hdg, PI, keep);
            if esc_ok(free) {
                st.heading = free;
                st.why = "stance_hold";
            } else if (0..stance::BINS).any(|k| esc_ok(stance::heading_of(k))) {
                st.heading = best_ok(hdg, PI, keep, &esc_ok).0;
                st.why = "stance_hold_escape";
            } else {
                st.heading = free;
                st.why = "stance_hold_no_escape";
            }
            let k = stance::bin(st.heading);
            let astern = !e.ahead[k] && e.astern[k];
            st.astern = if prev.active && prev.holding && !prev.land && now - prev.gear_at < stance::GEAR_HOLD_S { prev.astern } else { astern };
            if st.astern != (prev.active && prev.astern) {
                st.gear_at = now;
            }
        } else {
            st.astern = prev.active && prev.astern && !prev.land && behind;
            if behind && now - b.veto_at >= VETO_EVERY_S && (!prev.active || now - prev.gear_at >= stance::GEAR_HOLD_S) {
                let k_in = *self.calib_in.get(&class_key(me.class)).unwrap_or(&1.0);
                let k = |kind: &str| self.calib_stance.get(&format!("{:?}|{kind}", me.class)).copied().unwrap_or([k_in; stance::PARTS]);
                let dec = if std::env::var("SHIPS_BOT5_NEW_STANCE").is_ok_and(|v| v != "0") {
                    stance::turn_or_astern(&b.hull, hull0, &shooters, best(route, half, None), best(back_c, half, None),
                        p.station, me.hp_frac * me.hp_max, &k("turn"), &k("astern"))
                } else {
                    let (astern, loss) = stance::veto(&b.hull, hull0, &rates, best(route, half, None), b.style.style().risk);
                    stance::Decision { why: astern.then_some("astern_swing"), loss, way: 0.0, parts: [0.0; stance::PARTS], w: 0.0 }
                };
                let astern = dec.why.is_some();
                st.why_astern = dec.why;
                st.turn_loss = dec.loss;
                st.turn_way = dec.way;
                st.probe = dec.parts.iter().any(|&x| x > 0.0).then_some((dec.parts, dec.w, astern));
                if astern != st.astern || !prev.active {
                    st.gear_at = now;
                }
                st.astern = astern;
                vetoed = Some(astern);
            }
            if vetoed.is_none() {
                st.turn_way = prev.turn_way;
            }
            let keep = prev.active.then_some(prev.heading).filter(|_| prev.astern == st.astern);
            st.heading = best(if st.astern { back_c } else { route }, half, keep);
            let left = stance::wrap(st.heading - hdg);
            if behind && !st.astern && st.turn_way != 0.0 && left.abs() > stance::TURN_LEAD && left.signum() != st.turn_way {
                st.heading = stance::wrap(hdg + st.turn_way * stance::TURN_LEAD);
            }
            st.why = if st.astern { "stance_astern" } else if behind { "stance_turn" } else { "stance_ahead" };
        }
        let land_hold = prev.active && prev.land && now - prev.land_at < stance::GEAR_HOLD_S;
        if !st.astern && (land_hold || !clear(st.heading)) {
            let (c0, half0) = if holding { (hdg, PI) } else { (route, half) };
            let mut bad = vec![stance::bin(st.heading)];
            let mut found = None;
            for _ in 0..LAND_TRIES * usize::from(!land_hold) {
                let apart = |x: f32| bad.iter().all(|&k| bin_gap(k, stance::bin(x)) > LAND_GAP_BINS);
                let (x, c) = best_ok(c0, half0, None, &|x| esc_ok(x) && apart(x));
                if !c.is_finite() {
                    break;
                }
                if clear(x) {
                    found = Some(x);
                    break;
                }
                bad.push(stance::bin(x));
            }
            let f = Vector2::new(hdg.sin(), hdg.cos());
            let against = speed < LAND_SLOW * b.hull.max_speed && sdf(my + f * me.length.max(run_m * 0.5)) < limit;
            match found {
                Some(x) => {
                    st.heading = x;
                    st.why = "stance_land_reangle";
                }
                None if land_hold || against && stance::astern_clear(my, hdg, me.length, limit, &sdf) => {
                    st.astern = true;
                    st.land = true;
                    st.land_at = if prev.active && prev.land { prev.land_at } else { now };
                    if behind && !holding {
                        st.heading = best(back_c, half, None);
                    }
                    st.why = "stance_astern_land";
                }
                None => st.why = if against { "stance_boxed" } else { "stance_land_none" },
            }
        }
        drop(map);
        if stance_trace() {
            godot_print!("stance5 {} m={} t={:.0} {} ast={} near={} trained={:?} beam={:?} kite={} hdg={:.0} want={:.0} route={:.0} v={:.1} turn_loss={:.3} in={:.4} out={:.4}",
                b.name, b.mounts.len(), now, st.why, st.astern, near, trained, side_ref.map(|s| stance::wrap(s - hdg).signum()), b.kite.is_some(), hdg.to_degrees(), st.heading.to_degrees(), route.to_degrees(), speed, st.turn_loss,
                rates.inc[stance::bin(st.heading)], rates.out[stance::bin(st.heading)]);
        }
        (st, vetoed)
    }

    #[allow(clippy::too_many_arguments)]
    fn hold_escapes(&self, i: usize, me: &ShipState, vis: &VisibilityGrid, h: &TeamHive, threats: &[Threat], sdf: &dyn Fn(Vector2) -> f32,
            limit: f32) -> (stance::Escapes, Option<f32>) {
        let b = &self.bots[i];
        let my = me.p2();
        let away: Vector2 = threats.iter().filter(|t| t.at.distance_to(my) <= t.range).map(|t| (my - t.at).normalized_or_zero()).sum();
        let away = (away.length() > 1e-3).then(|| away.x.atan2(away.y));
        let covered = |q: Vector2| vis.cell_of(q).is_some_and(|k| !field::has(&h.field.shot, k) || !h.field.seen_at_all(vis, k, me.conceal));
        (stance::escapes(&b.hull, my, b.hull.turning_circle_radius, limit, sdf, &covered), away)
    }

    /// Enemy `t`'s fire on `me` for stance::damage, weighted by the share of its aim we draw (1 while its shells land
    /// on us): mains per salvo while it lands here, secondaries, a torpedo spread.
    /// v4 SkillDisengage._threat_axis: SkillStance._fire_axis while lit and a gun is on us or could be (each one's
    /// dps on us at range, 1 on us, else 1 in however many of our lit ships it reaches; nobody on us, only guns the
    /// land stops), else the target's bearing; unlit or no gun, axis_now's believed enemies within reach + AXIS_ADVANCE_M
    /// at BYSTANDER_WEIGHT times belief weight. None leaves the priority's bearing to the hive.
    fn threat_axis(&self, i: usize, team: i32, now: f64) -> Option<f32> {
        let b = &self.bots[i];
        let (Some(me), Some(vis), Some(h)) = (self.snap.get(b.ship_id), &self.vis, self.teams.get(&team)) else { return None };
        let vis = vis.bind();
        let my = me.p2();
        let ts = threats_of(&h.field, b, &h.enemies, &self.curves, &self.matrices, &mut Vec::new(), false);
        let dps = |t: &Threat, d: f32| t.fire.mean_at(d.min(t.range));
        let sum = |v: Vector2| (v.length_squared() > 1e-6).then(|| v.x.atan2(v.y));
        if me.seen {
            let on = |t: &Threat| b.reads.on_us(t.fire.ship.id, now, t.fire.ship.reload as f64 * ON_US_RELOADS);
            let tucked = !ts.iter().any(|t| on(t));
            let k = vis.cell_of(my);
            let lands = |t: &Threat| k.is_none_or(|k| t.row.is_none_or(|r| r[k / 64].load(std::sync::atomic::Ordering::Relaxed) >> (k % 64) & 1 != 0));
            let reach_n = |t: &Threat| 1 + self.snap.allies_of(team).filter(|a| a.id != me.id && a.seen && a.p2().distance_to(t.at) <= t.range).count();
            let mut v = Vector2::ZERO;
            let mut any = false;
            for t in &ts {
                let d = t.at.distance_to(my);
                let w = if on(t) { 1.0 } else if t.seen && d <= t.range && !(tucked && lands(t)) { 1.0 / reach_n(t) as f32 } else { continue };
                any = true;
                v += (t.at - my).normalized_or_zero() * w * dps(t, d);
            }
            if any {
                return sum(v).or_else(|| b.assign.target.and_then(|id| h.enemies.ship(id)).map(|t| stance::bearing(my, t.p2())))
                    .or(Some(me.heading()));
            }
        }
        let mut v = Vector2::ZERO;
        for t in &ts {
            let d = t.at.distance_to(my);
            if d > t.range + AXIS_ADVANCE_M || d < 1.0 {
                continue;
            }
            v += (t.at - my) / d * BYSTANDER_WEIGHT * t.weight * dps(t, d);
        }
        sum(v)
    }

    fn shooter<'a>(&self, b: &Bot, me: &ShipState, t: &'a Threat<'a>, vis: &'a VisibilityGrid, now: f64) -> stance::Shooter<'a> {
        let (e, my) = (t.fire.ship, me.p2());
        let d = t.at.distance_to(my);
        let on = b.reads.on_us(e.id, now, e.reload as f64 * ON_US_RELOADS);
        let w = if on { 1.0 } else { aim_share(&self.snap, b.team, me, t.at, t.range) };
        let reload = e.reload;
        let torp = (e.torp_range > 0.0 && d <= e.torp_range).then(|| {
            let lie = |deg: f32| trade::torp_salvo(e, &ShipState { guns_bear: deg, ..*me }, d) * w;
            (e.torp_bear_s + d / e.torp_speed.max(1.0), lie(0.0), lie(90.0))
        });
        stance::Shooter {
            at: t.at,
            on,
            alpha: Box::new(move |d, a| if d <= t.fire.gun_range() { (t.fire.at(d, a) - t.fire.sec_at(d)).max(0.0) * reload / 60.0 * w } else { 0.0 }),
            sec: Box::new(move |d| t.fire.sec_at(d) / 60.0 * w),
            lands: Box::new(move |p| d_ok(t, p) && vis.cell_of(p).is_some_and(|k| t.row.is_none_or(|r| r[k / 64].load(std::sync::atomic::Ordering::Relaxed) >> (k % 64) & 1 != 0))),
            next: b.reads.next_landing(e.id, now, e.reload),
            reload,
            torp,
        }
    }

    fn set_stance(&mut self, i: usize, st: Stance) {
        let b = &mut self.bots[i];
        b.stance = st;
        let (h, w, back, ahead) = helm(&st);
        b.nav.bind_mut().set_helm_impl(h, w, back, ahead);
    }

    fn valid_station(&self, i: usize, from: Vector2, p: Vector2) -> Vector2 {
        let Some(map) = &self.map else { return p };
        let nav = self.bots[i].nav.bind();
        let clearance = nav.get_ship_clearance();
        let turn = nav.params.turning_circle_radius;
        let m = map.bind();
        if m.is_navigable_impl(p.x, p.y, clearance) {
            return p;
        }
        m.safe_nav_point_internal(from, p, clearance, turn)
    }

    /// v4's kite, recomputed every tick relative to us: away from the guns on us, the threat held KITE_ANGLE off the
    /// stern on the quarter it already sits on; swung toward open water (a shot preferred) when land is ahead.
    fn kite_now(&mut self, i: usize, now: f64) {
        let b = &self.bots[i];
        let (Some(me), Some(true)) = (self.snap.get(b.ship_id).filter(|s| s.alive), b.plan.map(|p| p.kite)) else {
            let b = &mut self.bots[i];
            (b.kite, b.kite_side) = (None, 0.0);
            return;
        };
        let fired = now < b.fired_on_until;
        if b.kite.is_some() && (self.frame + i as i64) % KITE_EVERY != 0 && fired == b.kite_fired {
            return;
        }
        let my = me.p2();
        let (field, en) = (&self.teams[&b.team].field, &self.teams[&b.team].enemies);
        let near: Vec<&field::Source> = field.sources.iter().filter(|s| !s.ahead && !s.presumed)
            .filter(|s| en.ship(s.id).is_some_and(|e| s.at.distance_to(my) <= e.gun_range * 1.05)).collect();
        let away: Vector2 = near.iter().map(|s| (my - s.at).normalized_or_zero()).sum();
        if away.length() < 1e-3 {
            self.bots[i].kite = None;
            return;
        }
        let tb = stance::wrap(away.x.atan2(away.y) + std::f32::consts::PI);
        let side = if b.kite_side != 0.0 { b.kite_side } else {
            trained_beam(&b.gun_nodes, me.heading()).unwrap_or(if stance::wrap(tb - me.heading()) >= 0.0 { 1.0 } else { -1.0 })
        };
        let want = stance::wrap(tb - side * (std::f32::consts::PI - if fired { KITE_ANGLE_FIRED } else { KITE_ANGLE }));
        let reach = KITE_REACH_M.max(KITE_REACH_TURNS * me.turn_radius);
        let clearance = b.nav.bind().get_ship_clearance();
        let aim = b.assign.target.and_then(|t| en.ship(t)).map(|t| t.p2()).or_else(|| near.first().map(|s| s.at));
        let open = |p: Vector2| self.map.as_ref().is_some_and(|m| {
            let m = m.bind();
            (1..=KITE_SAMPLES).all(|k| { let q = my + (p - my) * (k as f32 / KITE_SAMPLES as f32); m.get_distance_impl(q.x, q.y) >= clearance })
        });
        let shot = |p: Vector2| match (&b.shot_gun, aim) { (Some(g), Some(a)) => self.shots.clear(g, p, a), _ => true };
        let n = (KITE_SWING_MAX / KITE_SWING).round() as i32;
        let legs: Vec<(f32, Vector2)> = (0..=n).flat_map(|k| [k, -k]).map(|k| stance::wrap(want + k as f32 * KITE_SWING))
            .map(|h| (h, my + Vector2::new(h.sin(), h.cos()) * reach)).filter(|&(_, p)| open(p)).take(KITE_LEGS).collect();
        let pick = legs.iter().copied().find(|&(_, p)| shot(p)).or_else(|| legs.first().copied());
        let b = &mut self.bots[i];
        b.kite_side = side;
        b.kite = pick;
        b.kite_fired = fired;
    }

    fn drive(&mut self, i: usize, dt: f32, now: f64) {
        self.kite_now(i, now);
        let frame = self.frame;
        let b = &mut self.bots[i];
        let Some(me) = self.snap.get(b.ship_id).copied().filter(|s| s.alive) else {
            b.cmd = Command::default();
            return;
        };
        let slot = i as i64;
        let mut nav = b.nav.bind_mut();
        if frame % NAV_STATE_EVERY == slot % NAV_STATE_EVERY {
            nav.clear_obstacles_impl();
            for (k, t) in self.torps_in.iter().enumerate() {
                let at = Vector2::new(t[1], t[2]);
                if t[0] as i32 != b.team && at.distance_to(me.p2()) <= TORP_TRACK_M
                    && torp_closes(me.p2(), Vector2::new(me.vel.x, me.vel.z), at, Vector2::new(t[3], t[4]), me.length + me.max_speed * TORP_SLACK_S) {
                    nav.register_obstacle_impl(TORP_ID - k as i32, at, Vector2::new(t[3], t[4]), TORP_RADIUS_M, 0.0);
                }
            }
            nav.set_state_impl(me.pos, me.vel, me.heading(), me.yaw_rate, b.inputs.rudder, me.speed(),
                b.inputs.engine_power, dt * NAV_STATE_EVERY as f32);
            nav.grounded = b.inputs.grounded;
            nav.set_health_fraction_impl(me.hp_frac);
            let away = b.plan.is_some_and(|p| p.station.distance_to(me.p2()) > p.hold_radius);
            let sign = nav.out_throttle.signum();
            if !away || nav.nav_state == NavState::Emergency {
                b.osc = (0, 0.0, f64::NEG_INFINITY, 0);
            } else if sign != 0 {
                let (last, since, flip, n) = b.osc;
                b.osc = if last == 0 || sign == last { (sign, since, flip, n) }
                    else if now - flip <= OSC_GAP_S { (sign, since, now, n + 1) }
                    else { (sign, now, now, 1) };
                if b.osc.3 >= 2 && b.osc.2 - b.osc.1 > OSC_S {
                    nav.nav_state = NavState::Emergency;
                    nav.emergency_initialized = false;
                    b.osc = (0, 0.0, f64::NEG_INFINITY, 0);
                    self.tel.count("osc_emergency");
                }
            }
        }
        if let Some(p) = b.plan {
            let goal = b.kite.map_or(p.station, |k| k.1);
            let to = if p.posture == Posture::Engage && std::env::var("SHIPS_BOT5_EASE").is_ok_and(|v| v != "0") {
                b.ease.step(goal, me.p2(), me.max_speed, nav.get_ship_clearance(), now, self.hpa.as_ref())
            } else {
                b.ease = Ease::default();
                goal
            };
            let jumped = b.pushed.is_none_or(|(s, at)| s != p.serial && at.distance_to(to) >= STATION_JUMP_M)
                && self.jump_pushes < JUMP_PUSHES_PER_FRAME;
            self.jump_pushes += jumped as u32;
            if jumped || frame % NAV_PUSH_EVERY == slot % NAV_PUSH_EVERY {
                let (h, w, back, ahead) = helm(&b.stance);
                if std::mem::take(&mut b.walls_new) {
                    nav.set_threat_circles_impl(&b.walls);
                }
                nav.navigate_to_impl(Vector3::new(to.x, 0.0, to.y), h, p.hold_radius, 0.2618, w, back, ahead);
                b.pushed = Some((p.serial, to));
            }
        }
        b.cmd.rudder = nav.out_rudder;
        b.cmd.throttle = nav.out_throttle;
        if b.smoke_fight.is_some() {
            b.cmd.throttle = b.cmd.throttle.clamp(-1, 1);
        }
        if b.stance.active && b.stance.holding && !nav.torpedo_override_active && b.cmd.throttle > 0 {
            b.cmd.throttle = b.cmd.throttle.min((stance::HOLD_POWER * 4.0) as i32);
        }
        if nav.torpedo_override_active {
            self.tel.count("torp_override_frames");
        } else if let Some(d) = b.dodge.active(now) {
            let h = Hull { pos: me.p2(), vel: Vector2::new(me.vel.x, me.vel.z), heading: me.heading(), yaw: me.yaw_rate,
                rudder: b.inputs.rudder, power: b.inputs.engine_power };
            let lie = if b.stance.active { b.stance.heading } else { b.kite.map_or(me.heading(), |k| k.0) };
            b.cmd.rudder = d.rudder(&h, &b.hull, lie, now);
            b.cmd.throttle = d.level;
            self.tel.count("dodge_frames");
        }
        if helm_trace() && (frame + slot) % 12 == 0 {
            let my = me.p2();
            let f = Vector2::new(me.heading().sin(), me.heading().cos());
            let sdf = |p: Vector2| self.map.as_ref().map_or(f32::NAN, |m| m.bind().get_distance_impl(p.x, p.y));
            let e = self.teams.get(&b.team).and_then(|h| h.enemies.live().min_by(|x, y| x.p2().distance_to(my).total_cmp(&y.p2().distance_to(my))));
            let asp = e.map_or(f32::NAN, |e| stance::wrap(stance::bearing(my, e.p2()) - me.heading()).abs().to_degrees());
            godot_print!("helm5 t={:.0} {}#{} cls={:?} post={:?} act={} hold={} ast={} why={} hdg={:.0} want={:.0} v={:.1} cmd={} nav={} ns={} gr={} sdf={:.0} bow={:.0} stern={:.0} st_d={:.0} hr={:.0} asp={:.0} ed={:.0} dodge={} torp={}",
                now, b.name, b.ship_id, me.class, b.plan.map(|p| p.posture), b.stance.active, b.stance.holding, b.stance.astern, b.stance.why,
                me.heading().to_degrees(), b.stance.heading.to_degrees(), me.speed(), b.cmd.throttle, nav.out_throttle, nav.get_nav_state(),
                b.inputs.grounded, sdf(my), sdf(my + f * (me.length * 0.5 + 30.0)), sdf(my - f * (me.length * 0.5 + 30.0)),
                b.plan.map_or(f32::NAN, |p| p.station.distance_to(my)), b.plan.map_or(f32::NAN, |p| p.hold_radius), asp,
                e.map_or(f32::NAN, |e| e.p2().distance_to(my)), b.dodge.active(now).map_or("-", |d| d.kind), nav.torpedo_override_active);
        }
        if now < b.fired_on_until && frame % 3 == 0 && std::env::var("SHIPS_BOT5_RUDDER_TRACE").is_ok() {
            godot_print!("rud5 {} t={:.1} land_in={:.1} cmd={:.2} rudder={:.2} yaw={:.2}deg/s hdg={:.1} thr={} dodge={} kite={}",
                b.name, now, b.fired_on_until - now, b.cmd.rudder, b.inputs.rudder, me.yaw_rate.to_degrees(), me.heading().to_degrees(),
                b.cmd.throttle, b.dodge.active(now).map_or("-", |d| d.kind), b.kite.is_some());
        }
    }

    /// Re-plans bot i's dodge when enemy shells it has not planned against are in the air near it.
    fn dodge(&mut self, i: usize, now: f64) {
        let Some(pm) = &self.pm else { return };
        let b = &mut self.bots[i];
        let Some(me) = self.snap.get(b.ship_id).copied().filter(|s| s.alive) else { return };
        let Some(en) = self.teams.get(&b.team).map(|h| &h.enemies) else { return };
        let shells = pm.bind().shells_near(me.p2(), dodge::QUERY_M, b.team);
        if let Some(t) = shells.iter().map(|(_, tr)| *tr).reduce(f32::max) {
            b.fired_on_until = b.fired_on_until.max(now + t as f64);
        }
        for (e, tr) in &shells {
            if let Some(src) = shell_source(en, e) {
                b.reads.note(src.id, now + *tr as f64, e.is_he);
            }
        }
        if let Some((e, _)) = shells.iter().max_by(|a, b| a.0.caliber.total_cmp(&b.0.caliber)) {
            let from = (-e.landing_vx).atan2(-e.landing_vz);
            self.tel.angling(&b.name, e.is_he, stance::wrap(from - me.heading()).abs().to_degrees());
        }
        let dodge::Check::Replan(shells) = b.dodge.check(shells, now) else { return };
        let nav = b.nav.bind();
        let route = b.plan.filter(|p| p.station.distance_to(me.p2()) >= p.hold_radius).map(|p| {
            let wp = nav.get_current_waypoint_impl();
            let wp = Vector2::new(wp.x, wp.z);
            stance::bearing(me.p2(), if wp.distance_to(me.p2()) > 1.0 { wp } else { p.station })
        });
        let map = self.map.as_ref().map(|m| m.bind());
        let aspect_w = if dodge_aspect() { shell_aspects(en, &self.curves, &b.threats, &shells) } else { Vec::new() };
        let size = Vector2::new(me.beam, me.length);
        let hull = Rect2::new(-size * 0.5, size);
        let c = dodge::Ctx {
            p: &b.hull,
            h0: Hull { pos: me.p2(), vel: Vector2::new(me.vel.x, me.vel.z), heading: me.heading(), yaw: me.yaw_rate,
                rudder: b.inputs.rudder, power: b.inputs.engine_power },
            hull,
            cit: if b.citadel.has_area() { b.citadel } else { Rect2::new(-size * Vector2::new(0.3, 0.25), size * Vector2::new(0.6, 0.5)) },
            top: me.top,
            lie_h: if b.stance.active { b.stance.heading } else { b.kite.map_or(me.heading(), |k| k.0) },
            lie_level: if b.stance.active && b.stance.astern { -1 } else { b.cmd.throttle },
            route,
            map: map.as_deref(),
            clearance: nav.get_ship_clearance(),
            aspect_w: &aspect_w,
        };
        let (pick, cost0, cost) = dodge::plan(&c, &shells);
        drop(nav);
        let until = now + shells.iter().map(|(_, tr)| *tr as f64).fold(0.0, f64::max);
        b.dodge.plan = pick.map(|(side, hold, level, kind)| dodge::Plan { side, turn_until: now + hold as f64, level, until, kind });
        self.tel.count(pick.map_or("dodge_lie", |p| p.3));
        for row in aspect_w.chunks_exact(dodge::ASPECTS) {
            self.tel.count(if row.iter().all(|&v| v == 1.0) { "dodge_shell_unmatched" } else { "dodge_shell_matched" });
        }
        if dodge_trace() {
            godot_print!("dodge5 {} t={:.1} n={} cost0={:.2} cost={:.2} {:?}", b.name, now, shells.len(), cost0, cost, b.dodge.plan);
        }
    }

    /// The assigned target, or while it cannot be shot (unseen, out of range, terrain), the nearest seen enemy in range
    /// with a clear shot from here, held ALT_HOLD_S.
    /// Unlit: torpedo boats and disengaging ships hold fire; cover-bound ships fire only where firing keeps them hidden.
    /// v4 _probe_concealment, from the team's picture instead of the spotter's identity: still lit after our bloom
    /// has run out, someone we cannot see has eyes on us.
    fn pinned(&self, i: usize, now: f64) -> bool {
        let Some(me) = self.snap.get(self.bots[i].ship_id).filter(|s| s.alive && s.seen) else { return false };
        if now - self.bots[i].fired_at > me.bloom_s as f64 {
            return true;
        }
        let (Some(vis), Some(h)) = (&self.vis, self.teams.get(&me.team)) else { return false };
        let vis = vis.bind();
        vis.cell_of(me.p2()).is_some_and(|k| h.field.sources.iter().filter(|s| !s.ahead && !s.presumed).any(|s| {
            let d = s.at.distance_to(me.p2());
            d <= s.force || d <= me.conceal && vis.visible_idx(s.cell, k)
        }))
    }

    /// First shot of an engagement while unlit: the moment we give ourselves away.
    fn open_fire(&mut self, i: usize, now: f64) {
        let b = &self.bots[i];
        let (Some(me), Some(p)) = (self.snap.get(b.ship_id).copied(), b.plan) else { return };
        if me.seen || now - b.fired_at <= me.bloom_s as f64 {
            return;
        }
        let holding = p.station.distance_to(me.p2()) < p.hold_radius;
        let (exposed, shielded) = match (&self.vis, self.teams.get(&b.team)) {
            (Some(vis), Some(h)) => {
                let vis = vis.bind();
                vis.cell_of(me.p2()).map_or((true, false), |k| (h.field.seen_at_all(&vis, k, me.conceal.max(me.gun_range)), h.field.shielded(&vis, k)))
            }
            _ => (true, false),
        };
        self.tel.count(if holding { "open_fire_unseen_station" } else { "open_fire_unseen_enroute" });
        self.bots[i].opened = Some((now, exposed, p.posture, holding));
        let b = &self.bots[i];
        if fire_trace() {
            let d = b.danger;
            godot_print!("fire5 t={:.0} {} class={:?} posture={:?} cover={} dark={} holding={} st_d={:.0} exposed={} shielded={} threat={:.2} ttd={:.0} ttw={:?} ttw_hold={:?} gate={}",
                now, b.name, me.class, p.posture, p.cover, p.dark, holding, p.station.distance_to(me.p2()), exposed, shielded,
                d.threat, d.ttd, d.ttw.map(|w| w as i32), d.ttw_hold.map(|w| w as i32), b.last_gate);
        }
    }

    fn opened_lit(&mut self, i: usize, now: f64) {
        let b = &self.bots[i];
        let (Some((at, exposed, posture, holding)), Some(me)) = (b.opened, self.snap.get(b.ship_id).copied()) else { return };
        if now - at > me.bloom_s as f64 {
            self.bots[i].opened = None;
            return;
        }
        if !me.seen {
            return;
        }
        self.bots[i].opened = None;
        self.tel.count(if exposed { "open_fire_lit_exposed" } else { "open_fire_lit_hidden" });
        if fire_trace() {
            godot_print!("lit5 t={:.0} {} class={:?} after={:.1} exposed={} posture={:?} holding={}", now, self.bots[i].name, me.class, now - at, exposed, posture, holding);
        }
    }

    fn guns_dark(&self, i: usize) -> bool {
        let b = &self.bots[i];
        let (Some(p), Some(me)) = (b.plan, self.snap.get(b.ship_id)) else { return false };
        if b.assign.dark_latch && !b.pinned && p.posture != Posture::Disengage {
            return true;
        }
        if me.seen {
            return false;
        }
        match p.posture {
            Posture::TorpRun | Posture::Disengage => true,
            Posture::Engage if p.cover => {
                let (Some(vis), Some(h)) = (&self.vis, self.teams.get(&b.team)) else { return false };
                let vis = vis.bind();
                vis.cell_of(me.p2()).is_none_or(|k| h.field.seen_at_all(&vis, k, me.conceal.max(me.gun_range)) && !h.field.shielded(&vis, k))
            }
            Posture::Engage => false,
        }
    }

    fn guns(&mut self, i: usize, now: f64, dt: f32, time_mult: f64) {
        let frame = self.frame;
        let b = &mut self.bots[i];
        let Some(me) = self.snap.get(b.ship_id).copied().filter(|s| s.alive) else { return };
        if b.serial != b.blocked_serial {
            b.blocked_serial = b.serial;
            b.blocked_s = 0.0;
        }
        b.blocked_s *= (-dt / BLOCKED_DECAY_S).exp();
        let Some(en) = self.teams.get(&me.team).map(|h| &h.enemies) else { return };
        let shootable = |t: &ShipState| t.seen && me.pos.distance_to(t.pos) <= me.gun_range;
        b.alt = b.alt.filter(|&(id, until)| now < until && en.live_ship(id).is_some_and(shootable));
        let primary = b.assign.target.and_then(|id| en.live_ship(id)).copied();
        if let Some((id, _)) = b.alt {
            let t = *en.live_ship(id).unwrap();
            let gate = self.fire_on(i, t, now, dt, time_mult);
            if gate == "arc_blocked" || gate == "out_of_range" {
                self.bots[i].alt = None;
            } else {
                *self.bots[i].gates.entry("alt_target").or_default() += 1;
                return;
            }
        }
        let gate = match primary {
            Some(t) => {
                let g = self.fire_on(i, t, now, dt, time_mult);
                let b = &self.bots[i];
                if g == "arc_blocked" && b.plan.is_some_and(|p| p.station.distance_to(me.p2()) < p.hold_radius) {
                    self.tel.count(if b.plan.is_some_and(|p| p.shot) { "blocked_at_station_shot" } else { "blocked_at_station_unchecked" });
                }
                g
            }
            None => {
                let b = &mut self.bots[i];
                b.gun.aim = None;
                b.cmd.fire = false;
                b.cmd.aim = b.plan.map(|p| Vector3::new(p.anchor.x, 0.0, p.anchor.y));
                b.last_gate = if b.assign.target.is_none() { "no_target" } else { "target_unseen" };
                *b.gates.entry(b.last_gate).or_default() += 1;
                b.last_gate
            }
        };
        let stuck = matches!(gate, "no_target" | "target_unseen" | "out_of_range" | "arc_blocked" | "no_solution");
        if !stuck || frame % AIM_EVERY != i as i64 % AIM_EVERY {
            return;
        }
        let b = &self.bots[i];
        let Some(g) = &b.shot_gun else { return };
        let my = me.p2();
        let en = &self.teams[&me.team].enemies;
        let alt = en.live().filter(|t| shootable(t) && Some(t.id) != b.assign.target && self.shots.clear(g, my, t.p2()))
            .min_by(|a, c| a.pos.distance_to(me.pos).total_cmp(&c.pos.distance_to(me.pos))).copied();
        if let Some(t) = alt {
            self.bots[i].alt = Some((t.id, now + ALT_HOLD_S));
            self.tel.count("alt_target");
            self.fire_on(i, t, now, dt, time_mult);
        }
    }

    /// Aims and fires on `t`; the gun gate it ended on.
    fn fire_on(&mut self, i: usize, t: ShipState, now: f64, dt: f32, time_mult: f64) -> &'static str {
        let frame = self.frame;
        let Some(store) = self.store.clone() else { return "no_store" };
        let b = &mut self.bots[i];
        let Some(me) = self.snap.get(b.ship_id).copied() else { return "no_ship" };
        let stale = b.gun.aim.is_none_or(|a| a.target != t.id);
        if stale || frame % AIM_EVERY == i as i64 % AIM_EVERY {
            let live = self.live.get(&t.id).cloned().unwrap_or_default();
            match b.gun.solve(&store, &me, &t, &live, now, time_mult, b.apt.reads_turns()) {
                Ok(a) => b.gun.aim = Some(a),
                Err(e) => {
                    b.gun.aim = None;
                    self.tel.count(e);
                    *b.gates.entry(e).or_default() += 1;
                    b.last_gate = e;
                }
            }
        }
        let Some(a) = b.gun.aim else {
            b.cmd.fire = false;
            b.cmd.aim = Some(t.pos);
            return if me.pos.distance_to(t.pos) > me.gun_range { "out_of_range" } else { "no_solution" };
        };
        b.cmd.aim = Some(a.world);
        b.cmd.ammo = a.ammo as i32;
        let in_range = me.pos.distance_to(t.pos) <= me.gun_range;
        let clear = if in_range {
            self.allies.clear();
            self.allies.extend(self.snap.allies_of(me.team).copied());
            b.gun.clearance(&me, a.world, now, time_mult, &self.allies, &self.map, &self.space)
        } else {
            Clear::Ok
        };
        let blocked = match clear {
            Clear::Ok => None,
            Clear::Terrain => Some("arc_blocked"),
            Clear::Friendly(_) => Some("friendly_in_path"),
        };
        if let Some(k) = blocked {
            if Some(t.id) == b.assign.target {
                b.blocked_s += dt;
            }
            self.tel.count(k);
        }
        let hold = in_range && blocked.is_none() && b.gun.sync_hold(now, b.inputs.ready_guns, b.inputs.max_lag_s);
        let dark = b.plan.is_some_and(|p| p.dark) && !b.pinned;
        b.cmd.fire = in_range && blocked.is_none() && !hold && !dark;
        b.last_gate = if !in_range { "out_of_range" } else if let Some(k) = blocked { k } else if hold { "sync_hold" } else if dark { "dark" } else { "fire" };
        *b.gates.entry(b.last_gate).or_default() += 1;
        b.last_gate
    }

    /// Defensive: lit by sight alone, and we die before we can sail dark (time_to_dark) by SMOKE_MARGIN.
    /// Offensive (SHIPS_BOT5_SMOKE_FIGHT): lit and losing the trade, but from inside the cloud we sink a target others
    /// keep lit before anyone can see in (smoke_window).
    fn smoke(&mut self, i: usize, me: &ShipState, now: f64) -> Option<SmokeUse> {
        let b = &self.bots[i];
        let inp = b.inputs;
        let my = me.p2();
        if !me.alive || !inp.smoke_ready || !me.seen || inp.pinged || !b.danger.ttd.is_finite() {
            return None;
        }
        let Some(en) = self.teams.get(&me.team).map(|h| &h.enemies) else { return None };
        let seen: Vec<&ShipState> = en.live().collect();
        if seen.iter().any(|e| e.p2().distance_to(my) < ASSURED_M) {
            self.tel.count("smoke_gate_assured");
            return None;
        }
        let ttd = b.danger.ttd;
        let dark = self.time_to_dark(b, me, &seen);
        let escape = ttd < dark * SMOKE_MARGIN;
        let mut fight = None;
        if *self.smoke_fight_on.get_or_insert_with(|| std::env::var("SHIPS_BOT5_SMOKE_FIGHT").is_ok_and(|v| v != "0")) {
            let tgt = b.assign.target.filter(|&id| en.live_ship(id).is_some());
            let why = match (tgt, b.danger.ttw_hold) {
                (None, _) => Some("smoke_fight_no_target"),
                (_, None) => Some("smoke_fight_no_kill"),
                _ if !b.danger.target_lit_by_other => Some("smoke_fight_sole_spotter"),
                (_, Some(w)) if !(escape || ttd < w) => None,
                (_, Some(w)) if w >= self.smoke_window(me, &seen, inp.smoke_hold_s, now) => Some("smoke_fight_window"),
                (Some(id), _) => {
                    fight = Some(id);
                    None
                }
            };
            if let Some(k) = why.filter(|_| escape || b.danger.ttw_hold.is_some_and(|w| ttd < w)) {
                self.tel.count(k);
            }
        }
        let kind = if let Some(id) = fight { SmokeUse::Fight(id) } else if escape { SmokeUse::Escape } else { return None };
        let last = inp.smoke_left <= 1 && self.time_left >= SMOKE_ENDGAME_S;
        if (last || b.spot_lights) && ttd >= SMOKE_LAST_TTD_S {
            self.tel.count(if last { "smoke_held_last" } else { "smoke_held_spotting" });
            return None;
        }
        if std::env::var("SHIPS_BOT5_SCAN_TRACE").is_ok() {
            godot_print!("smoke5 t={:.0} {} kind={:?} ttd={:.0} dark={:.0} ttw_hold={:?} hp={:.2} left={} spotters={}", now, b.name, kind, ttd, dark,
                b.danger.ttw_hold.map(|w| w as i32), me.hp_frac, inp.smoke_left, seen.iter().filter(|e| e.p2().distance_to(my) < me.conceal).count());
        }
        Some(kind)
    }

    /// Seconds the cloud hides us where we sit: its life, cut short by the first seen enemy, or a fresh last-known one,
    /// to close inside SMOKE_LEAVE_M or the reach of a sensor it carries.
    fn smoke_window(&self, me: &ShipState, seen: &[&ShipState], life: f32, now: f64) -> f32 {
        let my = me.p2();
        let mut w = life;
        for e in seen {
            let reach = SMOKE_LEAVE_M.max(e.force_spot);
            let d = e.p2().distance_to(my);
            if d <= reach {
                return 0.0;
            }
            let chase = Vector2::new(e.vel.x, e.vel.z).dot((my - e.p2()) / d);
            if chase > 0.0 {
                w = w.min((d - reach) / chase);
            }
        }
        let near_lkp = self.teams.get(&me.team).is_some_and(|h| h.enemies.tracks().any(|t| t.know == enemies::Know::Lost
            && now - t.last_seen <= SMOKE_LKP_S && t.last_pos.distance_to(my) < SMOKE_LEAVE_M.max(t.ship.force_spot)));
        if near_lkp { 0.0 } else { w }
    }

    /// Seconds until no one sees us by sight: turn away from the spotters, accelerate, then open past our
    /// concealment from each, its chase along the line taken off our speed; the disengage cover's ETA if no one chases.
    /// A spotter we cannot see (lit with none in range) is taken as sitting on us, not chasing.
    fn time_to_dark(&self, b: &Bot, me: &ShipState, seen: &[&ShipState]) -> f32 {
        let my = me.p2();
        let r = me.conceal;
        let spotters: Vec<(Vector2, Vector2)> = seen.iter().filter(|e| e.p2().distance_to(my) < r)
            .map(|e| (e.p2(), Vector2::new(e.vel.x, e.vel.z))).collect();
        let spotters = if spotters.is_empty() { vec![(my, Vector2::ZERO)] } else { spotters };
        let away = spotters.iter().map(|(p, _)| (my - *p).normalized_or_zero()).sum::<Vector2>().normalized_or_zero();
        let away = if away == Vector2::ZERO { Vector2::new(me.heading().sin(), me.heading().cos()) } else { away };
        let h = &b.hull;
        let v = h.max_speed.max(1.0);
        let speed = Vector2::new(me.vel.x, me.vel.z).length();
        let turn = stance::wrap(away.x.atan2(away.y) - me.heading()).abs();
        let lag = h.rudder_response_time + turn * h.turning_circle_radius.max(1.0) / speed.max(0.5 * v)
            + (1.0 - (speed / v).min(1.0)) * h.acceleration_time * 0.5;
        let mut chased = false;
        let mut open = 0.0f32;
        for (p, ev) in &spotters {
            let u = if p.distance_to(my) > 1.0 { (my - *p).normalized() } else { away };
            let chase = ev.dot(u);
            chased |= chase > 0.0;
            let rate = v * away.dot(u) - chase;
            if rate < OPEN_MIN_MPS {
                return f32::INFINITY;
            }
            open = open.max((r - p.distance_to(my)).max(0.0) / rate);
        }
        let sail = lag + open;
        let cover = b.plan.filter(|p| p.posture == Posture::Disengage && p.cover && !chased).map(|p| {
            let to = p.station - my;
            stance::wrap(to.x.atan2(to.y) - me.heading()).abs() * h.turning_circle_radius.max(1.0) / speed.max(0.5 * v) + h.rudder_response_time + to.length() / v
        });
        cover.map_or(sail, |c| c.min(sail))
    }

    /// Leave the cloud when it fades, a sensor finds us, an enemy closes inside SMOKE_LEAVE_M, or the target is gone
    /// or dark; a threat ends it into the defensive hold for what is left of the cloud.
    fn smoke_fight_exit(&mut self, i: usize, me: &ShipState, now: f64) {
        let b = &self.bots[i];
        let Some((_, id)) = b.smoke_fight else { return };
        let my = me.p2();
        let why = if !me.alive || now - b.smoked_at >= b.inputs.smoke_hold_s as f64 {
            "smoke_fight_faded"
        } else if b.inputs.pinged {
            "smoke_fight_pinged"
        } else if self.teams.get(&me.team).is_some_and(|h| h.enemies.live().any(|e| e.p2().distance_to(my) < SMOKE_LEAVE_M)) {
            "smoke_fight_closed"
        } else if !self.teams.get(&me.team).is_some_and(|h| h.enemies.live_ship(id).is_some()) {
            "smoke_fight_target_gone"
        } else {
            return;
        };
        self.tel.count(why);
        let b = &mut self.bots[i];
        b.smoke_fight = None;
        if why == "smoke_fight_faded" || why == "smoke_fight_target_gone" {
            b.smoked_at = f64::NEG_INFINITY;
        }
    }

    fn consumables(&mut self, i: usize, now: f64) {
        let b = &self.bots[i];
        let Some(me) = self.snap.get(b.ship_id).copied() else { return };
        let inp = b.inputs;
        let my = me.p2();
        let (use_hydro, use_radar) = match self.teams.get(&me.team) {
            Some(h) if inp.hydro_ready || inp.radar_ready => {
                let seen: Vec<&ShipState> = h.enemies.live().collect();
                let seen_within = |r: f32| seen.iter().any(|e| e.p2().distance_to(my) <= r);
                let lkp = |max_age: f64, r: f32, dd_only: bool| h.enemies.tracks().any(|t| t.know == enemies::Know::Lost && now - t.last_seen <= max_age
                    && t.last_pos.distance_to(my) < r && (!dd_only || t.ship.class == HullClass::Dd));
                // v4 _spot_wants_sensor: on station, our dark spot priority inside the sensor's reach.
                let spot_wants = |reach: f32| b.assign.spot.on() && b.assign.spot.station.distance_to(my) <= SENSOR_ON_STATION_M
                    && b.spot_for.and_then(|id| h.enemies.track(id)).filter(|t| !t.seen())
                        .is_some_and(|t| t.pos().distance_to(my) < reach);
                let hydro = inp.hydro_ready && (
                    self.torps_in.iter().any(|t| t[0] as i32 != me.team && Vector2::new(t[1], t[2]).distance_to(my) <= HYDRO_TORP_M)
                    || spot_wants(inp.hydro_range)
                    || seen.iter().any(|e| e.class == HullClass::Dd && e.p2().distance_to(my) < HYDRO_DD_M)
                    || (me.seen && !seen_within(me.conceal))
                    || lkp(HYDRO_LKP_S, inp.hydro_range + HYDRO_LKP_LEAD_M, true));
                let radar = inp.radar_ready && (
                    spot_wants(inp.radar_range)
                    || ((me.seen || inp.pinged) && !seen_within(RADAR_TRIGGER_M))
                    || lkp(RADAR_LKP_S, RADAR_TRIGGER_M, false)
                    || (inp.pinged && seen.is_empty()));
                (hydro, radar)
            }
            _ => (false, false),
        };
        self.smoke_fight_exit(i, &me, now);
        let smoke = self.smoke(i, &me, now);
        let b = &mut self.bots[i];
        b.cmd.use_smoke = smoke.is_some();
        if let Some(k) = smoke {
            b.smoked_at = now;
            b.smoke_fight = match k { SmokeUse::Fight(id) => Some((me.p2(), id)), SmokeUse::Escape => None };
            self.tel.count(if b.smoke_fight.is_some() { "use_smoke_fight" } else { "use_smoke" });
        }
        if self.bots[i].smoke_fight.is_some() {
            self.tel.count("smoke_fight_frames");
        }
        let b = &mut self.bots[i];
        b.cmd.use_hydro = use_hydro;
        b.cmd.use_radar = use_radar;
        if use_hydro || use_radar {
            self.tel.count(if use_hydro { "use_hydro" } else { "use_radar" });
        }
        b.cmd.use_repair = inp.repair_ready && (inp.healable > inp.heal_per_use || me.hp_frac < 0.25) && inp.healable > 0.0;
        let bad = |n: i32| (me.hp_frac < 0.5 && n >= 1) || n >= 2;
        b.cmd.use_dc = inp.dc_ready && (bad(inp.fires) || bad(inp.floods));
    }
}

/// One per match. GDScript feeds a ship snapshot each physics frame and reads one command per bot.
#[derive(GodotClass)]
#[class(base = RefCounted, init)]
pub struct BotWorld {
    base: Base<RefCounted>,
    w: World,
}

#[godot_api]
impl BotWorld {
    #[func]
    fn setup(&mut self, map: Option<Gd<NavigationMap>>, hpa: Option<Gd<HpaGraph>>, registry: Option<Gd<ShipRegistry>>,
            pm: Option<Gd<ProjectileManager>>, space: Option<Gd<PhysicsDirectSpaceState3D>>,
            vis: Option<Gd<VisibilityGrid>>, reach: Option<Gd<ReachField>>) {
        self.w.vis = vis;
        self.w.reach = reach;
        self.w.map = map;
        self.w.space = space;
        self.w.hpa = hpa;
        self.w.registry = registry;
        self.w.store = pm.as_ref().map(|p| p.bind().point_store.clone());
        self.w.pm = pm;
    }

    /// False until the navigation map is built.
    #[func]
    fn prepare(&mut self) -> bool {
        self.w.prepare()
    }

    #[func]
    fn add_bot(&mut self, cfg: VarDictionary) -> i32 {
        self.w.add_bot(&cfg)
    }

    #[func]
    fn bot_count(&self) -> i32 {
        self.w.bots.len() as i32
    }

    #[func]
    fn bot_ship_id(&self, slot: i32) -> i64 {
        self.w.bots.get(slot as usize).map_or(0, |b| b.ship_id)
    }

    /// Point-table keys of `slot`'s AP/HE shells against `target_id`'s hull; "" = no table for that shell.
    /// Point-table keys of enemy `enemy_id`'s AP/HE against `slot`'s hull; "" = no table for that shell.
    #[func]
    fn set_threat(&mut self, slot: i32, enemy_id: i64, key_ap: GString, key_he: GString) {
        let Some(b) = self.w.bots.get_mut(slot as usize) else { return };
        let k = |s: GString| { let s = s.to_string(); (!s.is_empty()).then_some(s) };
        b.threats.insert(enemy_id, [k(key_ap), k(key_he)]);
    }

    #[func]
    fn has_threat(&self, slot: i32, enemy_id: i64) -> bool {
        self.w.bots.get(slot as usize).is_some_and(|b| b.threats.contains_key(&enemy_id))
    }

    #[func]
    fn set_pair(&mut self, slot: i32, target_id: i64, key_ap: GString, key_he: GString, raw_fire_he: f32) {
        let Some(b) = self.w.bots.get_mut(slot as usize) else { return };
        let k = |s: GString| { let s = s.to_string(); (!s.is_empty()).then_some(s) };
        b.gun.pairs.insert(target_id, PairTables { keys: [k(key_ap), k(key_he)], raw_fire: [0.0, raw_fire_he] });
    }

    #[func]
    fn has_pair(&self, slot: i32, target_id: i64) -> bool {
        self.w.bots.get(slot as usize).is_some_and(|b| b.gun.pairs.contains_key(&target_id))
    }

    /// `fires`: target-local [x, y, z, burning] per fire zone.
    /// Cumulative main-battery damage dealt and taken by the slot's ship.
    #[func]
    fn set_damage(&mut self, slot: i32, now: f64, dealt: f32, taken: f32) {
        self.w.damage_sample(slot as usize, now, dealt, taken);
    }

    /// {"in": {class: k}, "out": {"class>class": k}}: real over predicted main-battery damage.
    #[func]
    fn set_time_left(&mut self, s: f32) {
        self.w.time_left = s;
    }

    #[func]
    fn set_calib(&mut self, d: VarDictionary) {
        let read = |k: &str| d.get(k).and_then(|v| v.try_to::<VarDictionary>().ok()).map(|m| m.iter_shared()
            .map(|(k, v)| (k.to_string(), v.to_f32())).collect::<HashMap<_, _>>()).unwrap_or_default();
        self.w.calib_in = read("in");
        self.w.calib_out = read("out");
        self.w.calib_stance = d.get("stance").and_then(|v| v.try_to::<VarDictionary>().ok()).map(|m| m.iter_shared()
            .filter_map(|(k, v)| {
                let a = v.try_to::<VarArray>().ok()?;
                (a.len() == stance::PARTS).then(|| (k.to_string(), std::array::from_fn(|i| a.at(i).to_f32())))
            }).collect()).unwrap_or_default();
    }

    #[func]
    fn set_target_live(&mut self, id: i64, sat: i64, fires: PackedFloat32Array, fire_k: f32) {
        let fires = fires.as_slice().chunks_exact(4).map(|c| (Vector3::new(c[0], c[1], c[2]), c[3] > 0.5)).collect();
        self.w.live.insert(id, TargetLive { sat, fires, fire_k });
    }

    /// [owner team, x, z, vx, vz] per armed enemy torpedo the other team has seen.
    #[func]
    fn set_torpedoes(&mut self, data: PackedFloat32Array) {
        self.w.torps_in = data.as_slice().chunks_exact(5).map(|c| [c[0], c[1], c[2], c[3], c[4]]).collect();
    }

    #[func]
    fn set_ships(&mut self, ids: PackedInt64Array, data: PackedFloat32Array) {
        self.w.snap.load(ids.as_slice(), data.as_slice());
    }

    #[func]
    fn set_aims(&mut self, ids: PackedInt64Array, aims: PackedVector2Array) {
        self.w.aim_points = ids.as_slice().iter().copied().zip(aims.as_slice().iter().copied()).collect();
    }

    #[func]
    fn set_bot_inputs(&mut self, slot: i32, v: PackedFloat32Array) {
        let Some(b) = self.w.bots.get_mut(slot as usize) else { return };
        let v = v.as_slice();
        if v.len() < BOT_INPUT_STRIDE {
            return;
        }
        b.inputs = BotInputs {
            ready_guns: v[0] as i32,
            max_lag_s: v[2],
            healable: v[3],
            heal_per_use: v[4],
            fires: v[5] as i32,
            floods: v[6] as i32,
            repair_ready: v[7] > 0.5,
            dc_ready: v[8] > 0.5,
            rudder: v[9],
            engine_power: v[10],
            grounded: v[11] > 0.5,
            torp_ready: v[12] as i32,
            torp_live: v[13] as i32,
            launch_from: Vector2::new(v[14], v[15]),
            spot_ready: v[16] > 0.5,
            spot_active: v[17] > 0.5,
            hydro_ready: v[18] > 0.5,
            radar_ready: v[19] > 0.5,
            hydro_range: v[20],
            radar_range: v[21],
            pinged: v[22] > 0.5,
            smoke_ready: v[23] > 0.5,
            smoke_left: v[24] as i32,
            smoke_hold_s: v[25],
        };
    }

    #[func]
    fn tick(&mut self, now: f64, dt: f32, time_mult: f64) {
        self.w.tick(now, dt, time_mult);
    }

    /// [throttle, rudder, has_aim, aim x, y, z, ammo, fire, use_repair, use_dc, has_target, plan serial,
    /// has_torp_aim, torp x, z, torp_fire, spot, spot x, z, use_hydro, use_radar, use_smoke] per bot.
    #[func]
    fn commands(&self) -> PackedFloat64Array {
        let mut v = Vec::with_capacity(self.w.bots.len() * CMD_STRIDE);
        for b in &self.w.bots {
            let c = b.cmd;
            let a = c.aim.unwrap_or(Vector3::ZERO);
            v.extend_from_slice(&[c.throttle as f64, c.rudder as f64, c.aim.is_some() as i32 as f64, a.x as f64, a.y as f64,
                a.z as f64, c.ammo as f64, c.fire as i32 as f64, c.use_repair as i32 as f64, c.use_dc as i32 as f64,
                b.assign.target.is_some() as i32 as f64, b.serial as f64]);
            let t = c.torp_aim.unwrap_or(Vector2::ZERO);
            let sp = c.spot.unwrap_or(Vector2::ZERO);
            v.extend_from_slice(&[c.torp_aim.is_some() as i32 as f64, t.x as f64, t.y as f64, c.torp_fire as i32 as f64,
                c.spot.is_some() as i32 as f64, sp.x as f64, sp.y as f64, c.use_hydro as i32 as f64, c.use_radar as i32 as f64, c.use_smoke as i32 as f64]);
        }
        PackedFloat64Array::from(v.as_slice())
    }

    #[func]
    fn target_of(&self, slot: i32) -> i64 {
        self.w.bots.get(slot as usize).and_then(|b| b.assign.target).unwrap_or(0)
    }

    /// The adapter fired `guns` guns of `slot` on its current aim.
    #[func]
    fn note_fired(&mut self, slot: i32, guns: i32, now: f64) {
        let w = &mut self.w;
        let Some(b) = w.bots.get(slot as usize) else { return };
        let Some(a) = b.gun.aim else { return };
        let (Some(me), Some(t)) = (w.snap.get(b.ship_id), w.snap.get(a.target)) else { return };
        w.tel.salvo(now, me, t, a, guns);
        w.tel.count("salvo_n");
        if w.teams.get(&me.team).and_then(|h| h.contracts.get(&t.id)).is_some_and(|&s| s != me.id) {
            w.tel.count("salvo_spot_assist");
        }
    }

    #[func]
    fn note_torp_fired(&mut self, slot: i32, now: f64) {
        let Some(b) = self.w.bots.get_mut(slot as usize) else { return };
        b.torp_idx += 1;
        b.torp_last_fire = now;
        self.w.tel.count("torp_launch");
    }

    #[func]
    fn note(&mut self, counter: GString) {
        let k: &'static str = match counter.to_string().as_str() {
            "not_aimed" => "not_aimed",
            "ammo_switch" => "ammo_switch",
            _ => "other",
        };
        self.w.tel.count(k);
    }

    #[func]
    fn telemetry(&self) -> VarDictionary {
        let mut d = self.w.tel.to_dict();
        let mut t = VarDictionary::new();
        t.set("hive_us", self.w.time_us[0] as i64);
        t.set("drive_us", self.w.time_us[1] as i64);
        t.set("guns_us", self.w.time_us[2] as i64);
        t.set("field_us", self.w.time_us[3] as i64);
        t.set("scan_cells_us", self.w.scan_us[0] as i64);
        t.set("scan_exact_us", self.w.scan_us[1] as i64);
        t.set("curves_us", self.w.scan_us[2] as i64);
        t.set("scan_setup_us", self.w.scan_us[3] as i64);
        t.set("frames", self.w.frame);
        d.set("timing", &t);
        d
    }

    /// The slot's team belief: true vs believed vs this bot's delayed view per contact, and every bot's target.
    #[func]
    fn debug_team(&self, slot: i32, now: f64) -> VarDictionary {
        let mut d = VarDictionary::new();
        let Some(b) = self.w.bots.get(slot as usize) else { return d };
        let Some(h) = self.w.teams.get(&b.team) else { return d };
        let delay = b.apt.view_delay_s();
        let v3 = |p: Vector2| Vector3::new(p.x, 0.0, p.y);
        let mut contacts = VarArray::new();
        for t in h.enemies.tracks().filter(|t| t.know != enemies::Know::Never) {
            let id = &t.ship.id;
            let mut e = VarDictionary::new();
            e.set("id", *id);
            e.set("seen", t.seen());
            e.set("age", now - t.last_seen);
            e.set("belief", v3(t.pos()));
            if let Some(p) = h.enemies.pos_at(*id, now, delay) {
                e.set("view", v3(p));
            }
            if let Some(s) = self.w.snap.get(*id) {
                e.set("pos", s.pos);
            }
            contacts.push(&e.to_variant());
        }
        d.set("contacts", &contacts);
        let mut targets = VarArray::new();
        for o in self.w.bots.iter().filter(|o| o.team == b.team) {
            let (Some(t), Some(me)) = (o.assign.target, self.w.snap.get(o.ship_id).filter(|s| s.alive)) else { continue };
            let mut e = VarDictionary::new();
            e.set("ship", o.ship_id);
            e.set("pos", me.pos);
            e.set("target", t);
            targets.push(&e.to_variant());
        }
        d.set("targets", &targets);
        if let Some(sp) = h.enemies.enemy_spawn {
            d.set("enemy_spawn", v3(sp));
        }
        let pres: Vec<Vector3> = h.enemies.tracks().filter(|t| t.know == enemies::Know::Never).map(|t| v3(t.pos())).collect();
        d.set("presumed", &PackedVector3Array::from(pres.as_slice()));
        let mut flanks = VarArray::new();
        for g in h.flanks.iter().flat_map(|f| f.groups.iter()) {
            let mut e = VarDictionary::new();
            e.set("centre", v3(g.centre));
            e.set("enemy", g.enemy);
            e.set("own", g.own);
            e.set("pressure", g.pressure());
            e.set("live", g.live());
            flanks.push(&e.to_variant());
        }
        d.set("flanks", &flanks);
        let mut roles = VarArray::new();
        for o in self.w.bots.iter().filter(|o| o.team == b.team) {
            let (Some(r), Some(me)) = (o.role, self.w.snap.get(o.ship_id).filter(|s| s.alive)) else { continue };
            let mut e = VarDictionary::new();
            e.set("pos", me.pos);
            e.set("role", r.label());
            let Role::Flank(f) = r;
            e.set("flank", f as i64);
            roles.push(&e.to_variant());
        }
        d.set("roles", &roles);
        d.set("view_delay", delay);
        d
    }

    /// Debug overlay, one byte per VisibilityGrid cell (row-major, land 0): 1 berth, 2 gap, 3 lattice, 4 other water.
    /// PHASES µs per tick, flattened.
    #[func]
    fn frame_phases(&self) -> PackedInt32Array {
        PackedInt32Array::from(self.w.phases.iter().flat_map(|p| p.iter().map(|&v| v as i32)).collect::<Vec<_>>().as_slice())
    }

    #[func]
    fn feature_bytes(&self) -> PackedByteArray {
        let (Some(f), Some(vis)) = (&self.w.features, &self.w.vis) else { return PackedByteArray::new() };
        PackedByteArray::from(f.bytes(&vis.bind()).as_slice())
    }

    /// Debug overlay, one byte per VisibilityGrid cell (row-major, land 0): 1 seen not shot, 2 shot not seen, 3 both.
    /// `dark`: seen at the slot's concealment, else at its firing bloom (gun range).
    #[func]
    fn field_bytes(&self, slot: i32, dark: bool) -> PackedByteArray {
        let (Some(b), Some(lay), Some(vis)) = (self.w.bots.get(slot as usize), &self.w.layout, &self.w.vis) else { return PackedByteArray::new() };
        let (Some(h), Some(me)) = (self.w.teams.get(&b.team), self.w.snap.get(b.ship_id)) else { return PackedByteArray::new() };
        let vis = vis.bind();
        let seen = h.field.seen(lay, &vis, if dark { me.conceal } else { me.conceal.max(me.gun_range) });
        let out: Vec<u8> = vis.index.iter().map(|&k| if k < 0 { 0 } else {
            let k = k as usize;
            field::has(&seen, k) as u8 | (field::has(&h.field.shot, k) as u8) << 1
        }).collect();
        PackedByteArray::from(out.as_slice())
    }

    #[func]
    fn debug_bot(&self, slot: i32) -> VarDictionary {
        let mut d = VarDictionary::new();
        let Some(b) = self.w.bots.get(slot as usize) else { return d };
        d.set("ship_id", b.ship_id);
        d.set("playstyle", b.style.name());
        d.set("aptitude", b.apt.level);
        d.set("clear", b.gun.last_clear().map_or("none", |c| c.name()));
        d.set("target", b.assign.target.unwrap_or(0));
        if let Some(r) = b.role {
            d.set("role", r.label());
        }
        if let Some(p) = b.plan {
            d.set("posture", p.posture.name());
            d.set("station", Vector3::new(p.station.x, 0.0, p.station.y));
            d.set("anchor", Vector3::new(p.anchor.x, 0.0, p.anchor.y));
            d.set("heading", p.heading);
            d.set("hold_left", p.hold_until);
            d.set("disengage", p.posture == Posture::Disengage);
            d.set("cover", p.cover);
            d.set("kite", p.kite);
        }
        if let Some(a) = b.gun.aim {
            d.set("aim", a.world);
            d.set("aim_offset", a.offset_local);
            d.set("ammo", a.ammo as i64);
            d.set("ev", a.value);
        }
        d.set("path", &b.nav.bind().get_current_path_impl());
        d.set("trajectory", &b.nav.bind().get_predicted_trajectory_impl());
        d.set("gate", b.last_gate);
        d.set("mounts", b.mounts.len() as i64);
        if b.stance.active {
            d.set("stance", b.stance.why);
            d.set("stance_heading", b.stance.heading);
            d.set("stance_astern", b.stance.astern);
        }
        d.set("blocked_s", b.blocked_s);
        if let Some((from, axis, half, ratio)) = b.def_cone.filter(|_| b.plan.is_some_and(|p| p.posture == Posture::Disengage)) {
            d.set("cone_from", Vector3::new(from.x, 0.0, from.y));
            d.set("cone_axis", axis);
            d.set("cone_half", half);
            d.set("cone_ratio", if ratio.is_finite() { ratio } else { -1.0 });
            d.set("cone_reach", station::WINDOW_M);

        }
        d.set("threat", b.danger.threat);
        let mut rings = VarDictionary::new();
        for &(id, r, want) in &b.ring_log {
            rings.set(id, Vector2::new(r, want));
        }
        d.set("ring_of", &rings);
        d.set("ttd", b.danger.ttd);
        d.set("ttw", b.danger.ttw.unwrap_or(-1.0));
        d.set("ttw_hold", b.danger.ttw_hold.unwrap_or(-1.0));
        d.set("rings", &b.rings.iter().map(|w| Vector3::new(w.0.x, w.1, w.0.y)).collect::<PackedVector3Array>());
        d.set("walls", &b.walls.iter().map(|w| Vector3::new(w.0.x, w.1, w.0.y)).collect::<PackedVector3Array>());
        if let Some((r, t)) = b.last_release {
            d.set("release", r);
            d.set("release_at", t);
        }
        if let Some(a) = b.torp_aim {
            let pts: Vec<Vector3> = (0..a.n).map(|k| Vector3::new(a.points[k].x, 0.0, a.points[k].y)).collect();
            d.set("torp_points", &PackedVector3Array::from(pts.as_slice()));
            d.set("torp_next", (b.torp_idx % a.n.max(1)) as i64);
            d.set("torp_chance", a.chance);
            d.set("torp_target", a.target);
            d.set("torp_intercept", Vector3::new(a.intercept.x, 0.0, a.intercept.y));
            d.set("torp_from", Vector3::new(b.inputs.launch_from.x, 0.0, b.inputs.launch_from.y));
        }
        if b.torp.is_some() {
            d.set("torp_gate", b.torp_gate);
        }
        if let Some(p) = b.spot_point {
            d.set("spot_point", Vector3::new(p.x, 0.0, p.y));
            d.set("spot_target", b.spot_target.unwrap_or(0));
        }
        if b.spot_reach > 0.0 {
            d.set("spot_reach", b.spot_reach);
            d.set("spot_up", b.inputs.spot_active);
        }
        if let Some(gunnery::Clear::Friendly(id)) = b.gun.last_clear() {
            d.set("blocked_by", id);
        }
        let mut g = VarDictionary::new();
        for (k, v) in &b.gates {
            g.set(*k, *v as i64);
        }
        d.set("gates", &g);
        if let Some(me) = self.w.snap.get(b.ship_id) {
            d.set("pos", me.pos);
            d.set("hp", me.hp_frac);
            d.set("gun_range", me.gun_range);
            let band = b.trade_band.unwrap_or_else(|| hive::engage_band(b.range_held.max(0.0)));
            d.set("band_lo", band.0);
            d.set("band_hi", band.1);
            d.set("brawl", b.brawl);
            if let Some(id) = b.spot_for {
                d.set("spot_for", id);
            }
            if let Some(p) = b.plan {
                d.set("hold_radius", p.hold_radius);
                d.set("station_shot", p.shot);
            }
            if let Some(t) = b.assign.target.and_then(|id| self.w.snap.get(id)) {
                d.set("target_dist", me.pos.distance_to(t.pos));
                if let Some(a) = b.gun.aim.filter(|a| a.target == t.id) {
                    d.set("impact_pos", t.pos + t.vel * a.tof_game);
                }
            }
        }
        d
    }
}
