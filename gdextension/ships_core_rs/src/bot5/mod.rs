//! Bot controller v5: team hive + per-bot controllers. See doc/BOT_V5_DESIGN.md.

pub mod cover;
pub mod enemies;
pub mod dodge;
pub mod duel;
pub mod edge;
pub mod shell_read;
pub mod trade;
pub mod features;
mod field;
pub mod flank;
pub mod gunnery;
pub mod hive;
pub mod line;
pub mod params;
pub mod ram;
pub mod shot;
pub mod snapshot;
pub mod searched;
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
use crate::nav::navigator::hull::{rudder_to_heading, Hull};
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
use hive::{Assignment, Committed, Danger, Member, Plan, Posture};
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
/// User rule: duel only when a turn-away would take more than this share of our hp.
const DUEL_UTURN_HP: f32 = 1.0 / 3.0;
const DUEL_LIE_HP: f32 = 0.25;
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
/// After a land yield the route owns the helm this long, and while it backs up to YIELD_MAX_S.
const YIELD_MIN_S: f64 = 8.0;
const YIELD_MAX_S: f64 = 30.0;
const LAND_GAP_BINS: usize = 2;
/// Faster, the navigator brakes and turns itself.
const LAND_SLOW: f32 = 0.3;
/// Mount arcs are sampled toward a point this far off.
const ARC_PROBE_M: f32 = 20000.0;
const STATION_JUMP_M: f32 = 1000.0;
const OSC_FLIPS: u32 = 10;
const QEXIT_WATCH_S: f64 = 10.0;
const BLK_TRACE_S: f64 = 1.0;
const OSC_WINDOW_S: f64 = 2.0;
const BOT_INPUT_STRIDE: usize = 26;
const SMOKE_MARGIN: f32 = 1.5;
/// Offensive smoke ends when an enemy closes inside this.
const SMOKE_LEAVE_M: f32 = 1500.0;
/// Leave a smoke-fight cloud this long before a closing enemy or sensor would reach us.
const SMOKE_RUN_LEAD_S: f32 = 30.0;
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
const MOVING_SHARE: f32 = 0.15;
const HUNT_TRIED_S: f64 = 90.0;
const MOTION_KEYS: [[[&str; 2]; 2]; 4] = [
    [["bb_still_dark_s", "bb_still_lights_s"], ["bb_moving_dark_s", "bb_moving_lights_s"]],
    [["ca_still_dark_s", "ca_still_lights_s"], ["ca_moving_dark_s", "ca_moving_lights_s"]],
    [["dd_still_dark_s", "dd_still_lights_s"], ["dd_moving_dark_s", "dd_moving_lights_s"]],
    [["cv_still_dark_s", "cv_still_lights_s"], ["cv_moving_dark_s", "cv_moving_lights_s"]],
];

/// An ally whose guns already have a lit target counts this share of its fire on an enemy waiting on a spotter.
const SPOT_BUSY_W: f32 = 0.25;
const SPOT_KEEP_SHARE: f32 = 0.3;
/// Spotting short of the target's detection by this much.
const SPOT_INSET_M: f32 = 500.0;
const CHASE_INSET_M: f32 = 1200.0;
const CHASE_STANCE_HYST_M: f32 = 300.0;
const SPOT_BAND_OUT_M: f32 = 1500.0;
const SPOT_MARGIN_MAX_M: f32 = 900.0;
const SPOT_HYST_R_M: f32 = 1500.0;
const SPOT_HYST_BONUS_M: f32 = 2500.0;
const SPOT_SIDE_HYST_M: f32 = 4000.0;
const SPOT_BAND_RELAX_M: f32 = 600.0;
const HUNT_RETRY_MOVE_M: f32 = 2000.0;
const HUNT_TRIED_SOLO_S: f64 = 12.0;
const SPOT_COLUMN_WIDEN: f32 = 0.1;
const LANE_CLEARANCE_M: f32 = 300.0;
/// Time to die under this share of the match left scores DISENGAGE_THREAT.
const DISENGAGE_TTD_SHARE: f32 = 0.2;

/// v4 threat_horizon: time to die at DISENGAGE_TTD_SHARE of the match left scores DISENGAGE_THREAT.
/// Overlay sector edges: from this far on our side of the enemy centre to this far past it.
const FAN_DRAW_NEAR_M: f32 = 25000.0;
const FAN_DRAW_FAR_M: f32 = 5000.0;
/// A gunboat DD's sector widens this much per failed search for a station that sees its enemy, up to the max.
const SECTOR_GROW_STEP_M: f32 = 500.0;
const SECTOR_GROW_MAX_M: f32 = 6000.0;
const FIRING_RELOADS: f64 = 2.0;
const FIRING_MIN_S: f64 = 10.0;
const AIM_MATCH_M: f32 = 1000.0;

/// An enemy with guns on us: its HP share per second on us, and on it from the rest of the team and from us.
struct Fight {
    on_me: f32,
    others: f32,
    mine: f32,
}

/// Damage we take (share of our HP) until every gun on us is sunk, the team's fire on each held and ours put where it
/// sinks something soonest; an enemy nobody can sink fires until the match ends. As a time: that damage over our
/// intake, so `ttd < ttw` exactly when we would sink first.
fn team_ttw(fights: &[Fight], time_left: f32) -> Option<f32> {
    let intake: f32 = fights.iter().map(|f| f.on_me).sum();
    if intake <= 0.0 {
        return None;
    }
    let mut left: Vec<(f32, &Fight)> = fights.iter().map(|f| (1.0, f)).collect();
    let (mut t, mut taken) = (0.0f32, 0.0f32);
    while !left.is_empty() && t < time_left {
        let focus = left.iter().enumerate().filter(|(_, (_, f))| f.mine > 0.0)
            .min_by(|a, b| (a.1.0 / (a.1.1.others + a.1.1.mine)).total_cmp(&(b.1.0 / (b.1.1.others + b.1.1.mine)))).map(|(k, _)| k);
        let rate = |k: usize, f: &Fight| f.others + if Some(k) == focus { f.mine } else { 0.0 };
        let step = left.iter().enumerate().map(|(k, (w, f))| { let r = rate(k, f); if r > 0.0 { w / r } else { f32::INFINITY } })
            .fold(time_left - t, f32::min);
        taken += left.iter().map(|(_, f)| f.on_me).sum::<f32>() * step;
        t += step;
        left = left.iter().enumerate().map(|(k, (w, f))| (w - rate(k, f) * step, *f)).filter(|(w, _)| *w > 1e-4).collect();
    }
    Some(taken / intake)
}

fn threat_horizon(time_left: f32) -> f32 {
    -(1.0 - hive::DISENGAGE_THREAT).ln() * DISENGAGE_TTD_SHARE * time_left.max(0.0)
}

impl Bot {
    fn aggression(&self) -> f32 {
        self.style.style().aggression * if self.passive { PASSIVE_AGGRESSION } else { 1.0 }
    }

    fn risk(&self) -> f32 {
        self.style.style().risk * if self.passive { PASSIVE_RISK } else { 1.0 }
    }
}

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
    /// The shell the next main shot fires (WeaponController.next_index): a switch fires what is loaded first.
    loaded_ammo: Option<usize>,
    /// Active hydro/radar spotting reach now; 0 when neither is running.
    active_spot: f32,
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

/// On the losing flank, aggression and risk are scaled by these.
const PASSIVE_AGGRESSION: f32 = 0.5;
const PASSIVE_RISK: f32 = 2.0;

/// SHIPS_BOT5_DD_HOLD=0 (A/B): torpedo DDs fire their guns while undetected; otherwise only once seen or from smoke.
fn dd_hold_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("SHIPS_BOT5_DD_HOLD"))
}

/// SHIPS_BOT5_FLANK_PASSIVE=0 (A/B): the losing flank plays as usual until the loss re-deal.
fn passive_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("SHIPS_BOT5_FLANK_PASSIVE"))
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
    spot_at: Vector2,
    spot_dark: bool,
    spot_standoff: f32,
    trade_band: Option<(f32, f32)>,
    trade_holds: HashMap<i64, (f32, f32, f32)>,
    chase: Option<(i64, f32, f32)>,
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
    last_release: Option<(&'static str, f64)>,
    last_gate: &'static str,
    /// Lights an enemy itself now: eyes inside its detection with line of sight, or radar/hydro.
    lights: bool,
    motion_next: f64,
    /// Hunted beliefs reached without lighting anything, and when.
    hunt_tried: HashMap<i64, (f64, Vector2)>,
    /// Last pass's station source, replan reason and torpedo-run decline, for replays.
    why: [&'static str; 3],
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
    /// Holds the losing flank: waits on the other flank rather than trading.
    passive: bool,
    column: Option<line::Column>,
    /// Metres added to our sector's margin while LOS gun stations fail; reset when the sectors are re-dealt.
    sector_grow: f32,
    grow_dealt: u32,
    /// Point-table keys of each enemy's AP/HE against our hull.
    threats: HashMap<i64, [Option<String>; 2]>,
    dmg: Option<DmgSample>,
    /// An open stance probe: (key, raw parts, closes at, HP when opened).
    probe: Option<(String, stance::Parts, f64, f32)>,
    hull: crate::nav::types::ShipParams,
    /// Per main-battery mount: bit b set when it bears on a point b stance bins off the bow.
    mounts: Vec<u128>,
    gun_nodes: Vec<Gd<Node3D>>,
    /// Torpedo launchers, as track_masks takes mounts.
    tube_nodes: Vec<Option<Gd<Node3D>>>,
    /// Main battery and launcher traverse, degrees per second.
    traverse: f32,
    tube_traverse: f32,
    duel: Option<duel::Duel>,
    stance: Stance,
    /// Kiting: this tick's destination bearing and point, kited threats' (id, desired_m, hi_m), and last throttle notch.
    kite: Option<(f32, Vector2)>,
    kite_bands: Vec<(i64, f32, f32)>,
    kite_thr: i32,
    /// Enemy shells aimed near us are in the air until then.
    fired_on_until: f64,
    /// Navigator throttle sign, first and last flip of the current forward/reverse run, flips in it.
    osc: (i32, f64, f64, u32),
    emerg: Option<(f64, Vector2, &'static str)>,
    qexit: Option<(f64, f32)>,
    osc_log: Vec<(f64, i32, &'static str, f32, f32, f32)>,
    yield_at: f64,
    yield_land: bool,
    blk_at: f64,
    ram: Option<RamLeg>,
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
    /// Spot contracts this pass: enemy id -> spotter ship id.
    contracts: HashMap<i64, i64>,
    /// Enemy id -> our ships firing on it, each with the HP share per second it takes.
    fire_on: HashMap<i64, Vec<(i64, f32)>>,
}

struct Calib {
    in_k: [f32; 4],
    out_k: [[f32; 4]; 4],
}

impl Default for Calib {
    fn default() -> Self {
        Self { in_k: [1.0; 4], out_k: [[1.0; 4]; 4] }
    }
}

impl Calib {
    #[inline]
    fn k_in(&self, c: HullClass) -> f32 {
        self.in_k[c as usize]
    }

    #[inline]
    fn k_out(&self, a: HullClass, b: HullClass) -> f32 {
        self.out_k[a as usize][b as usize]
    }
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
    /// v4's per-cell secondary dps; GDScript sets each (shooter, target) pack.
    sec: Option<Gd<crate::combat::stance_sec::SecCache>>,
    /// Per ship: share of its main guns bearing every duel::BEAR_STEP_DEG off its bow.
    bear: HashMap<i64, Vec<f32>>,
    /// Per ship: its hull, for the duel's target replies.
    kin: HashMap<i64, crate::nav::types::ShipParams>,
    /// Scenario test hook: the only duel option a ship may take.
    duel_force: HashMap<i64, String>,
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
    calib: Calib,
    /// "class|turn" / "class|astern" -> real over predicted, per stance::damage part.
    calib_stance: HashMap<String, stance::Parts>,
    time_left: f32,
    /// Each ship's main-battery aim point.
    aim_points: HashMap<i64, Vector2>,
    /// Per team: unspotted contacts from server TeamState (hydro/radar/air ghosts, LKPs, gunfire).
    contacts_in: HashMap<i32, HashMap<i64, enemies::ContactIn>>,
}

/// `gun`'s fire on `ship`, posed as `ship` lies.
fn fire_of<'a>(curves: &'a Curves, gun: &'a ShipState, ship: &'a ShipState, keys: Option<&[Option<String>; 2]>) -> Option<Fire<'a>> {
    let k = keys?;
    let c = [0, 1].map(|a| k[a].as_deref().and_then(|k| curves.get(k)));
    c.iter().any(|c| c.is_some()).then(|| Fire::new(c, gun, ship))
}

const KITE_EVERY: i64 = 3;
/// Summed sine of the turrets' swing off the centreline below which no beam is trained.
const TRAINED_MIN: f32 = 0.5;
const KITE_REACH_M: f32 = 3000.0;
const KITE_REACH_TURNS: f32 = 8.0;
const KITE_SWING: f32 = 15.0 * std::f32::consts::PI / 180.0;
const KITE_SWING_MAX: f32 = 150.0 * std::f32::consts::PI / 180.0;
const KITE_SAMPLES: usize = 12;
/// Open legs priced for a shot, nearest the wanted heading first.
const KITE_LEGS: usize = 4;
/// Distance-error time constant (s) for matching speed to hold desired range while kiting.
const KITE_HOLD_TAU_S: f32 = 25.0;
/// Hysteresis (in throttle notches) around notch boundaries while modulating kite throttle.
const KITE_THR_HYST: f32 = 0.15;
/// Minimum cosine alignment with the away vector before lowering kite throttle (keep full power while turning stern-out).
const KITE_TURN_COS: f32 = 0.35;

/// v4 _brawl: push to this, while the guns on us lie within BRAWL_CROSSFIRE.
const BRAWL_CROSSFIRE: f32 = std::f32::consts::FRAC_PI_3;
/// v4 GUNFIRE_ACTIVE_RELOADS: shells landed on us this recently mark the shooter as on us.
const ON_US_RELOADS: f64 = 1.5;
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


struct Hold {
    trade: trade::Trade,
    band: (f32, f32),
    ring: f32,
    chase: bool,
}

/// Each enemy once, with its fire on `bot` priced at the service's weight and its gun-matrix row from its cell.
fn threats_of<'a>(field: &'a TeamField, bot: &Bot, en: &'a EnemyService, curves: &'a Curves,
        matrices: &'a HashMap<i64, Arc<GunMatrix>>, tel: &mut Vec<&'static str>, ahead: bool) -> Vec<Threat<'a>> {
    let mut out = Vec::new();
    for (id, now_i, ahead_i) in by_id(&field.sources) {
        let s = &field.sources[if ahead { ahead_i } else { now_i }];
        let Some(e) = en.ship(id) else { continue };
        if e.gun_range <= 0.0 {
            continue;
        }
        let Some(f) = fire_of(curves, e, e, bot.threats.get(&s.id)) else {
            tel.push("threat_no_table");
            continue;
        };
        let read = if shell_read_on() { bot.reads.read(s.id) } else { None };
        let free = read.is_some().then(|| f.clone());
        let f = f.read(read);
        let row = matrices.get(&s.id).and_then(|m| m.row(s.cell));
        out.push(Threat { at: s.at, range: f.ship.gun_range, row, fire: f, free, aim: 1.0, ring: 0.0, spread: s.spread, certainty: s.certainty,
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
    // Unseen ships' believed positions drift: a wider cone and reach, unseen only, once no seen gun fits.
    const UNSEEN_MATCH: f32 = 35.0 * std::f32::consts::PI / 180.0;
    const UNSEEN_REACH: f32 = 1.6;
    let land = Vector2::new(e.landing_x, e.landing_z);
    let from = (-e.landing_vx).atan2(-e.landing_vz);
    let best = |cone: f32, reach: f32, unseen: bool| en.tracks().map(|t| &t.ship)
        .filter(|s| (!unseen || !s.seen) && s.p2().distance_to(land) <= s.gun_range * reach)
        .map(|s| (stance::wrap(stance::bearing(land, s.p2()) - from).abs(), s))
        .filter(|(d, _)| *d <= cone)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, s)| s);
    best(SOURCE_MATCH, 1.1, false).or_else(|| best(UNSEEN_MATCH, UNSEEN_REACH, true))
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

fn ease_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SHIPS_BOT5_EASE").is_ok_and(|v| v != "0"))
}

fn rudder_trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_RUDDER_TRACE").is_some())
}

fn motion_trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_MOTION_TRACE").is_some())
}

fn new_stance_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SHIPS_BOT5_NEW_STANCE").is_ok_and(|v| v != "0"))
}

fn dodge_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_DODGE_TRACE").is_some())
}

/// v4 SkillStance.AXIS_ADVANCE_M and BYSTANDER_WEIGHT.
const AXIS_ADVANCE_M: f32 = 2000.0;
const BYSTANDER_WEIGHT: f32 = 0.5;


fn fire_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_FIRE_TRACE").is_some())
}

fn helm_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_HELM_TRACE").is_some())
}


/// SHIPS_BOT5_DUEL=0 (A/B): no duel.
fn duel_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("SHIPS_BOT5_DUEL"))
}

/// SHIPS_BOT5_DUEL_LIE=1 (A/B): duel gated on a costly lie instead of being under fire and a costly u-turn.
fn duel_lie_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SHIPS_BOT5_DUEL_LIE").is_ok_and(|v| v == "1"))
}

/// SHIPS_BOT5_ROUTE_PRICE=0 (A/B): a station's sail priced at the mean of here and there, not along its water route.
pub(super) fn route_price_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("SHIPS_BOT5_ROUTE_PRICE"))
}

/// SHIPS_BOT5_DUEL_SPOT=1: duel shooters land only on track points some enemy sees.
fn duel_spot_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SHIPS_BOT5_DUEL_SPOT").is_ok_and(|v| v == "1"))
}

/// SHIPS_BOT5_DUEL_ALL=0 (A/B): duel shooters only when seen now, held still, the target alone lethal, seen everywhere.
fn duel_all_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("SHIPS_BOT5_DUEL_ALL"))
}

fn duel_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_DUEL_TRACE").is_some())
}

fn probe_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_PROBE").is_some())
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


/// Inside `t`'s reach from `p`, its secondaries' or its mains'.
fn d_ok(t: &Threat, p: Vector2) -> bool {
    t.at.distance_to(p) <= t.range.max(t.fire.ship.sec_range)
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

/// SHIPS_BOT5_FAN=0: fixed spawn-axis columns (A/B).
fn fan_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("SHIPS_BOT5_FAN"))
}

/// SHIPS_BOT5_SECTOR_FIX=0 (A/B): no sector targets, band-point window, trade band for torpedo boats, torpedo runs on
/// bearings, no sector growth.
/// SHIPS_BOT5_ESCAPE=0: attack stations need no escape route (A/B); SHIPS_BOT5_ESCAPE_OFF: the comma list of teams without.
/// SHIPS_BOT5_DARK_BACKED=0 / _OFF=<teams> (A/B): dark disengage water with the island behind it costs no more.
fn dark_backed_on(team: i32) -> bool {
    static ON: std::sync::OnceLock<(bool, Vec<i32>)> = std::sync::OnceLock::new();
    let (all, off) = ON.get_or_init(|| (env_on("SHIPS_BOT5_DARK_BACKED"), std::env::var("SHIPS_BOT5_DARK_BACKED_OFF").unwrap_or_default()
        .split(',').filter_map(|t| t.trim().parse().ok()).collect()));
    *all && !off.contains(&team)
}

fn escape_on(team: i32) -> bool {
    static ON: std::sync::OnceLock<(bool, Vec<i32>)> = std::sync::OnceLock::new();
    let (all, off) = ON.get_or_init(|| (env_on("SHIPS_BOT5_ESCAPE"), std::env::var("SHIPS_BOT5_ESCAPE_OFF").unwrap_or_default()
        .split(',').filter_map(|t| t.trim().parse().ok()).collect()));
    *all && !off.contains(&team)
}

pub(super) fn sector_fix_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("SHIPS_BOT5_SECTOR_FIX"))
}

/// SHIPS_BOT5_SOFT_SECTOR=1 (A/B): search SOFT_SECTOR_WIDEN sector widths past each edge, preferring the midline.
fn soft_sector_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SHIPS_BOT5_SOFT_SECTOR").is_ok_and(|v| v == "1"))
}
const SOFT_SECTOR_WIDEN: f32 = 1.0;

/// SHIPS_BOT5_SPREAD=1 (A/B): no hard column on stations; crossfire around the anchor, ally spacing and a capped midline pull spread us.
pub(super) fn spread_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("SHIPS_BOT5_SPREAD").is_ok_and(|v| v == "1"))
}

/// SHIPS_BOT5_STATION_WALK=0 (A/B): a station failing its crossfire walk is dropped, not walked toward us; no sitting.
pub(super) fn station_walk_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("SHIPS_BOT5_STATION_WALK"))
}

/// SHIPS_BOT5_COLUMNS=0: no column gate (A/B); SHIPS_BOT5_COLUMNS_OFF: the comma list of teams without one.
fn columns_on(team: i32) -> bool {
    static ON: std::sync::OnceLock<(bool, Vec<i32>)> = std::sync::OnceLock::new();
    let (all, off) = ON.get_or_init(|| (env_on("SHIPS_BOT5_COLUMNS"), std::env::var("SHIPS_BOT5_COLUMNS_OFF").unwrap_or_default()
        .split(',').filter_map(|t| t.trim().parse().ok()).collect()));
    *all && !off.contains(&team)
}

/// SHIPS_BOT5_RAM=0: cover legs end on the navigator's water braking (A/B); SHIPS_BOT5_RAM_OFF: the comma list of teams without.
fn ram_on(team: i32) -> bool {
    static ON: std::sync::OnceLock<(bool, Vec<i32>)> = std::sync::OnceLock::new();
    let (all, off) = ON.get_or_init(|| (env_on("SHIPS_BOT5_RAM"), std::env::var("SHIPS_BOT5_RAM_OFF").unwrap_or_default()
        .split(',').filter_map(|t| t.trim().parse().ok()).collect()));
    *all && !off.contains(&team)
}

/// SHIPS_BOT5_BOUNCE=0 / SHIPS_BOT5_BOUNCE_OFF=<teams> (A/B): no navigator plans through end-on touches of land.
fn bounce_on(team: i32) -> bool {
    static ON: std::sync::OnceLock<(bool, Vec<i32>)> = std::sync::OnceLock::new();
    let (all, off) = ON.get_or_init(|| (env_on("SHIPS_BOT5_BOUNCE"), std::env::var("SHIPS_BOT5_BOUNCE_OFF").unwrap_or_default()
        .split(',').filter_map(|t| t.trim().parse().ok()).collect()));
    *all && !off.contains(&team)
}

/// SHIPS_BOT5_NAV_TRACE=<bot slots>: print those bots' steering searches.
fn nav_trace(slot: usize) -> bool {
    static ON: std::sync::OnceLock<Vec<usize>> = std::sync::OnceLock::new();
    ON.get_or_init(|| std::env::var("SHIPS_BOT5_NAV_TRACE").unwrap_or_default().split(',').filter_map(|t| t.trim().parse().ok()).collect()).contains(&slot)
}

/// SHIPS_BOT5_FRONT=0 (A/B): stations may lie past the nearest enemy that reaches them.
fn front_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("SHIPS_BOT5_FRONT"))
}

/// SHIPS_BOT5_SHELL_ATTR=0 (A/B): every enemy shell landing near us counts as fired at us, not only those landing nearest us.
fn shell_attr_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_on("SHIPS_BOT5_SHELL_ATTR"))
}

/// SHIPS_BOT5_SEARCH_OFF=<teams> (A/B): the navigator steers by the old candidate list only.
fn search_on(team: i32) -> bool {
    static OFF: std::sync::OnceLock<Vec<i32>> = std::sync::OnceLock::new();
    !OFF.get_or_init(|| std::env::var("SHIPS_BOT5_SEARCH_OFF").unwrap_or_default()
        .split(',').filter_map(|t| t.trim().parse().ok()).collect()).contains(&team)
}

/// Off by default (A/B): SHIPS_BOT5_RAM_COMMIT holds the plan through a ram leg, SHIPS_BOT5_RAM_COAST prices coast
/// stations by braking saved, SHIPS_BOT5_RAM_POKE backs off the rock to fire, SHIPS_BOT5_RAM_SHADOW keeps a ram leg's
/// rest pose in the rock's shadow within enemy gun range.
fn ram_extra(k: &'static str) -> bool {
    static ON: std::sync::OnceLock<HashMap<&'static str, bool>> = std::sync::OnceLock::new();
    ON.get_or_init(|| ["SHIPS_BOT5_RAM_COMMIT", "SHIPS_BOT5_RAM_COAST", "SHIPS_BOT5_RAM_POKE", "SHIPS_BOT5_RAM_SHADOW"].into_iter()
        .map(|k| (k, std::env::var(k).is_ok_and(|v| v != "0"))).collect()).get(k).copied().unwrap_or(false)
}

fn ram_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SHIPS_BOT5_RAM_TRACE").is_some() || scan_trace())
}

const RAM_CHECK_S: f64 = 1.0;
/// After contact the hive may replan; until then it holds the cover plan the leg runs for.
const RAM_SETTLE_S: f64 = 10.0;
const POKE_STEP_M: f32 = 25.0;
const POKE_MAX_M: f32 = 800.0;
const POKE_TOL_M: f32 = 15.0;

#[derive(Clone, Copy, Debug)]
struct RamLeg {
    ram: ram::Ram,
    level: i32,
    at: f64,
    serial: u32,
    hit_at: Option<f64>,
    /// After contact: backed off the rock to here, still hidden at firing bloom, the target is shot over the island.
    poke: Option<Vector2>,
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
            n.draft = g("draft");
            if let Some(m) = self.map.as_mut() {
                m.bind_mut().ensure_ground(n.draft);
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
            spot_at: Vector2::INF,
            spot_dark: true,
            spot_standoff: 0.0,
            trade_band: None,
            trade_holds: HashMap::new(),
            chase: None,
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
            blocked_serial: 0,
            last_release: None,
            last_gate: "", why: [""; 3], lights: false, motion_next: 0.0, hunt_tried: HashMap::new(),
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
            role_since: 0.0, passive: false, column: None, sector_grow: 0.0, grow_dealt: 0,
            threats: HashMap::new(),
            dmg: None,
            probe: None,
            hull,
            mounts: mount_masks(cfg),
            gun_nodes: cfg.get("guns").and_then(|v| v.try_to::<AnyArray>().ok())
                .map_or_else(Vec::new, |a| a.iter_shared().filter_map(|g| g.try_to::<Gd<Node3D>>().ok()).collect()),
            tube_nodes: cfg.get("tubes").and_then(|v| v.try_to::<AnyArray>().ok())
                .map_or_else(Vec::new, |a| a.iter_shared().map(|g| g.try_to::<Gd<Node3D>>().ok()).collect()),
            traverse: g("traverse"),
            tube_traverse: g("tube_traverse"),
            duel: None,
            stance: Stance::default(),
            kite: None,
            kite_bands: Vec::new(),
            kite_thr: 4,
            fired_on_until: f64::NEG_INFINITY,
            osc: (0, 0.0, f64::NEG_INFINITY, 0),
            emerg: None,
            qexit: None,
            osc_log: Vec::new(),
            yield_at: f64::NEG_INFINITY,
            yield_land: false,
            blk_at: f64::NEG_INFINITY,
            ram: None,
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
            if let Some(k) = self.guns_dark(i).filter(|_| self.bots[i].cmd.fire) {
                self.bots[i].cmd.fire = false;
                self.bots[i].last_gate = k;
                *self.bots[i].gates.entry(k).or_default() += 1;
                self.tel.count(k);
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
            self.motion(i, now);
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

    /// 1 Hz: whether the ship lights anything, and seconds moving / still by class and lighting.
    fn motion(&mut self, i: usize, now: f64) {
        let b = &self.bots[i];
        let Some(me) = self.snap.get(b.ship_id).copied().filter(|s| s.alive) else { return };
        if now < b.motion_next {
            return;
        }
        let vis = self.vis.as_ref().map(|v| v.bind());
        let sees = |p: Vector2| vis.as_ref().is_none_or(|v| v.cell_of(me.p2()).zip(v.cell_of(p)).is_none_or(|(a, c)| v.visible_idx(a, c)));
        let lights = self.snap.enemies_of(me.team).filter(|e| e.seen)
            .any(|e| { let d = e.p2().distance_to(me.p2()); d <= me.force_spot || d <= e.conceal && sees(e.p2()) });
        drop(vis);
        let moving = me.speed().abs() > MOVING_SHARE * me.max_speed;
        let cls = match me.class { HullClass::Bb => 0, HullClass::Ca => 1, HullClass::Dd => 2, HullClass::Cv => 3 };
        self.tel.count(MOTION_KEYS[cls][moving as usize][lights as usize]);
        if me.class == HullClass::Dd && !moving && !lights && motion_trace_on() {
            let nav = b.nav.bind();
            godot_print!("still5 t={:.0} {} thr={} spd={:.1} st_d={:.0} hunt={:?} post={:?} stance={} hold={} why={} ns={:?} torp_ovr={} gate={} src={} reason={}",
                now, b.name, b.cmd.throttle, me.speed(), b.plan.map_or(-1.0, |p| p.station.distance_to(me.p2())), b.plan.map(|p| p.hunt),
                b.plan.map(|p| p.posture), b.stance.active, b.stance.holding, b.stance.why, nav.nav_state, nav.torpedo_override_active, b.last_gate, b.why[0], b.why[1]);
        }
        if me.class == HullClass::Dd && !moving && !lights {
            let smoke = b.smoke_fight.is_none() && now - b.smoked_at < b.inputs.smoke_hold_s as f64;
            let nav = b.nav.bind();
            self.tel.count(match b.plan {
                _ if smoke => "dd_still_dark_smoke",
                _ if b.dodge.active(now).is_some() => "dd_still_dark_dodge",
                _ if b.duel.is_some() => "dd_still_dark_duel",
                _ if nav.nav_state == NavState::Emergency => "dd_still_dark_emergency",
                None => "dd_still_dark_noplan",
                Some(p) if p.hunt => if p.station.distance_to(me.p2()) < p.hold_radius { "dd_still_dark_hunt_at" } else { "dd_still_dark_hunt_going" },
                Some(p) if p.station.distance_to(me.p2()) < p.hold_radius => match p.posture {
                    Posture::Engage => "dd_still_dark_engage_at", Posture::TorpRun => "dd_still_dark_torp_at", Posture::Disengage => "dd_still_dark_dis_at" },
                Some(p) => match p.posture {
                    Posture::Engage => "dd_still_dark_engage_going", Posture::TorpRun => "dd_still_dark_torp_going", Posture::Disengage => "dd_still_dark_dis_going" },
            });
        }
        let b = &mut self.bots[i];
        b.lights = lights;
        b.motion_next = now + 1.0;
        if let Some(p) = b.plan.filter(|p| p.hunt && !lights && p.station.distance_to(me.p2()) < p.hold_radius) {
            b.hunt_tried.insert(p.anchor_id.unwrap_or(0), (now, p.station));
            self.tel.count("hunt_reached_dark");
        }
    }

    /// Any ship under spot contract sails to its spot point. A torpedo boat lighting nothing sails at a belief: its
    /// torpedo target, then its gun target, then the nearest in its sector, then the nearest; none reached dark within
    /// HUNT_TRIED_S.
    fn hunt_target(&self, i: usize, me: &ShipState, en: &EnemyService, sector: Option<&HashSet<i64>>, now: f64) -> Option<(i64, Vector2, bool, bool)> {
        let b = &self.bots[i];
        if b.smoke_fight.is_some() {
            return None;
        }
        if let Some(id) = b.spot_for {
            return Some((id, b.spot_at, true, b.spot_dark));
        }
        if me.class != HullClass::Dd || b.lights || !me.torp_boat() || std::env::var("SHIPS_BOT5_DD_HUNT").is_ok_and(|v| v == "0") {
            return None;
        }
        let open = |id: i64, p: Vector2| b.hunt_tried.get(&id).is_none_or(|&(t, at)| now - t > HUNT_TRIED_S || p.distance_to(at) > HUNT_RETRY_MOVE_M);
        let ok: Vec<(i64, Vector2)> = en.tracks().filter(|t| t.ship.alive && open(t.ship.id, t.ship.p2())).map(|t| (t.ship.id, t.ship.p2())).collect();
        let near = |it: &mut dyn Iterator<Item = &(i64, Vector2)>| it.min_by(|a, c| a.1.distance_to(me.p2()).total_cmp(&c.1.distance_to(me.p2()))).copied();
        [b.torp_target, b.assign.target].into_iter().flatten().find_map(|id| ok.iter().find(|t| t.0 == id).copied())
            .or_else(|| near(&mut ok.iter().filter(|t| sector.is_some_and(|s| s.contains(&t.0)))))
            .or_else(|| near(&mut ok.iter()))
            .map(|(id, p)| (id, p, false, true))
    }

    fn update_beliefs(&mut self, now: f64) {
        let map = self.map.as_ref().map(|m| m.bind());
        let water = |p: Vector2| map.as_ref().is_none_or(|m| m.is_navigable_impl(p.x, p.y, LANE_CLEARANCE_M));
        let vis = self.vis.as_ref().map(|v| v.bind());
        let los = |a: Vector2, b: Vector2| vis.as_ref().is_none_or(|v| v.cell_of(a).zip(v.cell_of(b)).is_none_or(|(i, j)| v.visible_idx(i, j)));
        let bounds = map.as_ref().map(|m| (Vector2::new(m.min_x, m.min_z), Vector2::new(m.max_x, m.max_z)));
        let empty_contacts: HashMap<i64, enemies::ContactIn> = HashMap::new();
        for (&team, h) in self.teams.iter_mut() {
            if h.enemies.searched.is_none() {
                h.enemies.searched = bounds.map(|(lo, hi)| searched::Searched::new(lo, hi));
            }
            let contacts = self.contacts_in.get(&team).unwrap_or(&empty_contacts);
            if h.enemies.update(now, &self.snap, contacts, team, &water, &los) > 0 {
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
            .filter_map(|(i, b)| self.snap.get(b.ship_id).filter(|s| s.alive || b.role.is_some()).map(|s| Seat {
                idx: i, pos: s.p2(), hp: s.hp_frac, alive: s.alive, apt: b.apt.level, role: b.role, since: b.role_since,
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
        let losing = f.losing().filter(|_| passive_on());
        if losing.is_some() {
            self.tel.count("flank_passive_pass");
        }
        for b in self.bots.iter_mut().filter(|b| b.team == team) {
            b.passive = losing.is_some_and(|g| b.role == Some(Role::Flank(g)));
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
        self.seat_line(team, now);
        self.track_fire(team, now);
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
        self.match_spotters(team, &spot, now);
        self.ph[8] += us(t);
        self.teams.get_mut(&team).unwrap().pass = Some(Pass { order, next: 0, committed: Vec::with_capacity(n), spot });
        self.run_pass(team, now);
    }

    /// The battle line across the map, one column per living bot in lateral order.
    /// Who is shooting each enemy: a bot whose guns fired lately with its aim point on the enemy's believed position.
    fn track_fire(&mut self, team: i32, now: f64) {
        let Some(h) = self.teams.get(&team) else { return };
        let mut fire_on: HashMap<i64, Vec<(i64, f32)>> = HashMap::new();
        for b in self.bots.iter().filter(|b| b.team == team) {
            let Some(me) = self.snap.get(b.ship_id).filter(|s| s.alive) else { continue };
            let Some(aim) = self.aim_points.get(&me.id).filter(|a| a.x.is_finite()) else { continue };
            if now - me.fired_at as f64 > (me.reload as f64 * FIRING_RELOADS).max(FIRING_MIN_S) {
                continue;
            }
            let Some(t) = h.enemies.tracks().map(|t| &t.ship).min_by(|a, b| a.p2().distance_to(*aim).total_cmp(&b.p2().distance_to(*aim))) else { continue };
            if t.p2().distance_to(*aim) > AIM_MATCH_M {
                continue;
            }
            if let Some(r) = self.kill_rate(b, me, t, me.p2().distance_to(t.p2())).filter(|&r| r > 0.0) {
                fire_on.entry(t.id).or_default().push((me.id, r));
            }
        }
        self.teams.get_mut(&team).unwrap().fire_on = fire_on;
    }

    /// One fan per enemy flank, seating the bots that hold it.
    fn seat_line(&mut self, team: i32, now: f64) {
        let Some((lo, hi)) = self.map.as_ref().map(|m| { let m = m.bind(); (Vector2::new(m.min_x, m.min_z), Vector2::new(m.max_x, m.max_z)) }) else { return };
        let ships: Vec<(i64, Vector2, Option<Role>)> = self.bots.iter().filter(|b| b.team == team)
            .filter_map(|b| self.snap.get(b.ship_id).filter(|s| s.alive).map(|s| (s.id, s.p2(), b.role))).collect();
        let h = self.teams.get_mut(&team).unwrap();
        let Some(f) = h.flanks.as_mut() else { return };
        if scan_trace() {
            for b in self.bots.iter().filter(|b| b.team == team) {
                let (Some(p), Some((c, _))) = (b.plan, f.column(b.ship_id)) else { continue };
                if !c.contains(p.station) {
                    godot_print!("sect5 t={:.0} {} posture={:?} cover={} kite={} in_own={} own=({:.3},{:.3}) cur=({:.3},{:.3}) st_ang={:.3}", now, b.name, p.posture,
                        p.cover, p.kite, b.column.is_some_and(|o| o.contains(p.station)), b.column.map_or(0.0, |o| o.a0.to_degrees()),
                        b.column.map_or(0.0, |o| o.a1.to_degrees()), c.a0.to_degrees(), c.a1.to_degrees(), c.ang(p.station).to_degrees());
                }
            }
        }
        let fronts: Vec<Vec<(Vector2, f32)>> = f.groups.iter()
            .map(|g| g.ids.iter().filter_map(|id| h.enemies.track(*id)).map(|t| (t.pos(), t.weight())).collect()).collect();
        let spacing = f.spacing;
        for (g, grp) in f.groups.iter_mut().enumerate() {
            let mine: Vec<(i64, Vector2)> = ships.iter().filter(|s| s.2 == Some(Role::Flank(g))).map(|s| (s.0, s.1)).collect();
            if grp.line.is_none() {
                if mine.is_empty() || !grp.live() {
                    continue;
                }
                let own = mine.iter().fold(Vector2::ZERO, |a, s| a + s.1) / mine.len() as f32;
                grp.line = Some(line::Line::new(own, grp.centre, lo, hi));
            }
            let l = grp.line.as_mut().unwrap();
            l.seat(&mine);
            if now < l.next || !fan_on() || mine.is_empty() || fronts[g].is_empty() {
                continue;
            }
            l.next = now + line::UPDATE_S;
            let others: Vec<Vector2> = fronts.iter().enumerate().filter(|(k, _)| *k != g).flat_map(|(_, e)| e.iter().map(|x| x.0)).collect();
            let own: Vec<Vector2> = mine.iter().map(|s| s.1).collect();
            l.aim(&own, &fronts[g], spacing * (mine.len() as f32 - 1.0), &others);
            if scan_trace() {
                godot_print!("line5 t={:.0} team={} flank={} fwd=({:.2},{:.2}) r={:.0} w={:.0}/{:.0} span=({:.1},{:.1}) n={} enemies={}", now, team, g, l.fwd.x, l.fwd.y,
                    l.r, l.w, l.w_us, l.a0.to_degrees(), l.a1.to_degrees(), l.ids.len(), fronts[g].len());
            }
        }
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
        self.bots[i].aggression()
    }

    fn holds(&self, i: usize, team: i32, me: &snapshot::ShipState, spot: &HashMap<i64, SpotNeed>, theirs: &[Threat]) -> HashMap<i64, Hold> {
        let bot = &self.bots[i];
        let aggression = self.aggression(i);
        let field = &self.teams[&team].field;
        let en = &self.teams[&team].enemies;
        let k_in = self.calib.k_in(me.class);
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
            let k_out = self.calib.k_out(me.class, e.class);
            let us = trade::Side { ship: me, fire: ours.as_ref(), k: k_out, hp: my_hp };
            let them = trade::Side { ship: e, fire: theirs.iter().find(|t| t.fire.ship.id == id).map(|t| &t.fire), k: k_in,
                hp: (e.hp_frac * e.hp_max).max(1.0) };
            let lit_by_other = spot.get(&id).is_some_and(|n| n.lit_by.iter().any(|&l| l != me.id));
            let sight = (!lit_by_other && !me.torp_boat() && e.conceal > 0.0)
                .then(|| (e.conceal.max(bot.inputs.active_spot) - CHASE_INSET_M).max(trade::POINT_BLANK_M))
                .filter(|&cap| me.class == HullClass::Dd || trade::torp_salvo(e, me, cap) < 0.35 * my_hp);
            let t = trade::desired(&us, &them, me.hp_frac, aggression, budget, sight);
            let chase = sight.is_some_and(|cap| t.desire == trade::Desire::Win && t.band.1 <= cap + 1.0);
            let brawl = bot.brawler && crossfire <= BRAWL_CROSSFIRE;
            let (lo, hi) = if brawl { (0.0, trade::BRAWL_RANGE_M.min(t.range)) }
                else if me.torp_boat() && sector_fix_on() { (t.band.0, t.band.1.max(me.gun_range.min(me.torp_range))) } else { t.band };
            out.insert(id, Hold { trade: t, band: (lo, hi), ring: if brawl || !e.threatens() { 0.0 } else { (lo - RING_IN_M).max(0.0) }, chase });
        }
        out
    }

    fn sector_cells(&self, column: Option<line::Column>, clearance: f32) -> Vec<Vector2> {
        let (Some(vis), Some(feats)) = (self.vis.as_ref().map(|v| v.bind()), &self.features) else { return Vec::new() };
        feats.lattice.iter().map(|&k| k as usize).filter(|&k| vis.sdf_c[k] >= clearance).map(|k| vis.centres[k])
            .filter(|&p| column.is_none_or(|c| c.contains(p))).collect()
    }

    /// Enemies with a lattice cell in our sector the station scan could hold on them: in band and gun range, our matrix
    /// hits them (a gunboat DD also sees them), clear of land and of every ring.
    fn sector_targets(&self, team: i32, me: &ShipState, c: line::Column, holds: &HashMap<i64, Hold>, clearance: f32) -> (HashSet<i64>, usize) {
        let (mut out, mut unbuilt) = (HashSet::new(), 0);
        let (Some(vis), Some(feats), Some(own)) = (self.vis.as_ref().map(|v| v.bind()), &self.features, self.matrices.get(&me.id)) else { return (out, 0) };
        let needs_los = me.class == HullClass::Dd && !me.torp_boat();
        let (field, en) = (&self.teams[&team].field, &self.teams[&team].enemies);
        let rings: Vec<(i64, Vector2, f32, Option<&[std::sync::atomic::AtomicU64]>)> = field.sources.iter()
            .filter(|s| en.ship(s.id).is_some_and(|e| e.threatens()))
            .filter_map(|s| Some((s.id, s.at, (holds.get(&s.id)?.ring - s.spread).max(0.0), self.matrices.get(&s.id).and_then(|m| m.row(s.cell)))))
            .filter(|r| r.2 > 0.0).collect();
        let ringed = |k: usize, p: Vector2, only: Option<i64>| rings.iter().any(|&(id, at, r, row)| only.is_none_or(|o| o == id)
            && at.distance_squared_to(p) < r * r
            && row.is_none_or(|w| w[k / 64].load(std::sync::atomic::Ordering::Relaxed) >> (k % 64) & 1 != 0));
        let in_sector: Vec<usize> = feats.lattice.iter().map(|&k| k as usize)
            .filter(|&k| vis.sdf_c[k] >= clearance && c.contains(vis.centres[k])).collect();
        for s in field.sources.iter().filter(|s| !s.ahead) {
            let Some(h) = holds.get(&s.id) else { continue };
            let Some(col) = own.col(s.cell) else { unbuilt += 1; continue };
            let (lo, hi) = (h.band.0, h.band.1.min(me.gun_range));
            let (lo2, hi2) = (lo * lo, hi * hi);
            let only = h.chase.then_some(s.id);
            if in_sector.iter().copied().any(|k| {
                let p = vis.centres[k];
                let d2 = p.distance_squared_to(s.at);
                d2 >= lo2 && d2 <= hi2 && field::has(&col, k) && (!needs_los || vis.visible_idx(k, s.cell))
                    && !ringed(k, p, only)
            }) {
                out.insert(s.id);
            }
        }
        (out, unbuilt)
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
                    let k = self.calib.k_out(a.class, e.class);
                    n.fire.push((a.id, w * f.mean_at(d) * k * s.weight / hp));
                }
            }
        }
        out
    }

    /// Resolves the pass's bots in order until REPLANS_PER_FRAME of them re-planned; the rest wait for the next frame.
    /// Every station a bot may take lies in its column of the battle line.
    fn run_pass(&mut self, team: i32, now: f64) {
        let Some(mut p) = self.teams.get_mut(&team).and_then(|h| h.pass.take()) else { return };
        let t_pass = std::time::Instant::now();
        let mut scan_us = 0u32;
        let store = self.store.clone();
        let time_mult = self.time_mult;
        let mut replans = 0u32;
        while p.next < p.order.len() && replans < REPLANS_PER_FRAME {
            let i = p.order[p.next];
            p.next += 1;
            let snap = &self.snap;
            let Some(me) = snap.get(self.bots[i].ship_id).filter(|s| s.alive) else { continue };
            let col = self.teams[&team].flanks.as_ref().filter(|_| columns_on(team)).and_then(|f| f.column(me.id));
            let b = &mut self.bots[i];
            if let Some((_, dealt)) = col.filter(|c| c.1 != b.grow_dealt) {
                (b.sector_grow, b.grow_dealt) = (0.0, dealt);
            }
            let sector = col.map(|(c, _)| c.with_margin(c.margin + b.sector_grow));
            let (column, prefer) = if spread_on() { (None, sector) }
                else if soft_sector_on() { (sector.map(|c| c.widened(SOFT_SECTOR_WIDEN)), sector) } else { (sector, None) };
            // Torpedo runs keep the sector.
            self.bots[i].column = if spread_on() { sector } else { column };
            let base_threats = {
                let h = &self.teams[&team];
                let bot = &self.bots[i];
                [false, true].map(|ahead| threats_of(&h.field, bot, &h.enemies, &self.curves, &self.matrices, &mut Vec::new(), ahead))
            };
            let holds = self.holds(i, team, me, &p.spot, &base_threats[0]);
            {
                let th = &mut self.bots[i].trade_holds;
                th.clear();
                for (&id, h) in &holds {
                    th.insert(id, (h.band.0, h.trade.range, h.ring));
                }
            }
            let focus = self.focus_of(i, team, now);
            let (danger, _) = self.danger(i, team, &p.spot, &focus, now, &base_threats[0], &base_threats[1]);
            let engage_r = smoothed_engagement_range(&mut self.bots[i], me, engagement_range(me, danger.threat), now);
            let bands: HashMap<i64, (f32, f32)> = holds.iter().map(|(&id, h)| (id, h.band)).collect();
            let clearance = self.bots[i].nav.bind().get_ship_clearance();
            let (sector_targets, unbuilt) = column.filter(|_| sector_fix_on()).map_or((None, 0), |c| { let (s, u) = self.sector_targets(team, me, c, &holds, clearance); (Some(s), u) });
            let sector_cells = if me.torp_boat() { self.sector_cells(self.bots[i].column, clearance) } else { Vec::new() };
            let allies: Vec<(Vector2, f32, Option<Vector2>)> = if !spread_on() { Vec::new() } else {
                self.snap.allies_of(team).filter(|a| a.alive && a.id != me.id).map(|a| {
                    let st = self.bots.iter().find(|b| b.ship_id == a.id).and_then(|b| b.plan)
                        .filter(|p| p.posture == hive::Posture::Engage && !p.kite).map(|p| p.station);
                    (st.unwrap_or(a.p2()), a.gun_range, st)
                }).collect()
            };
            let en = &self.teams[&team].enemies;
            let bot = &self.bots[i];
            let threat_axis = self.threat_axis(i, team, now);
            let fired_on = now < bot.fired_on_until || en.tracks().any(|t| bot.reads.on_us(t.ship.id, now, t.ship.reload as f64 * ON_US_RELOADS));
            let smoke_hold = bot.smoke_fight.is_none() && now - bot.smoked_at < bot.inputs.smoke_hold_s as f64;
            let smoke_run = smoke_hold && self.smoke_closing(me, now);
            if smoke_run && !danger.ttd.is_finite() {
                self.tel.count("smoke_run_unthreatened");
            }
            let was_kite = bot.plan.is_some_and(|p| p.posture == hive::Posture::Engage && p.kite);
            let (kite_axis, kite_bands) = if me.seen || fired_on {
                let mut urgent = Vector2::ZERO;
                let mut hold = Vector2::ZERO;
                let mut kbands = Vec::new();
                for s in self.teams[&team].field.sources.iter().filter(|s| !s.ahead && !s.presumed) {
                    let Some(h) = holds.get(&s.id).filter(|h| h.ring > 0.0) else { continue };
                    let d = s.at.distance_to(me.p2());
                    let hi = h.band.1.max(h.band.0 + RING_IN_M);
                    let desired = h.trade.range.max(h.band.0 + RING_IN_M).min(hi);
                    if d < h.band.0 {
                        urgent += (me.p2() - s.at).normalized_or_zero();
                        kbands.push((s.id, desired, hi));
                    } else if was_kite && d < hi {
                        hold += (me.p2() - s.at).normalized_or_zero();
                        kbands.push((s.id, desired, hi));
                    }
                }
                let away = if urgent.length() > 1e-3 { urgent } else { hold };
                ((away.length() > 1e-3).then(|| away.x.atan2(away.y)), kbands)
            } else {
                (None, Vec::new())
            };
            let m = Member { threat_axis, fired_on, me, engage_r, aggression: self.aggression(i), apt: bot.apt, plan: bot.plan, assign: bot.assign,
                blocked_s: bot.blocked_s, torp: bot.torp.map(|t| (t.range, bot.inputs.torp_ready > 0)), flank: None, danger,
                bands: bands.clone(), brawl: false, kite_axis, under_fire: now < bot.fired_on_until, pinned: bot.pinned, brawler: bot.brawler,
                crossfire: 0.0, bounds: self.map.as_ref().map(|m| { let m = m.bind(); (Vector2::new(m.min_x, m.min_z), Vector2::new(m.max_x, m.max_z)) }),
                cover_ok: me.class != HullClass::Dd, spot_dd: false, spot_for: None, spot_lights: false, torp_target: bot.torp_target,
                hunt: self.hunt_target(i, me, en, sector_targets.as_ref(), now),
                smoke_hold, smoke_run, smoke_fight: bot.smoke_fight, column, prefer, sector_targets, sector_cells,
                dueling: bot.duel.is_some_and(|d| d.dueling()),
                ram_commit: ram_extra("SHIPS_BOT5_RAM_COMMIT") && bot.ram.is_some_and(|r| r.poke.is_some() || r.hit_at.is_none_or(|h| now - h < RAM_SETTLE_S)) };
            self.bots[i].danger = danger;
            let bot = &self.bots[i];
            let live = &self.live;
            let gun = &bot.gun;
            let mut ev = |t: &snapshot::ShipState| -> Option<f32> {
                let s = store.as_ref()?;
                let l = live.get(&t.id).cloned().unwrap_or_default();
                let tof = gun.flight_time(me.pos, t.pos, time_mult).unwrap_or(0.0);
                (0..2).filter_map(|a| gun.best(s, me, t, &l, a, tof)).map(|b| b.value).reduce(f32::max)
            };
            let (shots, island) = (&self.shots, self.island.as_ref());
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
            let k_out_of = |e: &ShipState| self.calib.k_out(me.class, e.class);
            let vis = self.vis.as_ref().map(|v| v.bind());
            let mut scan_tel: Vec<&'static str> = Vec::new();
            let my_hp = (me.hp_frac * me.hp_max).max(1.0);
            let k_in = self.calib.k_in(me.class);
            let rings: Vec<(i64, Vector2, f32)> = base_threats[0].iter()
                .filter(|t| t.fire.ship.threatens()).map(|t| (t.fire.ship.id, t.at, holds.get(&t.fire.ship.id).map_or(0.0, |h| (h.ring - t.spread).max(0.0)))).collect();
            let scan_threats = {
                let mut threats = base_threats;
                let lit: Vec<&ShipState> = snap.allies_of(team).filter(|a| a.alive && a.seen && a.id != me.id).collect();
                for t in threats.iter_mut().flatten() {
                    t.aim = aim_share(snap, team, me, t.at, t.range);
                    let near = lit.iter().min_by(|a, b| a.p2().distance_squared_to(t.at).total_cmp(&b.p2().distance_squared_to(t.at)));
                    (t.front, t.front_hp) = near.map_or((f32::INFINITY, 0.0), |a| {
                        let ratio = my_hp / (a.hp_frac * a.hp_max).max(1.0);
                        (a.p2().distance_to(t.at), if a.hp_frac > 0.0 && ratio > 1.0 { ratio } else { 0.0 })
                    });
                    t.aggro = if bot.reads.on_us(t.fire.ship.id, now, t.fire.ship.reload as f64 * ON_US_RELOADS) { 1.0 }
                        else { 1.0 / (1 + lit.iter().filter(|a| a.p2().distance_squared_to(t.at) <= t.range * t.range).count()) as f32 };
                    t.focus = focus.get(&t.fire.ship.id).copied().flatten();
                    t.ring = holds.get(&t.fire.ship.id).map_or(0.0, |h| (h.ring - t.spread).max(0.0));
                }
                for ts in threats.iter_mut() {
                    ts.retain(|t| t.fire.ship.threatens());
                }
                threats
            };
            let mut refuted: Vec<Vector2> = Vec::new();
            let mut scan = |req: &station::Req| -> Option<station::Found> {
                let ts = std::time::Instant::now();
                let (Some(lay), Some(vis), Some(feats)) = (&self.layout, &vis, &self.features) else { return None };
                let threats = scan_threats.clone();
                let own = matrices.get(&me.id);
                let list = &field.sources;
                let foes: Vec<station::Foe> = by_id(list).into_iter().filter_map(|(id, now_i, ahead_i)| {
                    let e = en.ship(id)?;
                    let fire = fire_of(curves, me, e, bot.gun.pairs.get(&id).map(|q| &q.keys))?;
                    let pos = |i: usize| {
                        let s = &list[i];
                        station::Pos { at: if req.target == Some(id) && !s.ahead { req.aim.unwrap_or(s.at) } else { s.at }, cell: s.cell, col: own.and_then(|m| m.col(s.cell)) }
                    };
                    let spot = p.spot.get(&id).filter(|n| !n.lit_by.iter().any(|&l| l != me.id))
                        .map_or(0.0, |n| n.fire.iter().filter(|f| f.0 != me.id).map(|f| f.1).sum());
                    Some(station::Foe { hp: (fire.ship.hp_frac * fire.ship.hp_max).max(1.0), k_out: k_out_of(e) * list[now_i].weight,
                        primary: req.target == Some(id), spot, band: bands.get(&id).copied().unwrap_or((req.lo, req.hi)), must: false,
                        chase: holds.get(&id).is_some_and(|h| h.chase), at: [pos(now_i), pos(ahead_i)], fire })
                }).collect();
                let aims: Vec<(Vector2, Arc<[u64]>)> = if req.hide.is_some() && foes.is_empty() {
                    field.sources.iter().filter(|g| !g.ahead && !g.seen).map(|g| g.at)
                        .filter_map(|q| Some((q, own?.col(vis.cell_of(q)?)?))).collect()
                } else {
                    Vec::new()
                };
                let sc = Scan { lay, vis, feats, foes, threats, seen: Default::default(), single_cell: req.only.is_some(), shot: &field.shot, field, island: self.island.as_ref(), arc: bot.flight, nav_ok: &nav_ok,
                    land: &land, aims, route: Default::default(), moved: Default::default(), window: Default::default(), route_tree: Default::default(), transit_acc: Default::default(), shadow: Default::default(), no_escape: Default::default(), escape: escape_on(bot.team), dark_backed: dark_backed_on(bot.team), why: Default::default(), my: me.p2(),
                    speed: me.max_speed, conceal: me.conceal, clearance, length: me.length, brake: if ram_on(bot.team) && ram_extra("SHIPS_BOT5_RAM_COAST") && me.class != HullClass::Dd { ram::brake_m(&bot.hull) } else { 0.0 }, turn_radius: me.turn_radius, risk: bot.risk(), reach: me.gun_range, my_hp,
                    k_in, mates: allies.iter().filter(|a| a.0.distance_to(req.anchor) <= a.1).map(|a| a.0).collect(),
                    taken: allies.iter().filter_map(|a| a.2).collect(),
                    front: column.filter(|_| front_on()).map(|c| (c.centre, -c.back.rotated(0.5 * (c.a0 + c.a1)))), column, prefer, dark_ok: me.class == HullClass::Dd,
                    needs_los: me.class == HullClass::Dd && !me.torp_boat(), allies: None };
                let aim = req.aim.unwrap_or(req.anchor);
                let f = if let Some(a) = &req.hide {
                    let mut a = a.clone();
                    a.exclude.extend(bot.cover_blocked.iter().map(|&(q, _)| (q, cover::BLOCK_M)));
                    let mut cd = cover::CoverDiag::default();
                    let hit = match req.only {
                        Some(q) => sc.cover_eval(&a, q).ok().map(|(h, shot, soft)| (h, shot, soft)),
                        None => sc.cover(&a, &mut cd).map(|h| (h, true, None)),
                    };
                    refuted.extend(cd.refuted.iter().copied());
                    if cd.ram {
                        scan_tel.push("cover_ram");
                    }
                    if cd.dark_backed {
                        scan_tel.push("cover_dark_backed");
                    }
                    if cd.ram_lit.get() {
                        scan_tel.push("cover_ram_lit");
                    }
                    hit.map(|(h, shot, soft)| station::Found { station: h.station, shot, value: 0.0, exposure: 0.0, net: 0.0,
                        dark: !a.offense && !h.shielded, negative: false, candidates: cd.cells, kite: false, deep: h.deep, targets: h.targets, soft, route: h.route, sit: false })
                } else {
                    let f = sc.run(req, &mut |q| shot(q, aim), None);
                    scan_tel.extend(sc.why.take());
                    if let Some(x) = f.filter(|_| scan_trace() && req.only.is_none() && !req.escape) {
                        godot_print!("pick5 t={:.0} {} st=({:.0},{:.0}) tgt={:?} anchor_d={:.0} value={:.3} exp={:.3} net={:.3} neg={} dark={} n={} sit={} {}", now, bot.name,
                            x.station.x, x.station.y, req.target, x.station.distance_to(req.anchor), x.value, x.exposure, x.net, x.negative, x.dark, x.candidates, x.sit,
                            sc.explain(x.station, x.dark));
                    }
                    f
                };
                scan_us += ts.elapsed().as_micros() as u32;
                f
            };
            let torp_speed = bot.torp.map_or(1.0, |t| t.speed.max(1.0));
            let mut lane = |st: Vector2, t: &ShipState| -> bool {
                let Some(m) = &map else { return false };
                let to = t.p2() + Vector2::new(t.vel.x, t.vel.z) * (st.distance_to(t.p2()) / torp_speed);
                let short = to - (to - st).normalized_or_zero() * TORP_LANE_SPARE_M;
                m.is_navigable_impl(st.x, st.y, clearance) && !m.raycast_internal(st, short, torpedo::SHELF_M).hit
            };
            let mut no_spot = |_: &mut spot::SpotState, _: Vector2| None;
            let (plan, assign, reason) = hive::resolve(&m, en, &p.committed, now, &mut ev, &mut |a, b| shot(a, b), &mut scan, &mut no_spot, &mut lane);
            drop(scan);
            drop(vis);
            drop(map);
            drop(nav);
            self.bots[i].why = [assign.source.unwrap_or(""), reason.unwrap_or(""), assign.run_decline.unwrap_or("")];
            let needs_los = me.class == HullClass::Dd && !me.torp_boat();
            if plan.is_none() && needs_los && column.is_some() && sector_fix_on() && scan_tel.contains(&"sub_los") && self.bots[i].sector_grow < SECTOR_GROW_MAX_M {
                self.bots[i].sector_grow = (self.bots[i].sector_grow + SECTOR_GROW_STEP_M).min(SECTOR_GROW_MAX_M);
                self.tel.count("sector_grow");
            }
            if let (Some(c), Some(p)) = (sector, plan.filter(|p| p.posture == hive::Posture::Engage && !p.kite)) {
                self.tel.count(if c.contains(p.station) { "station_in_sector" } else { "station_out_sector" });
            }
            if scan_trace() && plan.is_none() {
                godot_print!("nost5 t={:.0} {} gun={:.0} torp={:.0} tgt={} bands={:?} why={:?}", now, self.bots[i].name, me.gun_range, me.torp_range, assign.target.is_some(), bands.values().map(|b| (b.0 as i32, b.1 as i32)).collect::<Vec<_>>(), scan_tel);
            }
            for k in assign.run_decline.into_iter().chain(assign.source).chain(assign.pick).chain(std::iter::repeat_n("sector_col_unbuilt", unbuilt)).chain(scan_tel) {
                self.tel.count(k);
            }
            if scan_trace() {
                let hb: Vec<(i32, i32, i32, u8)> = holds.values().map(|h| (h.band.0 as i32, h.trade.range as i32, h.band.1 as i32, h.trade.desire as u8)).collect();
                godot_print!("pass5 t={:.0} {} id={} my=({:.0},{:.0}) col={:?} st_u={:?} my_u={:?} st={:?} src={:?} reason={:?} posture={:?} threat={:.2} ttd={:.0} ttw={:?} seen={} shelled={} hb={:?} kthr={}", now,
                    self.bots[i].name, me.id, me.pos.x, me.pos.z, column.map(|c| ((c.a0.to_degrees() * 1000.0) as i32, (c.a1.to_degrees() * 1000.0) as i32)),
                    column.zip(plan).map(|(c, p)| (c.ang(p.station).to_degrees() * 1000.0) as i32), column.map(|c| (c.ang(me.p2()).to_degrees() * 1000.0) as i32),
                    plan.map(|p| (p.station.x as i32, p.station.y as i32)), assign.source, reason, plan.map(|p| p.posture), danger.threat, danger.ttd, danger.ttw.map(|w| w as i32), me.seen, now < self.bots[i].fired_on_until, hb, self.bots[i].kite_thr);
            }
            if let Some(r) = reason {
                self.tel.release(r);
                if let (Some(o), Some(n)) = (m.plan, plan) {
                    self.tel.shift(r, o.station.distance_to(n.station), o.anchor.distance_to(n.anchor), o.station.distance_to(me.p2()));
                }
            }
            let sight = me.conceal + (me.conceal * (snapshot::SPOT_SAFE - 1.0)).min(SPOT_MARGIN_MAX_M);
            let sight_walls: Vec<(Vector2, f32, f32)> = if plan.is_some_and(|p| stealthy(p, me)) {
                en.tracks().filter(|t| t.know != enemies::Know::Never).map(|t| (t.ship.p2(), sight.max(t.ship.sensor_reach()), t.ship.sensor_reach())).collect()
            } else { Vec::new() };
            let spot_wall = plan.filter(|p| p.hunt).and_then(|p| p.anchor_id)
                .filter(|&id| self.bots[i].spot_for == Some(id) && self.bots[i].spot_standoff > 0.0)
                .and_then(|id| en.ship(id).map(|e| (e.p2(), self.bots[i].spot_standoff, e.sensor_reach())));
            let bot = &mut self.bots[i];
            if let Some(r) = reason {
                bot.last_release = Some((r, now));
            }
            bot.hp_at_pass = me.hp_frac;
            bot.assign = assign;
            let chase_target = assign.target.or_else(|| plan.and_then(|p| p.anchor_id));
            bot.chase = chase_target.and_then(|id| holds.get(&id).filter(|h| h.chase).map(|h| (id, h.band.0, h.band.1)));
            if plan.is_some_and(|p| p.posture == hive::Posture::Engage && p.kite) {
                bot.kite_bands = kite_bands;
            } else {
                bot.kite_bands.clear();
                bot.kite_thr = 4;
            }
            bot.rings = rings.iter().filter(|r| r.2 > 0.0).map(|&(_, at, r)| (at, r)).collect();
            let cb = &mut bot.cover_blocked;
            cb.retain(|b| now < b.1);
            cb.extend(refuted.iter().chain(&assign.cover.block).map(|&q| (q, now + COVER_BLOCK_TTL_S)));
            if let Some(st) = plan.map(|p| p.station) {
                let short = |at: Vector2, r: f32| r.min(at.distance_to(st) - WALL_SHORT_M).max(0.0);
                let chase_id = bot.chase.map(|c| c.0);
                let mut walls: Vec<(Vector2, f32, f32)> = rings.iter()
                    .filter(|&&(id, _, _)| chase_id.is_none_or(|c| c == id))
                    .map(|&(_, at, r)| (at, short(at, r), 0.0)).filter(|w| w.1 > 0.0).collect();
                walls.extend(sight_walls.iter().map(|&(at, r, f)| (at, short(at, r), f)).filter(|w| w.1 > 0.0));
                if let Some((at, r, f)) = spot_wall {
                    let sr = short(at, r);
                    if sr > 0.0 {
                        walls.push((at, sr, f));
                    }
                }
                if walls.len() != bot.walls.len() || walls.iter().zip(&bot.walls).any(|(a, b)| a.0.distance_to(b.0) > WALL_MOVE_M || (a.1 - b.1).abs() > WALL_MOVE_M) {
                    bot.walls = walls;
                    bot.walls_new = true;
                }
            }
            if let Some(mut pl) = plan {
                if reason.is_some() {
                    self.bots[i].serial += 1;
                    if !pl.shot {
                        pl.station = self.valid_station(i, me.p2(), pl.station);
                    }
                }
                pl.serial = self.bots[i].serial;
                self.bots[i].plan = Some(pl);
            }
            p.committed.push(Committed { target: assign.target, clear: assign.clear });
            replans += reason.is_some() as u32;
        }
        self.ph[7] += scan_us;
        self.ph[6] += us(t_pass).saturating_sub(scan_us);
        if p.next < p.order.len() {
            self.tel.count("hive_pass_resumed");
            self.teams.get_mut(&team).unwrap().pass = Some(p);
        }
    }

    /// Surface-ship spot contracts: planes on task and allies already lighting an enemy (now or from their held station)
    /// cover it; the rest go greedily to the (ship, enemy) pair whose spot point unlocks the most fire for the least
    /// exposure and opportunity cost. A held contract keeps SPOT_KEEP_SHARE.
    fn match_spotters(&mut self, team: i32, spot: &HashMap<i64, SpotNeed>, now: f64) {
        struct Cand { i: usize, id: i64, p: Vector2, score: f32, dark: bool, standoff: f32 }
        let (Some(vis), Some(feats)) = (&self.vis, &self.features) else { return };
        let vis = vis.bind();
        let (field, en) = (&self.teams[&team].field, &self.teams[&team].enemies);
        let mates: Vec<usize> = (0..self.bots.len()).filter(|&i| self.bots[i].team == team
            && self.snap.get(self.bots[i].ship_id).is_some_and(|s| s.alive && s.class != HullClass::Cv)).collect();
        let last_alive = mates.len() == 1;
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
                    .filter_map(|b| b.plan.filter(|p| p.posture != Posture::Disengage && !p.hunt)).any(|p| sees(p.station, s, e))
        }).map(|(s, _)| s.id).collect();
        let mut cands: Vec<Cand> = Vec::new();
        if foes.iter().any(|(s, _)| !covered.contains(&s.id)) {
            for &i in &mates {
                let b = &self.bots[i];
                let Some(me) = self.snap.get(b.ship_id) else { continue };
                let solo_lighting = spot.iter().any(|(&id, n)| b.spot_for != Some(id) && n.lit_by.len() == 1 && n.lit_by[0] == me.id);
                if b.plan.is_some_and(|p| p.posture == Posture::Disengage) || b.smoke_fight.is_some()
                        || (!me.torp_boat() && solo_lighting) {
                    continue;
                }
                let my = me.p2();
                let col = self.teams[&team].flanks.as_ref().filter(|_| columns_on(team)).and_then(|f| f.column(me.id))
                    .map(|(c, _)| c.with_margin(c.margin + b.sector_grow).widened(SPOT_COLUMN_WIDEN));
                let clearance = b.nav.bind().get_ship_clearance();
                let cells: Vec<(usize, Vector2)> = feats.lattice.iter().map(|&k| k as usize)
                    .filter(|&k| vis.sdf_c[k] >= clearance)
                    .map(|k| (k, vis.centres[k]))
                    .filter(|&(_, p)| col.is_none_or(|c| c.contains(p))).collect();
                let my_hp = (me.hp_frac * me.hp_max).max(1.0);
                let k_in = self.calib.k_in(me.class);
                let dark_r = me.conceal + (me.conceal * (snapshot::SPOT_SAFE - 1.0)).min(SPOT_MARGIN_MAX_M);
                let busy = if me.class == HullClass::Dd { 0.0 } else {
                    b.assign.target
                        .filter(|&tid| en.live_ship(tid).is_some_and(|t| t.p2().distance_to(my) <= me.gun_range))
                        .and_then(|tid| spot.get(&tid))
                        .and_then(|n| n.fire.iter().find(|f| f.0 == me.id).map(|f| f.1))
                        .unwrap_or(0.0)
                };
                let shooters: Vec<(Vector2, usize, f32, &ShipState, Fire)> = foes.iter()
                    .filter_map(|(s, e)| Some((s.at, s.cell, s.weight, *e, fire_of(&self.curves, e, e, b.threats.get(&s.id))?))).collect();
                let lit = |q: Vector2| shooters.iter().any(|f| {
                    let r = dark_r.max(f.3.sensor_reach());
                    f.0.distance_squared_to(q) <= r * r
                });
                let tried_ttl = if last_alive { HUNT_TRIED_SOLO_S } else { HUNT_TRIED_S };
                for (s, e) in foes.iter().filter(|(s, _)| !covered.contains(&s.id) && b.chase.is_none_or(|c| c.0 == s.id)) {
                    let hi = (e.conceal - SPOT_INSET_M).max(0.0);
                    let others: f32 = spot.get(&s.id).map_or(0.0, |n| n.fire.iter().filter(|f| f.0 != me.id).map(|f| f.1).sum());
                    let (trade_lo, _trade_r, ring) = b.trade_holds.get(&s.id).copied().unwrap_or((0.0, 0.0, 0.0));
                    let no_brawl = !b.brawler && (ring > 0.0 || me.torp_boat() || !b.trade_holds.contains_key(&s.id));
                    let dark_floor = dark_r.max(e.sensor_reach());
                    let standoff_r = if !no_brawl {
                        e.sensor_reach()
                    } else if others > 0.0 && dark_floor <= hi {
                        dark_floor
                    } else if trade_lo > 0.0 {
                        dark_r.min(trade_lo).max(e.sensor_reach())
                    } else {
                        dark_floor
                    };
                    let lo = if standoff_r >= hi { (hi - SPOT_BAND_OUT_M).max(0.0) } else { standoff_r };
                    let arc_r = if no_brawl { standoff_r.min(hi) } else { 0.0 };
                    let my_off = my - s.at;
                    let d_me = my_off.length();
                    let prev_off = (b.spot_for == Some(s.id) && b.spot_at.is_finite()).then(|| b.spot_at - s.at).filter(|v| v.length_squared() > 1.0);
                    let lit_pen = if others > 0.0 || me.torp_boat() || trade_lo <= 0.0 || trade_lo >= dark_r { 20_000.0 } else { 2_500.0 };
                    let sail_d = |q: Vector2| -> f32 {
                        let dq = q.distance_to(s.at);
                        let mut d = if arc_r > 0.0 && d_me < arc_r + 500.0 && d_me > 1.0 {
                            let ang = my_off.angle_to(q - s.at).abs();
                            (dq - d_me).max(0.0) + arc_r * ang
                        } else {
                            let seg = q - my;
                            let len2 = seg.length_squared();
                            let base = len2.sqrt();
                            if arc_r > 0.0 && len2 > 1.0 {
                                let t = ((s.at - my).dot(seg) / len2).clamp(0.0, 1.0);
                                let closest = (my + seg * t).distance_to(s.at);
                                base + (arc_r - closest).max(0.0) * 2.0
                            } else {
                                base
                            }
                        };
                        if no_brawl && trade_lo > lo && trade_lo <= hi && dq < trade_lo {
                            d += (trade_lo - dq) * 0.5;
                        }
                        if let Some(po) = prev_off {
                            d += po.angle_to(q - s.at).abs() * SPOT_SIDE_HYST_M;
                            if q.distance_to(b.spot_at) <= SPOT_HYST_R_M {
                                d = (d - SPOT_HYST_BONUS_M).max(0.0);
                            }
                        }
                        d
                    };
                    let pick_in = |pool: &[(usize, Vector2)], lo_m: f32| {
                        let (lo2, hi2) = (lo_m * lo_m, hi.max(lo_m) * hi.max(lo_m));
                        pool.iter().copied()
                            .filter(|&(k, q)| {
                                let d2 = q.distance_squared_to(s.at);
                                d2 >= lo2 && d2 <= hi2 && vis.visible_idx(k, s.cell)
                            })
                            .map(|(_, q)| {
                                let is_lit = lit(q);
                                let sd = sail_d(q);
                                (is_lit, sd + if is_lit { lit_pen } else { 0.0 }, sd, q)
                            })
                            .min_by(|a, c| a.1.total_cmp(&c.1))
                            .map(|(is_lit, _, sd, q)| (is_lit, sd, q))
                    };
                    let pick = pick_in(&cells, lo)
                        .or_else(|| (lo > 0.0).then(|| pick_in(&cells, (lo - SPOT_BAND_RELAX_M).max(0.0))).flatten())
                        .or_else(|| (col.is_some() && (last_alive || others == 0.0)).then(|| {
                            let all: Vec<(usize, Vector2)> = feats.lattice.iter().map(|&k| k as usize)
                                .filter(|&k| vis.sdf_c[k] >= clearance).map(|k| (k, vis.centres[k])).collect();
                            pick_in(&all, lo).or_else(|| (lo > 0.0).then(|| pick_in(&all, (lo - SPOT_BAND_RELAX_M).max(0.0))).flatten())
                        }).flatten());
                    let Some((seen, sail, p)) = pick else { continue };
                    if b.hunt_tried.get(&s.id).is_some_and(|&(t, at)| now - t <= tried_ttl && p.distance_to(at) <= HUNT_RETRY_MOVE_M) {
                        continue;
                    }
                    let cost = if seen {
                        shooters.iter().map(|f| {
                            let d = f.0.distance_to(p);
                            let gun = if d <= f.3.gun_range { f.4.mean_at(d) * f.2 * k_in / my_hp } else { 0.0 };
                            let torp = trade::torp_rate(f.3, me, d, my_hp) * 60.0 * f.2;
                            gun + torp
                        }).sum::<f32>()
                    } else { 0.0 };
                    let own_at = |at: Vector2| {
                        let dp = at.distance_to(s.at);
                        if dp > me.gun_range { return 0.0; }
                        let hp = (e.hp_frac * e.hp_max).max(1.0);
                        fire_of(&self.curves, me, e, b.gun.pairs.get(&s.id).map(|q| &q.keys))
                            .map_or(0.0, |f| f.mean_at(dp) * self.calib.k_out(me.class, e.class) * s.weight / hp)
                    };
                    let own: f32 = if others == 0.0 && !s.seen {
                        spot.get(&s.id).and_then(|n| n.fire.iter().find(|f| f.0 == me.id).map(|f| f.1)).unwrap_or_else(|| own_at(p))
                    } else { 0.0 };
                    let value = if others > 0.0 { others } else { own };
                    let mut spot_dark = true;
                    if others > 0.0 && s.seen && !me.torp_boat() && d_me <= me.gun_range
                            && d_me >= arc_r - 500.0 && b.danger.threat < hive::REENGAGE_THREAT {
                        let own_now = own_at(my);
                        let my_k = vis.cell_of(my);
                        let bloom = me.conceal.max(me.gun_range);
                        let seen_firing = my_k.is_some_and(|k| shooters.iter().any(|f| {
                            let d = f.0.distance_to(my);
                            d <= f.3.sensor_reach() || d <= bloom && vis.visible_idx(k, f.1)
                        }));
                        let cost_lit = if seen_firing {
                            shooters.iter().filter(|f| {
                                let d = f.0.distance_to(my);
                                d <= f.3.gun_range && my_k.is_none_or(|k| vis.visible_idx(k, f.1))
                            }).map(|f| {
                                let d = f.0.distance_to(my);
                                f.4.mean_at(d) * f.2 * k_in / my_hp * aim_share(&self.snap, team, me, f.0, f.3.gun_range)
                            }).sum::<f32>()
                        } else { 0.0 };
                        if own_now > b.risk() * cost_lit && cost_lit < b.danger.safe_x {
                            spot_dark = false;
                        }
                    }
                    let keep = if b.spot_for == Some(s.id) { 1.0 + SPOT_KEEP_SHARE } else { 1.0 };
                    let busy_here = if b.assign.target == Some(s.id) { 0.0 } else { busy };
                    let net = value * keep - busy_here - b.risk() * cost;
                    let must_solo = last_alive && !s.seen && value > 0.0;
                    if net > 0.0 || must_solo {
                        let eff = if net > 0.0 { net } else { value.min(1e-3) };
                        let eta = sail / me.max_speed.max(1.0);
                        cands.push(Cand { i, id: s.id, p, score: eff / (1.0 + eta / 120.0), dark: spot_dark, standoff: arc_r });
                    }
                }
            }
        }
        cands.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut out: HashMap<usize, (i64, Vector2, bool, f32)> = HashMap::new();
        for c in cands {
            if out.contains_key(&c.i) || covered.contains(&c.id) {
                continue;
            }
            out.insert(c.i, (c.id, c.p, c.dark, c.standoff));
            covered.insert(c.id);
            for (s, e) in &foes {
                if sees(c.p, s, e) {
                    covered.insert(s.id);
                }
            }
        }
        let unmatched = foes.iter().filter(|(s, _)| !covered.contains(&s.id)).count();
        drop(vis);
        let mut contracts = HashMap::new();
        for &i in &mates {
            let b = &mut self.bots[i];
            let c = out.get(&i).copied();
            if let Some((id, _, dark, standoff)) = c {
                contracts.insert(id, b.ship_id);
                self.tel.count(if b.spot_for != Some(id) { "spot_contract_new" } else { "spot_contract_kept" });
                if !dark {
                    self.tel.count("kite_spot_gunboat");
                } else if standoff > 0.0 {
                    self.tel.count("kite_spot_dark");
                }
            }
            (b.spot_for, b.spot_at, b.spot_dark, b.spot_standoff) = c.map_or((None, Vector2::INF, true, 0.0), |(id, p, dark, st)| (Some(id), p, dark, st));
        }
        self.teams.get_mut(&team).unwrap().contracts = contracts;
        for _ in 0..unmatched {
            self.tel.count("spot_unmatched");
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
                let k = self.calib.k_out(me.class, e.class);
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
        let cells = if me.torp_boat() { self.sector_cells(b.column, b.nav.bind().get_ship_clearance()) } else { Vec::new() };
        let cands: Vec<torp_pick::Cand> = h.enemies.tracks().filter_map(|t| {
            let e = &t.ship;
            if me.torp_boat() && sector_fix_on() && !hive::torp_band(e, me, spec.range).is_some_and(|r| cells.iter().any(|c| r.contains(&c.distance_to(e.p2())))) {
                return None;
            }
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
        let (mut st, vetoed, duel, dtel) = self.stance_for(i, now);
        for k in dtel {
            if k == "stance_land_yield" {
                let b = &mut self.bots[i];
                b.yield_land &= now - b.yield_at <= 3.0;
                b.yield_at = now;
            }
            self.tel.count(k);
        }
        self.bots[i].duel = duel;
        let at = |id: i64| self.snap.get(id).map(|x| x.p2());
        let ends = self.bots[i].duel.and_then(|d| Some((at(self.bots[i].ship_id)?, at(d.target)?)));
        let mut thr_out = None;
        if let Some((h, thr)) = ends.and_then(|(my, tp)| self.bots[i].duel.as_mut().and_then(|d| d.helm(now, my, tp))) {
            (st.active, st.heading, st.astern, st.why) = (true, h, thr < 0.0, "stance_duel");
            thr_out = Some(thr);
        }
        if probe_trace() {
            self.probe_line(i, now, &st, thr_out);
        }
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

    /// Probe: the heading bot i wants this pass, signed degrees off its target's bearing.
    fn probe_line(&self, i: usize, now: f64, st: &Stance, thr: Option<f32>) {
        let b = &self.bots[i];
        let (Some(me), Some(t)) = (self.snap.get(b.ship_id), b.assign.target.and_then(|id| self.snap.get(id))) else { return };
        let to = stance::bearing(me.p2(), t.p2());
        let deg = |h: f32| stance::wrap(h - to).to_degrees();
        let want = if st.active { format!("{:.0}", deg(st.heading)) } else { "nav".into() };
        let duel = b.duel.map_or("-", |d| d.name);
        godot_print!("PROBE5 t={:.2} id={} d={:.0} off={:.0} want={} why={} duel={} thr={} astern={} ready={}/{} speed={:.1}",
            now, me.id, me.p2().distance_to(t.p2()), deg(me.heading()), want, st.why, duel,
            thr.map_or("-".to_string(), |x| format!("{x:.1}")), st.astern, b.inputs.ready_guns, b.gun_nodes.len(), me.speed());
    }

    /// v4's threat on bot i: each enemy whose shells land on us while we are seen (firing), at our aspect to it, now or
    /// FORECAST_S ahead, times the share of its aim we draw against lit allies in its range (nearer pulls harder).
    /// v4 _threat_from at `me`'s position: (rate, lost rate) as HP share per second, and time to win against every shooter.
    /// `aspect`: price at our heading, else the aspect mean (a slot the hub has not sailed us to yet).
    #[allow(clippy::too_many_arguments)]
    fn threat_at(&self, b: &Bot, me: &ShipState, team: i32, seen: bool, aspect: bool,
            focus: &HashMap<i64, Option<f32>>, now: f64, now_t: &[Threat], ahead_t: &[Threat], tel: &mut Vec<&'static str>) -> Option<(f32, f32, Option<f32>)> {
        let vis = self.vis.as_ref()?.bind();
        let my = me.p2();
        let k = vis.cell_of(my)?;
        let en = &self.teams[&team].enemies;
        let hp = (me.hp_frac * me.hp_max).max(1.0);
        let k_in = self.calib.k_in(me.class);
        let lands = |t: &Threat| t.row.is_none_or(|r| r[k / 64].load(std::sync::atomic::Ordering::Relaxed) >> (k % 64) & 1 != 0);
        let aim = |at: Vector2, range: f32| aim_share(&self.snap, team, me, at, range);
        // v4 _threat_from, plus: an unseen identified ship counts where we would outbid its focus.
        let drawn = |t: &Threat| focus.get(&t.fire.ship.id)
            .is_some_and(|v| v.is_none_or(|v| t.fire.mean_at(t.at.distance_to(my).max(t.fire.ship.conceal)) > v));
        let fire = |t: &Threat, d: f32| if aspect {
            t.fire.at(d, stance::wrap(stance::bearing(my, t.at) - me.heading()).abs().to_degrees())
        } else { t.fire.mean_at(d) };
        // A gun whose shells are landing on us is certain, in range and has a line, wherever we believe it is.
        let share = |t: &Threat| {
            let e = t.fire.ship;
            let on_us = b.reads.on_us(e.id, now, e.reload as f64 * ON_US_RELOADS);
            let (w, floor) = if t.seen || t.presumed { (t.weight, 0.0) }
                else if on_us { (1.0, e.conceal) } else if drawn(t) { (t.weight, e.conceal) } else { (0.0, 0.0) };
            let d = t.at.distance_to(my).max(floor);
            if w <= 0.0 || !(seen || on_us) || !on_us && (d > t.range || !lands(t)) {
                return 0.0;
            }
            w * fire(t, d.min(t.range)) * k_in / hp / 60.0 * if on_us { 1.0 } else { aim(t.at, t.range) }
        };
        let rate: f32 = now_t.iter().zip(ahead_t).map(|(a, f)| share(a).max(share(f))).sum();
        let share_lost = |t: &Threat| {
            if t.seen || t.presumed {
                return share(t);
            }
            let d = t.at.distance_to(my).max(t.fire.ship.conceal);
            if !seen || d > t.range || !lands(t) {
                return 0.0;
            }
            t.weight * fire(t, d) * k_in / hp / 60.0 * aim(t.at, t.range)
        };
        let lost_rate: f32 = now_t.iter().zip(ahead_t).map(|(a, f)| share_lost(a).max(share_lost(f))).sum();
        let mut on_me: HashMap<i64, f32> = HashMap::new();
        for (a, f) in now_t.iter().zip(ahead_t) {
            let q = share(a).max(share(f));
            if q > 0.0 {
                *on_me.entry(a.fire.ship.id).or_default() += q;
            }
        }
        let fire_on = &self.teams[&team].fire_on;
        let fights: Vec<Fight> = on_me.iter().filter_map(|(id, &q)| {
            let t = en.ship(*id)?;
            let others: f32 = fire_on.get(id).map_or(0.0, |v| v.iter().filter(|s| s.0 != me.id).map(|s| s.1).sum());
            let d = my.distance_to(t.p2());
            let mine = if d <= me.gun_range { self.kill_rate(b, me, t, d).unwrap_or(0.0) } else { 0.0 };
            if others + mine <= 0.0 {
                tel.push("ttw_unanswered");
            }
            Some(Fight { on_me: q, others, mine })
        }).collect();
        Some((rate, lost_rate, team_ttw(&fights, self.time_left.max(1.0))))
    }

    /// HP share of `t` per second our guns take from `d`.
    fn kill_rate(&self, b: &Bot, me: &ShipState, t: &ShipState, d: f32) -> Option<f32> {
        fire_of(&self.curves, me, t, b.gun.pairs.get(&t.id).map(|q| &q.keys)).map(|f| {
            f.mean_at(d) * self.calib.k_out(me.class, t.class) / (t.hp_frac * t.hp_max).max(1.0) / 60.0
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn danger(&self, i: usize, team: i32, spot: &HashMap<i64, SpotNeed>,
            focus: &HashMap<i64, Option<f32>>, now: f64, now_t: &[Threat], ahead_t: &[Threat]) -> (Danger, Vec<&'static str>) {
        let b = &self.bots[i];
        let (Some(me), Some(vis)) = (self.snap.get(b.ship_id), &self.vis) else { return Default::default() };
        let vis = vis.bind();
        let Some(k) = vis.cell_of(me.p2()) else { return Default::default() };
        let (field, en) = (&self.teams[&team].field, &self.teams[&team].enemies);
        let my = me.p2();
        let hp = (me.hp_frac * me.hp_max).max(1.0);
        let k_in = self.calib.k_in(me.class);
        let horizon = threat_horizon(self.time_left);
        // Disengage reads the threat we would draw firing from here: only hidden cover lets it end.
        let bloom = if b.plan.is_some_and(|p| p.dark && p.posture != Posture::Disengage) { me.conceal } else { me.conceal.max(me.gun_range) };
        let seen = me.seen || field.seen_at(&vis, k, bloom);
        drop(vis);
        let mut tel = Vec::new();
        let Some((rate, lost_rate, ttw)) = self.threat_at(b, me, team, seen, true, focus, now, now_t, ahead_t, &mut tel) else { return Default::default() };
        let threat = 1.0 - (-horizon * rate).exp();
        let ttd = if rate > 0.0 { 1.0 / rate } else { f32::INFINITY };
        let kill = |t: &ShipState, d: f32| self.kill_rate(b, me, t, d);
        let tgt = b.assign.target.and_then(|id| en.ship(id));
        let lands = |t: &Threat| t.row.is_none_or(|r| r[k / 64].load(std::sync::atomic::Ordering::Relaxed) >> (k % 64) & 1 != 0);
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
    fn stance_for(&self, i: usize, now: f64) -> (Stance, Option<bool>, Option<duel::Duel>, Vec<&'static str>) {
        use std::f32::consts::{FRAC_PI_2, PI};
        let b = &self.bots[i];
        let me = self.snap.get(b.ship_id).copied().filter(|s| s.alive);
        let (Some(me), Some(p), Some(vis), Some(h)) = (me, b.plan, &self.vis, self.teams.get(&b.team)) else {
            return (Stance::default(), None, None, Vec::new());
        };
        let vis = vis.bind();
        let my = me.p2();
        if let Some((cid, lo, hi)) = b.chase {
            if p.posture == Posture::Engage && !p.dark && b.kite.is_none() && b.danger.threat < hive::REENGAGE_THREAT
                    && p.station.distance_to(my) >= p.hold_radius {
                if let Some(t) = h.enemies.ship(cid) {
                    let hold_hi = if b.stance.active { hi } else { (hi - CHASE_STANCE_HYST_M).max(lo) };
                    if t.p2().distance_to(my) > hold_hi {
                        return (Stance::default(), None, None, vec!["stance_chase"]);
                    }
                }
            }
        }
        let mut tel = Vec::new();
        let threats = threats_of(&h.field, b, &h.enemies, &self.curves, &self.matrices, &mut tel, false);
        let tgt = b.assign.target.and_then(|id| h.enemies.shootable(id, now, b.apt)).map(|(t, _)| t)
            .filter(|t| !p.dark && t.p2().distance_to(my) <= me.gun_range);
        let bloom = if tgt.is_some() { me.conceal.max(me.gun_range) } else { me.conceal };
        let mut rates = Rates::default();
        let mut shooters = Vec::new();
        let seen_now = vis.cell_of(my).filter(|&k| h.field.seen_at(&vis, k, bloom));
        if let Some(k) = seen_now {
            let k_in = self.calib.k_in(me.class);
            let w = b.risk() * k_in / (me.hp_frac * me.hp_max).max(1.0);
            for t in &threats {
                let d = t.at.distance_to(my);
                let lands = t.row.is_none_or(|row| row[k / 64].load(std::sync::atomic::Ordering::Relaxed) >> (k % 64) & 1 != 0);
                if d <= t.range && lands {
                    rates.add_threat(stance::bearing(my, t.at), |a| t.fire.at(d, a) * w * t.weight);
                }
            }
        }
        if seen_now.is_some() || duel_all_on() {
            shooters.extend(threats.iter().map(|t| self.shooter(b, &me, t, &vis, now)));
        }
        if let Some(t) = tgt {
            if let Some(f) = fire_of(&self.curves, &me, &t, b.gun.pairs.get(&t.id).map(|q| &q.keys)) {
                let k_out = self.calib.k_out(me.class, t.class);
                let v = Target { ship: &t, at: t.p2(), fire: f }.value_at(my) * k_out / (t.hp_frac * t.hp_max).max(1.0);
                rates.add_target(stance::bearing(my, t.p2()), v, &b.mounts);
            }
        }
        rates.finish();
        if rates.idle() {
            return (Stance::default(), None, None, Vec::new());
        }
        let wp = b.nav.bind().get_current_waypoint_impl();
        let wp = Vector2::new(wp.x, wp.z);
        let to = if wp.distance_to(my) > 1.0 { wp } else { p.station };
        let route = b.kite.map_or_else(|| stance::bearing(my, to), |k| k.0);
        let half = stance::CONE;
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
        let nav = b.nav.bind();
        let clear = |x: f32| !near || nav.heading_reachable(hull0, x);
        if near && now - b.yield_at < YIELD_MAX_S && (now - b.yield_at < YIELD_MIN_S || b.cmd.throttle < 0) {
            return (Stance::default(), None, None, vec!["stance_yield_hold"]);
        }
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
                let k_in = self.calib.k_in(me.class);
                let k = |kind: &str| self.calib_stance.get(&format!("{:?}|{kind}", me.class)).copied().unwrap_or([k_in; stance::PARTS]);
                let dec = if new_stance_on() {
                    stance::turn_or_astern(&b.hull, hull0, if seen_now.is_some() { &shooters } else { &[] }, best(route, half, None), best(back_c, half, None),
                        p.station, me.hp_frac * me.hp_max, &k("turn"), &k("astern"))
                } else {
                    let (astern, loss) = stance::veto(&b.hull, hull0, &rates, best(route, half, None), b.risk());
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
                None => {
                    st.active = false;
                    if scan_trace() {
                        let back = my - f * me.length.max(run_m * 0.5);
                        godot_print!("yield5 t={:.0} {} at=({:.0},{:.0}) hdg={:.0} v={:.1} sdf={:.0} bow={:.0} stern={:.0} limit={:.0} against={} station={:?}",
                            now, b.name, my.x, my.y, hdg.to_degrees(), speed, sdf_here, sdf(my + f * me.length.max(run_m * 0.5)), sdf(back), limit, against,
                            b.plan.map(|p| (p.station.x as i32, p.station.y as i32, p.hold_radius as i32)));
                    }
                }
            }
        }
        let (duel, mut dtel) = self.duel_for(i, now, &me, &p, &st, &shooters, hull0, &sdf, clearance);
        if !st.active {
            dtel.push("stance_land_yield");
        }
        drop(map);
        if stance_trace() {
            godot_print!("stance5 {} m={} t={:.0} {} ast={} near={} trained={:?} beam={:?} kite={} hdg={:.0} want={:.0} route={:.0} v={:.1} turn_loss={:.3} in={:.4} out={:.4}",
                b.name, b.mounts.len(), now, st.why, st.astern, near, trained, side_ref.map(|s| stance::wrap(s - hdg).signum()), b.kite.is_some(), hdg.to_degrees(), st.heading.to_degrees(), route.to_degrees(), speed, st.turn_loss,
                rates.inc[stance::bin(st.heading)], rates.out[stance::bin(st.heading)]);
        }
        (st, vetoed, duel, dtel)
    }

    /// v4 SkillStance._duel with our target inside gun or torpedo reach, only while under fire and when turning away
    /// would cost more than DUEL_UTURN_HP of our hp: held until it expires, else repriced.
    #[allow(clippy::too_many_arguments)]
    fn duel_for(&self, i: usize, now: f64, me: &ShipState, p: &Plan, lie: &Stance, shooters: &[stance::Shooter],
            h0: Hull, sdf: &dyn Fn(Vector2) -> f32, clearance: f32) -> (Option<duel::Duel>, Vec<&'static str>) {
        let b = &self.bots[i];
        let (Some(h), true) = (self.teams.get(&b.team), duel_on()) else { return (None, Vec::new()) };
        let Some(t) = b.assign.target.and_then(|id| h.enemies.live_ship(id)) else { return (None, Vec::new()) };
        let my = me.p2();
        let d = t.p2().distance_to(my);
        let guns_free = !p.dark;
        let tubes: &[Option<Gd<Node3D>>] = if b.torp.is_some() { &b.tube_nodes } else { &[] };
        if !(guns_free && d <= me.gun_range) && !(!tubes.is_empty() && d <= me.torp_range) {
            return (None, Vec::new());
        }
        let force = self.duel_force.get(&me.id).map(|s| s.as_str());
        let under_fire = now < b.fired_on_until || h.enemies.tracks().any(|e| b.reads.on_us(e.ship.id, now, e.ship.reload as f64 * ON_US_RELOADS));
        if force.is_none() && !under_fire && !duel_lie_on() {
            if duel_trace() {
                godot_print!("DUEL5G t={:.2} id={} gate=not_under_fire", now, me.id);
            }
            return (None, vec!["duel_not_under_fire"]);
        }
        let nav = b.nav.bind();
        let run_clear = |q: Vector2, hd: f32, astern: bool| nav.heading_run_clear(q, hd, astern);
        let mut dropped = None;
        if let Some(prev) = b.duel.filter(|x| x.target == t.id && now < x.until) {
            let hd = if prev.throttle == 0.0 { me.heading() } else { prev.h };
            if prev.name == "lie" || run_clear(my, hd, prev.throttle < 0.0) {
                return (Some(prev), Vec::new());
            }
            dropped = Some("duel_land_drop");
        }
        let (Some(pm), Some(sec)) = (&self.pm, &self.sec) else { return (None, vec!["duel_no_tables"]) };
        let Some(t_hull) = self.kin.get(&t.id) else { return (None, vec!["duel_kin_missing"]) };
        let fire = fire_of(&self.curves, me, t, b.gun.pairs.get(&t.id).map(|q| &q.keys)).map(|f| f.mains());
        if guns_free && fire.is_none() {
            return (None, vec!["duel_no_curve"]);
        }
        let ready_of = |g: &Gd<Node3D>, reload: f32| {
            let r: f32 = g.get("reload").try_to().unwrap_or(0.0);
            if crate::combat::turret::Turret::load(g.clone()).is_disabled() { f32::INFINITY } else { (1.0 - r.clamp(0.0, 1.0)) * reload }
        };
        let guns: Vec<Option<Gd<Node3D>>> = b.gun_nodes.iter().cloned().map(Some).collect();
        let ready: Vec<f32> = b.gun_nodes.iter().map(|g| ready_of(g, b.gun.reload)).collect();
        let tube_ready: Vec<f32> = tubes.iter().map(|g| g.as_ref().map_or(f32::INFINITY, |g| ready_of(g, me.torp_reload))).collect();
        let reach = self.reach.as_ref().map(|r| r.bind());
        let order = reach.as_ref().map_or_else(Vec::new, |r| r.team_order(b.team));
        let tv = Vector2::new(t.vel.x, t.vel.z);
        let vis = self.vis.as_ref().map(|v| v.bind());
        let bloom = if guns_free { me.conceal.max(me.gun_range) } else { me.conceal };
        let seen = |q: Vector2| !duel_spot_on() || vis.as_ref().is_none_or(|v| v.cell_of(q).is_some_and(|k| h.field.seen_at(v, k, bloom)));
        let mut jobs = Vec::new();
        if me.sec_range > 0.0 {
            jobs.extend_from_slice(&[me.id as f64, t.id as f64, me.sec_range as f64, 1.0, 1.0, t.heading() as f64, t.p2().x as f64, t.p2().y as f64,
                tv.x as f64, tv.y as f64, -1.0, 1e6, -1.0]);
        }
        let n_out = jobs.len() / crate::combat::stance_sec::JOB_STRIDE;
        let dark_w = duel::DARK_TAKEN[(me.class as usize).min(2)] as f64;
        for g in shooters {
            let Some(e) = self.snap.get(g.id).filter(|e| e.sec_range > 0.0) else { continue };
            let (ep, ev) = if e.id == t.id { (t.p2(), tv) } else { (g.at, g.vel) };
            let bit = order.iter().position(|&x| x == e.id).filter(|&k| k < 63).map_or(-1.0, |k| k as f64);
            jobs.extend_from_slice(&[e.id as f64, me.id as f64, e.sec_range as f64, if g.dark { dark_w } else { 1.0 }, 0.0,
                e.heading() as f64, ep.x as f64, ep.y as f64, ev.x as f64, ev.y as f64, bit, 1e6, 0.0]);
        }
        let c = duel::Ctx {
            who: &b.name, t_hull, bear: &self.bear, me, t, p: &b.hull, h0, guns: &guns, traverse: b.traverse, ready, reload: b.gun.reload, guns_free, fire,
            tubes, tube_traverse: b.tube_traverse, tube_ready, shooters, seen: &seen, all_lethal: duel_all_on(),
            sec_jobs: jobs, n_out_jobs: n_out, field: reach.as_deref(), team: b.team,
            hp: me.hp_frac * me.hp_max, t_pools: self.live.get(&t.id).map_or([f32::INFINITY; 4], |l| l.pools),
            my_pools: self.live.get(&me.id).map_or([f32::INFINITY; 4], |l| l.pools), sdf, clearance, run_clear: &run_clear,
        };
        let lie_thr = if !lie.active { 1.0 } else if lie.astern { -1.0 } else if lie.holding { stance::HOLD_POWER } else { 1.0 };
        let lie_h = if lie.active { lie.heading } else { me.heading() };
        let mut cache = sec.clone();
        if force.is_none() && duel_lie_on() {
            let u = duel::lie_taken(&c, (lie_h, lie_thr), &mut cache.bind_mut(), &pm.bind());
            match u {
                None => return (None, vec!["duel_sec_missing"]),
                Some(x) if x <= c.hp * DUEL_LIE_HP => return (None, vec!["duel_lie_cheap"]),
                Some(_) => {}
            }
        } else if force.is_none() {
            let u = duel::uturn_taken(&c, &mut cache.bind_mut(), &pm.bind());
            if duel_trace() {
                let gate = match u { None => "sec_missing", Some(x) if x <= c.hp * DUEL_UTURN_HP => "uturn_cheap", _ => "pass" };
                godot_print!("DUEL5G t={:.2} id={} gate={} uturn={:.0} hp={:.0}", now, me.id, gate, u.unwrap_or(f32::NAN), c.hp);
            }
            match u {
                None => return (None, vec!["duel_sec_missing"]),
                Some(x) if x <= c.hp * DUEL_UTURN_HP => return (None, vec!["duel_uturn_cheap"]),
                Some(_) => {}
            }
        }
        let res = duel::choose(&c, (lie_h, lie_thr), force, now, &mut cache.bind_mut(), &pm.bind(), duel_trace());
        match res {
            Ok((x, _)) => {
                let mut tel: Vec<&'static str> = dropped.into_iter().chain([duel::counter(x.name)]).collect();
                if x.wins {
                    tel.push("duel_wins");
                }
                (Some(x), tel)
            }
            Err(e) => (None, dropped.into_iter().chain([e]).collect()),
        }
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
            id: e.id,
            hdg: e.heading(),
            dark: !t.seen,
            at: t.at,
            vel: if t.seen && duel_all_on() { Vector2::new(e.vel.x, e.vel.z) } else { Vector2::ZERO },
            on,
            raw: Box::new(move |d, a| if d <= t.fire.gun_range() { (t.fire.at(d, a) - t.fire.sec_at(d)).max(0.0) * reload / 60.0 } else { 0.0 }),
            alpha: Box::new(move |d, a| if d <= t.fire.gun_range() { (t.fire.at(d, a) - t.fire.sec_at(d)).max(0.0) * reload / 60.0 * w } else { 0.0 }),
            salvo: Some(Box::new(move |d, a, pools, share, first| if d <= t.fire.gun_range() {
                let f = if first { &t.fire } else { t.free.as_ref().unwrap_or(&t.fire) };
                let (v, draw) = f.salvo(d, a, pools, e.barrels * share);
                (v * w, draw.map(|x| x * w))
            } else { (0.0, [0.0; 4]) })),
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

    fn ram_now(&mut self, i: usize, now: f64) {
        let b = &self.bots[i];
        if b.ram.is_some_and(|r| now - r.at < RAM_CHECK_S && b.plan.is_some_and(|p| p.serial == r.serial)) {
            return;
        }
        let leg = self.ram_leg(i, now);
        let b = &mut self.bots[i];
        if let (Ok(l), Some(o)) = (&leg, b.ram) {
            if l.poke.is_some() != o.poke.is_some() {
                self.tel.count(if l.poke.is_some() { "ram_poke" } else { "ram_poke_lost" });
                if ram_trace() {
                    godot_print!("ram5 t={:.0} {}#{} {} poke={:?} rest=({:.0},{:.0})", now, b.name, b.ship_id, if l.poke.is_some() { "ram_poke" } else { "ram_poke_lost" },
                        l.poke.map(|q| (q.x as i32, q.y as i32)), l.ram.rest.x, l.ram.rest.y);
                }
            }
        }
        if leg.is_ok() != b.ram.is_some() {
            let why = leg.err().unwrap_or("ram_leg");
            self.tel.count(why);
            if ram_trace() {
                godot_print!("ram5 t={:.0} {}#{} {} leg={:?} plan={:?}", now, b.name, b.ship_id, why, leg.ok().or(b.ram).map(|l| (l.ram.coast, l.ram.rest, l.level)),
                    b.plan.map(|p| (p.posture, p.cover, p.kite, (p.station.x as i32, p.station.y as i32), b.ram.map_or(-1, |l| l.ram.rest.distance_to(p.station) as i32))));
            }
        }
        b.ram = leg.ok();
    }

    /// A hidden cover station near land, still hidden (and for engage, still shooting) with the bow on the rock, and a
    /// run at full to half power that first touches land at that rock.
    fn ram_leg(&self, i: usize, now: f64) -> Result<RamLeg, &'static str> {
        let b = &self.bots[i];
        if !ram_on(b.team) {
            return Err("ram_off");
        }
        let me = self.snap.get(b.ship_id).filter(|s| s.alive).ok_or("ram_end_dead")?;
        let p = b.plan.filter(|p| p.cover && !p.kite && !p.hunt).ok_or("ram_end_plan")?;
        if b.duel.is_some() {
            return Err("ram_end_duel");
        }
        let m = self.map.as_ref().ok_or("ram_end_map")?.bind();
        let draft = b.nav.bind().draft;
        let land = |q: Vector2| (m.hull_ground(draft, q.x, q.y), m.ground_gradient(q.x, q.y));
        let r = ram::point(p.station, me.length, &land).ok_or("ram_end_far_land")?;
        if r.coast.distance_to(me.p2()) > ram::RANGE_M || r.rest.distance_to(p.station) > p.hold_radius {
            return Err("ram_end_range");
        }
        let isl = self.island.as_ref().ok_or("ram_end_map")?;
        let en = &self.teams.get(&b.team).ok_or("ram_end_map")?.enemies;
        let sight = me.conceal * snapshot::SPOT_SAFE;
        if !en.tracks().all(|t| {
            let d = t.ship.p2().distance_to(r.rest);
            (d > if ram_extra("SHIPS_BOT5_RAM_SHADOW") { sight.max(t.ship.gun_range) } else { sight } || !isl.los(t.ship.p2(), r.rest)) && d > t.ship.sensor_reach()
        }) {
            return Err("ram_end_seen");
        }
        if p.posture == hive::Posture::Engage {
            let tgt = p.anchor_id.and_then(|id| en.tracks().find(|t| t.ship.id == id)).ok_or("ram_end_no_target")?;
            if !isl.shot(b.flight.as_ref().ok_or("ram_end_map")?, r.rest, tgt.ship.p2()) {
                return Err("ram_end_no_shot");
            }
        }
        let h = Hull { pos: me.p2(), vel: Vector2::new(me.vel.x, me.vel.z), heading: me.heading(), yaw: me.yaw_rate,
            rudder: b.inputs.rudder, power: b.inputs.engine_power };
        let hit_at = b.ram.filter(|o| o.ram.coast.distance_to(r.coast) <= ram::hit_tol()).and_then(|o| o.hit_at);
        let touch = |q: Vector2| m.hull_land(draft, q.x, q.y);
        let level = if hit_at.is_some() || ram::pressed(&h, &b.hull, r.coast, &touch) { ram::HOLD_LEVEL }
            else { ram::level(h, &b.hull, b.inputs.grounded, r.coast, &touch).ok_or("ram_end_no_run")?.0 };
        let poke = hit_at.filter(|_| ram_extra("SHIPS_BOT5_RAM_POKE")).and_then(|_| Self::poke_point(b, me, &r, &land, en, isl));
        Ok(RamLeg { ram: r, level, at: now, serial: p.serial, hit_at, poke })
    }

    /// Nearest point straight back off the rock (the held one while it still works) that shoots a known enemy over the
    /// island, the target first, hidden at firing bloom.
    fn poke_point(b: &Bot, me: &ShipState, r: &ram::Ram, land: crate::nav::navigator::hull::Land, en: &enemies::EnemyService, isl: &edge::IslandMesh) -> Option<Vector2> {
        let flight = b.flight.as_ref()?;
        let mut aims: Vec<Vector2> = en.tracks().filter(|t| t.know != enemies::Know::Never).map(|t| t.ship.p2()).collect();
        if let Some(t) = b.assign.target.and_then(|id| en.ship(id)) {
            aims.insert(0, t.p2());
        }
        let bloom = me.conceal.max(me.gun_range);
        let ok = |q: Vector2| aims.iter().any(|&a| q.distance_to(a) <= me.gun_range && isl.shot(flight, q, a)) && en.tracks().all(|t| {
            let d = t.ship.p2().distance_to(q);
            (d > bloom.max(t.ship.gun_range) || !isl.los(t.ship.p2(), q)) && d > t.ship.sensor_reach()
        });
        if let Some(q) = b.ram.and_then(|o| o.poke).filter(|&q| ok(q)) {
            return Some(q);
        }
        let n = (r.rest - r.coast).normalized_or_zero();
        (1..=(POKE_MAX_M / POKE_STEP_M) as i32).map(|j| r.rest + n * (j as f32 * POKE_STEP_M)).take_while(|&q| land(q).0 > 0.0).find(|&q| ok(q))
    }

    /// Kite destination away from threats, swung toward open water (a shot preferred) when land is ahead.
    fn kite_now(&mut self, i: usize, _now: f64) {
        let b = &self.bots[i];
        let (Some(me), Some(true)) = (self.snap.get(b.ship_id).filter(|s| s.alive), b.plan.map(|p| p.kite)) else {
            self.bots[i].kite = None;
            return;
        };
        if b.kite.is_some() && (self.frame + i as i64) % KITE_EVERY != 0 {
            return;
        }
        let my = me.p2();
        let (field, en) = (&self.teams[&b.team].field, &self.teams[&b.team].enemies);
        let near: Vec<&field::Source> = field.sources.iter().filter(|s| !s.ahead && !s.presumed)
            .filter(|s| en.ship(s.id).is_some_and(|e| s.at.distance_to(my) <= e.gun_range * 1.05)
                || b.kite_bands.iter().any(|&(id, _, _)| id == s.id)).collect();
        let away: Vector2 = near.iter().map(|s| (my - s.at).normalized_or_zero()).sum();
        if away.length() < 1e-3 {
            self.bots[i].kite = None;
            return;
        }
        let want = away.x.atan2(away.y);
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
            .map(|h| (h, my + Vector2::new(h.sin(), h.cos()) * reach)).filter(|&(_, p)| open(p) && (spread_on() || b.column.is_none_or(|c| c.contains(p))))
            .take(KITE_LEGS).collect();
        let pick = legs.iter().copied().find(|&(_, p)| shot(p)).or_else(|| legs.first().copied());
        self.bots[i].kite = pick;
    }

    /// Throttle notch (0..=4) for an Engage kite station to hold desired trade distance instead of always running at
    /// full speed. Returns None when not kiting an Engage band.
    fn kite_throttle(&mut self, i: usize, me: &ShipState) -> Option<i32> {
        let b = &self.bots[i];
        if !b.plan.is_some_and(|p| p.posture == Posture::Engage && p.kite) || b.kite.is_none() || b.kite_bands.is_empty() {
            return None;
        }
        let en = &self.teams.get(&b.team)?.enemies;
        let my = me.p2();
        let fwd = Vector2::new(me.heading().sin(), me.heading().cos());
        let mut need_v = f32::NEG_INFINITY;
        let mut any = false;
        for &(id, desired, _hi) in &b.kite_bands {
            let Some(e) = en.ship(id) else { continue };
            let to_me = my - e.p2();
            let d = to_me.length();
            any = true;
            if d < 1.0 {
                need_v = f32::INFINITY;
                break;
            }
            let u = to_me / d;
            let cos_a = fwd.dot(u);
            if cos_a <= KITE_TURN_COS {
                need_v = f32::INFINITY;
                break;
            }
            let v_close = Vector2::new(e.vel.x, e.vel.z).dot(u);
            let v_want = (v_close + (desired - d) / KITE_HOLD_TAU_S) / cos_a;
            need_v = need_v.max(v_want);
        }
        if !any {
            return None;
        }
        let b = &mut self.bots[i];
        let f = (need_v / me.max_speed.max(1.0)).clamp(0.0, 1.0) * 4.0;
        let prev = b.kite_thr.clamp(0, 4);
        let raw = f.round() as i32;
        let mut thr = if raw > prev && f < prev as f32 + 0.5 + KITE_THR_HYST {
            prev
        } else if raw < prev && f > prev as f32 - 0.5 - KITE_THR_HYST {
            prev
        } else {
            raw.clamp(0, 4)
        };
        let need_turn = b.stance.active && stance::wrap(b.stance.heading - me.heading()).abs() > 0.14;
        if thr == 0 && need_turn && me.speed().abs() < 4.0 {
            thr = 1;
        }
        b.kite_thr = thr;
        Some(thr)
    }

    fn drive(&mut self, i: usize, dt: f32, now: f64) {
        self.kite_now(i, now);
        self.ram_now(i, now);
        let frame = self.frame;
        let Some(me) = self.snap.get(self.bots[i].ship_id).copied().filter(|s| s.alive) else {
            self.bots[i].cmd = Command::default();
            return;
        };
        let kite_thr = self.kite_throttle(i, &me);
        let b = &mut self.bots[i];
        let slot = i as i64;
        let mut nav = b.nav.bind_mut();
        nav.allow_ram = bounce_on(b.team);
        nav.search_off = !search_on(b.team);
        nav.trace = nav_trace(i);
        let bouncing = nav.ramming();
        if bouncing {
            self.tel.count(if b.inputs.grounded { "nav_ram_touch_frames" } else { "nav_ram_frames" });
        }
        match nav.steer_why {
            "blocked" => self.tel.count("nav_steer_blocked"),
            "open" => self.tel.count("nav_steer_open"),
            "search" => self.tel.count("nav_steer_search"),
            "follow" => self.tel.count("nav_steer_follow"),
            "scored" => self.tel.count("nav_steer_scored"),
            "least_bad" => self.tel.count("nav_steer_least_bad"),
            _ => {}
        }
        if !matches!(nav.steer_why, "cached" | "safe" | "ships" | "other" | "") {
            match nav.steer_goal {
                "route" => self.tel.count("nav_goal_route"),
                "heading" => self.tel.count("nav_goal_heading"),
                "stop" => self.tel.count("nav_goal_stop"),
                "torp" => self.tel.count("nav_goal_torp"),
                "heading_old" => self.tel.count("nav_goal_heading_old"),
                "stop_old" => self.tel.count("nav_goal_stop_old"),
                "route_old" => self.tel.count("nav_goal_route_old"),
                _ => {}
            }
        }
        if scan_trace() && matches!(nav.steer_why, "blocked" | "least_bad" | "open") && now - b.blk_at >= BLK_TRACE_S {
            b.blk_at = now;
            let m = self.map.as_ref().map(|m| m.bind());
            let (p2, f) = (me.p2(), Vector2::new(me.heading().sin(), me.heading().cos()));
            let sd = |q: Vector2| m.as_ref().map_or(f32::INFINITY, |m| m.get_distance_impl(q.x, q.y));
            let gd = |q: Vector2| m.as_ref().map_or(f32::INFINITY, |m| m.hull_ground(nav.draft, q.x, q.y));
            let half = f * me.length * 0.5;
            godot_print!("blk5 t={:.1} {} why={} at=({:.0},{:.0}) hdg={:.0} v={:.1} gr={} sdf={:.0} g={:.0}/{:.0}/{:.0} rej_side={} ram_plans={} out=({:.2},{}) station_d={:.0} stance={} nav={:?}",
                now, b.name, nav.steer_why, p2.x, p2.y, me.heading().to_degrees(), me.speed(), b.inputs.grounded, sd(p2), gd(p2), gd(p2 + half), gd(p2 - half),
                nav.steer_rejects.0, nav.steer_rejects.1, nav.out_rudder, nav.out_throttle,
                b.plan.map_or(-1.0, |p| p.station.distance_to(p2)), if b.stance.active { b.stance.why } else { "-" }, nav.nav_state);
        }
        if !b.yield_land && now - b.yield_at < QEXIT_WATCH_S {
            let f = Vector2::new(me.heading().sin(), me.heading().cos());
            let bow = me.p2() + f * me.length * 0.5;
            if self.map.as_ref().is_some_and(|m| m.bind().hull_ground(nav.draft, bow.x, bow.y) < 0.0) {
                b.yield_land = true;
                self.tel.count(if bouncing { "yield_bow_land_bounce" } else { "yield_bow_land_nobounce" });
                if scan_trace() {
                    godot_print!("yland5 t={:.1} {} since={:.1} bouncing={} why={} costs={:.0}/{:.0} out=({:.2},{}) v={:.1} gr={} nav={:?}", now, b.name, now - b.yield_at,
                        bouncing, nav.steer_why, nav.steer_costs.0, nav.steer_costs.1, nav.out_rudder, nav.out_throttle, me.speed(), b.inputs.grounded, nav.nav_state);
                }
            }
        }
        if !b.yield_land && now - b.yield_at < QEXIT_WATCH_S {
            let f = Vector2::new(me.heading().sin(), me.heading().cos());
            let bow = me.p2() + f * me.length * 0.5;
            if self.map.as_ref().is_some_and(|m| m.bind().get_distance_impl(bow.x, bow.y) < 0.0) {
                b.yield_land = true;
                self.tel.count(if bouncing { "yield_bow_land_bounce" } else { "yield_bow_land_nobounce" });
                if scan_trace() {
                    godot_print!("yland5 t={:.1} {} since={:.1} bouncing={} why={} costs={:.0}/{:.0} out=({:.2},{}) v={:.1} gr={} nav={:?}", now, b.name, now - b.yield_at,
                        bouncing, nav.steer_why, nav.steer_costs.0, nav.steer_costs.1, nav.out_rudder, nav.out_throttle, me.speed(), b.inputs.grounded, nav.nav_state);
                }
            }
        }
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
            if !away || bouncing || nav.nav_state == NavState::Emergency {
                b.osc = (0, 0.0, f64::NEG_INFINITY, 0);
                b.osc_log.clear();
            } else if sign != 0 {
                let (last, since, flip, n) = b.osc;
                b.osc = if last == 0 || sign == last { (sign, since, flip, n) }
                    else if now - since <= OSC_WINDOW_S { (sign, since, now, n + 1) }
                    else { (sign, now, now, 1) };
                if scan_trace() && last != 0 && sign != last {
                    if b.osc.3 == 1 {
                        b.osc_log.clear();
                    }
                    b.osc_log.push((now, sign, nav.steer_why, nav.steer_costs.0, nav.steer_costs.1, me.speed()));
                }
                if b.osc.3 >= OSC_FLIPS {
                    if scan_trace() {
                        let m = self.map.as_ref().map(|m| m.bind());
                        let sd = |q: Vector2| m.as_ref().map_or(f32::INFINITY, |m| m.get_distance_impl(q.x, q.y));
                        let (p2, f) = (me.p2(), Vector2::new(me.heading().sin(), me.heading().cos()));
                        let g = m.as_ref().map_or(Vector2::ZERO, |m| m.get_gradient_impl(p2.x, p2.y));
                        let flips: Vec<String> = b.osc_log.iter().map(|(t, sg, w, a, z, v)| format!("{:.1}:{}{}:{:.0}/{:.0}:v{:.1}", t, if *sg > 0 { "+" } else { "-" }, w, a, z, v)).collect();
                        godot_print!("osc5 t={:.1} {} at=({:.0},{:.0}) hdg={:.0} v={:.1} gr={} sdf={:.0} bow={:.0} stern={:.0} fwd_dot_n={:.2} station_d={:.0} flips=[{}]",
                            now, b.name, p2.x, p2.y, me.heading().to_degrees(), me.speed(), b.inputs.grounded, sd(p2), sd(p2 + f * me.length * 0.5), sd(p2 - f * me.length * 0.5),
                            f.dot(g.normalized_or_zero()), b.plan.map_or(-1.0, |p| p.station.distance_to(p2)), flips.join(" "));
                    }
                    nav.nav_state = NavState::Emergency;
                    nav.emergency_initialized = false;
                    nav.emergency_touch = false;
                    b.osc = (0, 0.0, f64::NEG_INFINITY, 0);
                    self.tel.count("osc_emergency");
                    if b.qexit.take().is_some_and(|(t, _)| now - t < QEXIT_WATCH_S) {
                        self.tel.count("qexit_reenter_osc");
                    }
                    b.emerg = Some((now, me.p2(), "osc"));
                }
            }
            let on = nav.nav_state == NavState::Emergency;
            match (on, b.emerg) {
                (true, None) => {
                    let why = if b.ram.is_some() { "ram" } else if b.inputs.grounded { "grounded" } else { "land" };
                    self.tel.count(match why { "ram" => "emerg_enter_ram", "grounded" => "emerg_enter_grounded", _ => "emerg_enter_land" });
                    if b.qexit.take().is_some_and(|(t, _)| now - t < QEXIT_WATCH_S) {
                        self.tel.count(if why == "grounded" { "qexit_reenter_grounded" } else { "qexit_reenter_land" });
                    }
                    b.emerg = Some((now, me.p2(), why));
                }
                (true, Some((t0, _, why))) => {
                    self.tel.count(match why {
                        "osc" => "emerg_ticks_osc", "ram" => "emerg_ticks_ram", "grounded" => "emerg_ticks_grounded", _ => "emerg_ticks_land" });
                    self.tel.count(match nav.emergency_mode { "astern_wp" => "emerg_ticks_astern_wp", "backout" => "emerg_ticks_backout", _ => "emerg_ticks_escape" });
                    if scan_trace() {
                        let m = self.map.as_ref().map(|m| m.bind());
                        let sd = |q: Vector2| m.as_ref().map_or(f32::INFINITY, |m| m.get_distance_impl(q.x, q.y));
                        let (p2, f) = (me.p2(), Vector2::new(me.heading().sin(), me.heading().cos()));
                        let g = m.as_ref().map_or(Vector2::ZERO, |m| m.get_gradient_impl(p2.x, p2.y));
                        let gd = |q: Vector2| m.as_ref().map_or(f32::INFINITY, |m| m.hull_ground(nav.draft, q.x, q.y));
                        godot_print!("etick5 t={:.1} {} why={} el={:.1} at=({:.0},{:.0}) hdg={:.0} v={:.1} gr={} sdf={:.0} bow={:.0} stern={:.0} g={:.0}/{:.0}/{:.0} fwd_dot_n={:.2} out=({:.2},{})",
                            now, b.name, why, now - t0, p2.x, p2.y, me.heading().to_degrees(), me.speed(), b.inputs.grounded, sd(p2),
                            sd(p2 + f * me.length * 0.5), sd(p2 - f * me.length * 0.5), gd(p2), gd(p2 + f * me.length * 0.5), gd(p2 - f * me.length * 0.5),
                            f.dot(g.normalized_or_zero()), nav.out_rudder, nav.out_throttle);
                    }
                }
                (false, Some((t0, p0, why))) => {
                    let quick = std::mem::take(&mut nav.quick_exited);
                    if scan_trace() {
                        godot_print!("emerg5 t={:.0} {} why={} dur={:.1} quick={} from=({:.0},{:.0}) to=({:.0},{:.0}) station={:?}", t0, b.name, why, now - t0,
                            quick, p0.x, p0.y, me.p2().x, me.p2().y, b.plan.map(|p| (p.station.x as i32, p.station.y as i32)));
                    }
                    b.emerg = None;
                    if quick {
                        self.tel.count("qexit");
                        b.qexit = Some((now, self.map.as_ref().map_or(0.0, |m| m.bind().get_distance_impl(me.p2().x, me.p2().y))));
                    }
                }
                (false, None) => if let Some((_, d0)) = b.qexit.filter(|(t, _)| now - t >= QEXIT_WATCH_S) {
                    let gain = self.map.as_ref().map_or(0.0, |m| m.bind().get_distance_impl(me.p2().x, me.p2().y)) - d0;
                    self.tel.count(if gain < 10.0 { "qexit_gain10_lt10" } else if gain < 50.0 { "qexit_gain10_10_50" }
                        else if gain < 150.0 { "qexit_gain10_50_150" } else { "qexit_gain10_150p" });
                    b.qexit = None;
                },
            }
        }
        if let Some(p) = b.plan {
            let goal = b.kite.map_or(p.station, |k| k.1);
            let to = if p.posture == Posture::Engage && ease_on() {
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
        // No plan yet: the navigator would steer for its default target, the map origin.
        b.cmd.rudder = if b.plan.is_some() { nav.out_rudder } else { 0.0 };
        b.cmd.throttle = nav.out_throttle;
        if b.smoke_fight.is_some() {
            b.cmd.throttle = b.cmd.throttle.clamp(-1, 1);
        }
        if b.stance.active && b.stance.holding && !nav.torpedo_override_active && !bouncing && b.cmd.throttle > 0 {
            b.cmd.throttle = b.cmd.throttle.min((stance::HOLD_POWER * 4.0) as i32);
        }
        if let Some(thr) = kite_thr {
            if !nav.torpedo_override_active && !bouncing && nav.nav_state != NavState::Emergency && b.cmd.throttle > 0 {
                b.cmd.throttle = b.cmd.throttle.min(thr);
            }
        }
        if let Some(r) = b.ram.filter(|_| !nav.torpedo_override_active) {
            let to = r.ram.coast - me.p2();
            let h = Hull { pos: me.p2(), vel: Vector2::new(me.vel.x, me.vel.z), heading: me.heading(), yaw: me.yaw_rate,
                rudder: b.inputs.rudder, power: b.inputs.engine_power };
            let n = (r.ram.rest - r.ram.coast).normalized_or_zero();
            // Shells landing near us: back onto the rock until they stop.
            let poke = r.poke.filter(|_| r.hit_at.is_some() && now >= b.fired_on_until);
            let (throttle, astern) = match poke.map(|pk| (me.p2() - pk).dot(n)) {
                Some(off) if off < -POKE_TOL_M => (-1, true),
                Some(off) if off > POKE_TOL_M => (1, false),
                Some(_) => (0, false),
                None => (r.level, false),
            };
            b.cmd.rudder = rudder_to_heading(&h, &b.hull, to.x.atan2(to.y), astern);
            b.cmd.throttle = throttle;
            self.tel.count(if poke.is_some() { "ram_poke_frames" } else if r.hit_at.is_some() && r.poke.is_some() { "ram_tuck_frames" }
                else if b.inputs.grounded { "ram_pressed_frames" } else { "ram_frames" });
            if b.inputs.grounded && r.hit_at.is_none() && me.p2().distance_to(r.ram.rest) <= ram::hit_tol() {
                self.tel.count("ram_hit");
                if ram_trace() {
                    godot_print!("ram5 t={:.0} {}#{} ram_hit at=({:.0},{:.0}) v={:.1} coast=({:.0},{:.0}) hp={:.2}", now, b.name, b.ship_id, me.pos.x, me.pos.z,
                        me.speed(), r.ram.coast.x, r.ram.coast.y, me.hp_frac);
                }
                b.ram = Some(RamLeg { hit_at: Some(now), ..r });
            }
        }
        if let Some(d) = b.duel.filter(|d| d.name != "lie" && !nav.torpedo_override_active && !bouncing && nav.nav_state != NavState::Emergency) {
            b.cmd.throttle = if d.throttle < 0.0 { -1 } else { (d.throttle * 4.0).round() as i32 };
        }
        if nav.torpedo_override_active {
            self.tel.count("torp_override_frames");
        } else if let Some(d) = b.dodge.active(now) {
            let h = Hull { pos: me.p2(), vel: Vector2::new(me.vel.x, me.vel.z), heading: me.heading(), yaw: me.yaw_rate,
                rudder: b.inputs.rudder, power: b.inputs.engine_power };
            b.cmd.rudder = d.rudder(&h, &b.hull, now);
            b.cmd.throttle = d.level;
            self.tel.count("dodge_frames");
        }
        if helm_trace() && (frame + slot) % 12 == 0 {
            let my = me.p2();
            let f = Vector2::new(me.heading().sin(), me.heading().cos());
            let sdf = |p: Vector2| self.map.as_ref().map_or(f32::NAN, |m| m.bind().get_distance_impl(p.x, p.y));
            let e = self.teams.get(&b.team).and_then(|h| h.enemies.live().min_by(|x, y| x.p2().distance_to(my).total_cmp(&y.p2().distance_to(my))));
            let asp = e.map_or(f32::NAN, |e| stance::wrap(stance::bearing(my, e.p2()) - me.heading()).abs().to_degrees());
            godot_print!("helm5 t={:.0} {}#{} cls={:?} post={:?} act={} hold={} ast={} why={} hdg={:.0} want={:.0} v={:.1} cmd={} nav={} ns={} gr={} sdf={:.0} bow={:.0} stern={:.0} st_d={:.0} hr={:.0} asp={:.0} ed={:.0} dodge={} torp={} st_off={:.0} kite={} cover={} duel={} gate={} fire={} seen={} rdy={}",
                now, b.name, b.ship_id, me.class, b.plan.map(|p| p.posture), b.stance.active, b.stance.holding, b.stance.astern, b.stance.why,
                me.heading().to_degrees(), b.stance.heading.to_degrees(), me.speed(), b.cmd.throttle, nav.out_throttle, nav.get_nav_state(),
                b.inputs.grounded, sdf(my), sdf(my + f * (me.length * 0.5 + 30.0)), sdf(my - f * (me.length * 0.5 + 30.0)),
                b.plan.map_or(f32::NAN, |p| p.station.distance_to(my)), b.plan.map_or(f32::NAN, |p| p.hold_radius), asp,
                e.map_or(f32::NAN, |e| e.p2().distance_to(my)), b.dodge.active(now).map_or("-", |d| d.kind), nav.torpedo_override_active,
                b.plan.zip(e).map_or(f32::NAN, |(p, e)| stance::wrap(stance::bearing(my, p.station) - stance::bearing(my, e.p2())).to_degrees()),
                b.plan.is_some_and(|p| p.kite), b.plan.is_some_and(|p| p.cover), b.duel.map_or("-", |d| d.name),
                b.last_gate, b.cmd.fire, me.seen, b.inputs.ready_guns);
        }
        if now < b.fired_on_until && frame % 3 == 0 && rudder_trace_on() {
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
        let at = |s: &ShipState, tr: f32| s.p2() + Vector2::new(s.vel.x, s.vel.z) * tr;
        let ours = |e: &crate::projectile::manager::ShellLandingEntry, tr: f32| {
            let land = Vector2::new(e.landing_x, e.landing_z);
            let d = land.distance_to(at(&me, tr));
            !shell_attr_on() || !self.snap.allies_of(me.team).any(|a| a.id != me.id && land.distance_to(at(a, tr)) < d)
        };
        let aimed: Vec<_> = shells.iter().filter(|(e, tr)| ours(e, *tr)).collect();
        if let Some(t) = aimed.iter().map(|(_, tr)| *tr).reduce(f32::max) {
            b.fired_on_until = b.fired_on_until.max(now + t as f64);
        }
        for (e, tr) in &aimed {
            if let Some(src) = shell_source(en, e).filter(|_| !e.secondary) {
                b.reads.note(src.id, now + *tr as f64, e.is_he);
            }
        }
        if let Some((e, _)) = aimed.iter().max_by(|a, b| a.0.caliber.total_cmp(&b.0.caliber)) {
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
        b.dodge.plan = pick.map(|(side, hold, level, heading, kind)| dodge::Plan { side, turn_until: now + hold as f64, level, heading, until, kind });
        self.tel.count(pick.map_or("dodge_lie", |p| p.4));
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

    fn guns_dark(&self, i: usize) -> Option<&'static str> {
        let b = &self.bots[i];
        let (Some(p), Some(me)) = (b.plan, self.snap.get(b.ship_id)) else { return None };
        if b.ram.and_then(|r| r.poke).is_some_and(|pk| pk.distance_to(me.p2()) <= 2.0 * POKE_TOL_M) {
            return None;
        }
        if b.assign.dark_latch && !b.pinned && p.posture != Posture::Disengage {
            return Some("dark_latch");
        }
        if me.seen {
            return None;
        }
        match p.posture {
            Posture::TorpRun => Some("dark_torp_run"),
            Posture::Disengage => Some("dark_disengage"),
            Posture::Engage if p.cover => {
                let (Some(vis), Some(h)) = (&self.vis, self.teams.get(&b.team)) else { return None };
                let vis = vis.bind();
                vis.cell_of(me.p2()).is_none_or(|k| h.field.seen_at_all(&vis, k, me.conceal.max(me.gun_range)) && !h.field.shielded(&vis, k))
                    .then_some("dark_cover_exposed")
            }
            Posture::Engage => None,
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
        let apt = b.apt;
        let in_range = |t: &ShipState| me.pos.distance_to(t.pos) <= me.gun_range;
        b.alt = b.alt.filter(|&(id, until)| now < until && en.shootable(id, now, apt).is_some_and(|(t, _)| in_range(&t)));
        let primary = b.assign.target.and_then(|id| en.shootable(id, now, apt)).map(|(t, _)| t);
        if let Some((id, _)) = b.alt {
            let (t, _) = en.shootable(id, now, apt).unwrap();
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
        let alt = en.shootables(now, b.apt)
            .filter(|(t, _)| in_range(t) && Some(t.id) != b.assign.target && self.shots.clear(g, my, t.p2()))
            .min_by(|(a, ma), (c, mc)| mc.total_cmp(ma).then_with(|| a.pos.distance_to(me.pos).total_cmp(&c.pos.distance_to(me.pos))))
            .map(|(t, _)| t);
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
            match b.gun.solve(&store, &me, &t, &live, now, time_mult, b.apt.reads_turns(), b.inputs.loaded_ammo) {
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
        let unseen = me.torp_boat() && !me.seen && b.smoke_fight.is_none() && dd_hold_on();
        b.cmd.fire = in_range && blocked.is_none() && !hold && !dark && !unseen;
        b.last_gate = if !in_range { "out_of_range" } else if let Some(k) = blocked { k } else if hold { "sync_hold" } else if dark { "dark" }
            else if unseen { "dd_unseen" } else { "fire" };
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

    fn smoke_closing(&self, me: &ShipState, now: f64) -> bool {
        self.teams.get(&me.team).is_some_and(|h| {
            let seen: Vec<&ShipState> = h.enemies.live().collect();
            self.smoke_window(me, &seen, f32::INFINITY, now) < SMOKE_RUN_LEAD_S
        })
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

    /// Leave the cloud when it fades, a sensor finds us, an enemy closes inside SMOKE_LEAVE_M or a sensor's reach (or will
    /// within SMOKE_RUN_LEAD_S), or the target is gone or dark; a threat ends it into the defensive hold for what is left.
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
        } else if self.smoke_closing(me, now) {
            "smoke_fight_run"
        } else if !self.teams.get(&me.team).is_some_and(|h| h.enemies.shootable(id, now, b.apt).is_some()) {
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
        self.w.sec = Some(crate::combat::stance_sec::SecCache::new_gd());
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
        let cin = read("in");
        let cout = read("out");
        let classes = [HullClass::Bb, HullClass::Ca, HullClass::Dd, HullClass::Cv];
        let mut cal = Calib::default();
        for a in classes {
            let ca = if a == HullClass::Cv { HullClass::Bb } else { a };
            if let Some(&v) = cin.get(&format!("{a:?}")).or_else(|| cin.get(&format!("{ca:?}"))) {
                cal.in_k[a as usize] = v;
            }
            for b in classes {
                let cb = if b == HullClass::Cv { HullClass::Bb } else { b };
                if let Some(&v) = cout.get(&format!("{a:?}>{b:?}")).or_else(|| cout.get(&format!("{ca:?}>{cb:?}"))) {
                    cal.out_k[a as usize][b as usize] = v;
                }
            }
        }
        self.w.calib = cal;
        self.w.calib_stance = d.get("stance").and_then(|v| v.try_to::<VarDictionary>().ok()).map(|m| m.iter_shared()
            .filter_map(|(k, v)| {
                let a = v.try_to::<VarArray>().ok()?;
                (a.len() == stance::PARTS).then(|| (k.to_string(), std::array::from_fn(|i| a.at(i).to_f32())))
            }).collect()).unwrap_or_default();
    }

    #[func]
    fn set_target_live(&mut self, id: i64, pools: PackedFloat32Array, fires: PackedFloat32Array, fire_k: f32) {
        let fires = fires.as_slice().chunks_exact(4).map(|c| (Vector3::new(c[0], c[1], c[2]), c[3] > 0.5)).collect();
        let pools = std::array::from_fn(|i| pools.get(i).unwrap_or(f32::INFINITY));
        self.w.live.insert(id, TargetLive { pools, fires, fire_k });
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

    /// [pos x, y, z, vel x, z, rot, time, observed, ghost] per unspotted enemy contact on `team`.
    #[func]
    fn set_contacts(&mut self, team: i32, ids: PackedInt64Array, data: PackedFloat64Array) {
        let map = self.w.contacts_in.entry(team).or_default();
        map.clear();
        for (&id, c) in ids.as_slice().iter().zip(data.as_slice().chunks_exact(9)) {
            map.insert(id, enemies::ContactIn {
                pos: Vector3::new(c[0] as f32, c[1] as f32, c[2] as f32),
                vel: Vector2::new(c[3] as f32, c[4] as f32),
                rot: c[5] as f32,
                time: c[6],
                observed: c[7] > 0.5,
                ghost: c[8] > 0.5,
            });
        }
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
            loaded_ammo: v.get(26).filter(|&&a| a >= 0.0).map(|&a| a as usize),
            active_spot: v.get(27).copied().unwrap_or(0.0),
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
    fn set_bear(&mut self, id: i64, profile: PackedFloat32Array) {
        self.w.bear.insert(id, profile.to_vec());
    }

    #[func]
    fn set_duel_force(&mut self, id: i64, option: GString) {
        self.w.duel_force.insert(id, option.to_string());
    }

    /// `k`: add_bot's kinematics in its order, turning_circle_radius .. turn_tightening.
    #[func]
    fn set_kin(&mut self, id: i64, k: PackedFloat32Array) {
        let k = k.as_slice();
        if k.len() < 11 {
            return;
        }
        self.w.kin.insert(id, crate::nav::types::ShipParams { turning_circle_radius: k[0], rudder_response_time: k[1],
            acceleration_time: k[2], deceleration_time: k[3], max_speed: k[4], reverse_speed_ratio: k[5], ship_length: k[6],
            ship_beam: k[7], turn_speed_loss: k[8], linear_drag: k[9], turn_tightening: k[10] });
    }

    #[func]
    fn sec_cache(&self) -> Option<Gd<crate::combat::stance_sec::SecCache>> {
        self.w.sec.clone()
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
        if duel_trace() {
            let d = t.p2().distance_to(me.p2());
            let asp = stance::wrap(stance::bearing(t.p2(), me.p2()) - t.heading()).abs().to_degrees();
            let pools = w.live.get(&t.id).map_or([f32::INFINITY; 4], |l| l.pools);
            let pv = fire_of(&w.curves, me, t, b.gun.pairs.get(&t.id).map(|q| &q.keys)).map(|f| f.read(Some(a.shot)))
                .map_or(f32::NAN, |f| f.salvo(d, asp, &pools, me.barrels).0 / b.gun_nodes.len().max(1) as f32);
            godot_print!("VOL5 t={:.2} id={} guns={} d={:.0} asp={:.0} pools={:?} ammo={} aim_v={:.0} curve_pv={:.0}", now, me.id, guns, d, asp, pools, a.shot, a.value, pv);
        }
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
        let mut cols = VarArray::new();
        for l in h.flanks.iter().flat_map(|f| f.groups.iter()).filter_map(|g| g.line.as_ref()) {
            for id in &l.ids {
                let grow = self.w.bots.iter().find(|o| o.ship_id == *id).map_or(0.0, |o| o.sector_grow);
                let Some(c) = l.column(*id).map(|c| c.with_margin(c.margin + grow)) else { continue };
                let mut e = VarDictionary::new();
                e.set("ship", *id);
                let (near, far) = (l.r + FAN_DRAW_NEAR_M, (l.r - FAN_DRAW_FAR_M).max(0.0));
                let mut lines = VarArray::new();
                for pl in c.outline(near, far) {
                    lines.push(&pl.iter().map(|q| v3(*q)).collect::<PackedVector3Array>().to_variant());
                }
                e.set("outline", &lines);
                cols.push(&e.to_variant());
            }
        }
        d.set("columns", &cols);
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
        if let Some(c) = b.column {
            d.set("column", format!("{:.2}°..{:.2}° +{:.1} km", c.a0.to_degrees(), c.a1.to_degrees(), c.margin / 1000.0));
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
        d.set("src", b.why[0]);
        d.set("lights", b.lights);
        d.set("hunt", b.plan.is_some_and(|p| p.hunt));
        d.set("reason", b.why[1]);
        d.set("run_decline", b.why[2]);
        d.set("torp_target", b.torp_target.unwrap_or(0));
        d.set("throttle", b.cmd.throttle);
        d.set("smoke_until", if b.smoke_fight.is_none() { b.smoked_at + b.inputs.smoke_hold_s as f64 } else { f64::NEG_INFINITY });
        if let Some(me) = self.w.snap.get(b.ship_id) {
            d.set("seen", me.seen);
            d.set("hp", me.hp_frac);
        }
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

#[cfg(test)]
mod team_ttw_tests {
    use super::{team_ttw, Fight};

    #[test]
    fn lone_duel_matches_trade() {
        let w = team_ttw(&[Fight { on_me: 0.01, others: 0.0, mine: 0.02 }], 1000.0).unwrap();
        assert!((w - 50.0).abs() < 1e-2);
    }

    #[test]
    fn team_fire_shortens_and_unanswered_runs_to_the_end() {
        let alone = team_ttw(&[Fight { on_me: 0.001, others: 0.0, mine: 0.001 }, Fight { on_me: 0.001, others: 0.0, mine: 0.001 }], 5000.0).unwrap();
        let helped = team_ttw(&[Fight { on_me: 0.001, others: 0.01, mine: 0.001 }, Fight { on_me: 0.001, others: 0.01, mine: 0.001 }], 5000.0).unwrap();
        assert!(helped < alone / 5.0);
        let stuck = team_ttw(&[Fight { on_me: 0.0001, others: 0.0, mine: 0.0 }], 300.0).unwrap();
        assert!((stuck - 300.0).abs() < 1e-2 && stuck < 1.0 / 0.0001);
    }
}
