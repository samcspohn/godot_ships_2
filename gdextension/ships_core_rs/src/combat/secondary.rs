use std::collections::HashMap;

use godot::builtin::{AnyArray, VarArray};
use godot::classes::{Engine, Node, Node3D, Object, Resource, RigidBody3D, SceneTree};
use godot::prelude::*;

use crate::ballistics::drag_v2::ProjectilePhysicsWithDragV2 as Drag;
use crate::combat::turret::{GunStats, Turret};
use crate::names::names;
use crate::nav::map::NavigationMap;
use crate::variant_cast::VariantCast;

names!(guns, get_params, get_shell_params, super_structure, reload_time, reload, can_fire, team, team_id, id, get_map,
    get_ship_entry, get_rid, fires_full_salvo, _fire_auto, _fire_manual;);

thread_local! {
    // Dropping StringNames after engine shutdown panics.
    static NAMES: std::mem::ManuallyDrop<Names> = std::mem::ManuallyDrop::new(Names::new());
}

const SEQ_FIRE_DELAY_S: f64 = 0.2;
const AIM_SOLVE_INTERVAL_S: f64 = 1.0 / 6.0;

fn horizontal(a: Vector3, b: Vector3) -> f64 {
    let mut d = a - b;
    d.y = 0.0;
    d.length() as f64 - 0.001
}

struct Gun {
    node: Gd<Node3D>,
    sub: usize,
    target: Option<InstanceId>,
    can_shoot: bool,
    manual: bool,
}

struct Sub {
    shell: Gd<Resource>,
    stats: GunStats,
    reload: f64,
}

/// Ballistic clearance for one retarget pass: SecondaryController_'s old sim_can_shoot_over_terrain.
struct Clearance {
    map: Option<Gd<NavigationMap>>,
    space: Option<Gd<godot::classes::PhysicsDirectSpaceState3D>>,
    world: Option<Gd<Node>>,
    exclude: VarArray,
    team: i64,
}

impl Clearance {
    fn clear(&self, t: &Turret, lead: Vector3, shell: &Gd<Resource>) -> bool {
        let from = t.muzzles_position();
        let sol = Drag::calculate_launch_vector_impl(from, lead, shell);
        let Ok(v) = sol.at(0).try_to::<Vector3>() else { return false };
        let r = Drag::sim_can_shoot_over_terrain_impl(from, v, sol.at(1).to_f64(), shell, self.map.clone(), self.space.clone(),
            self.exclude.clone(), self.world.clone(), true);
        if r.get("terrain_blocked").is_some_and(|b| b.to_bool()) {
            return false;
        }
        if !r.get("obb_hit").is_some_and(|b| b.to_bool()) {
            return true;
        }
        let hit = r.get("obb_collider").and_then(|c| c.try_to::<Gd<Object>>().ok())
            .filter(|c| c.has_meta("ship")).and_then(|c| c.get_meta("ship").try_to::<Gd<Object>>().ok());
        hit.is_none_or(|s| NAMES.with(|n| team_of(&s, n)) != Some(self.team))
    }
}

fn team_of(ship: &Gd<Object>, n: &Names) -> Option<i64> {
    ship.get(&n.team).try_to::<Gd<Object>>().ok().map(|t| t.get(&n.team_id).to_i64())
}

/// SecondaryController_'s per-frame server work: auto targeting, aiming, manual aim and sequential fire.
#[derive(GodotClass)]
#[class(base = RefCounted, init)]
pub struct SecondaryBattery {
    base: Base<RefCounted>,
    controller: Option<Gd<Object>>,
    ship: Option<Gd<RigidBody3D>>,
    subs: Vec<Gd<Object>>,
    guns: Vec<Gun>,
    num_guns: usize,
    seq_timer: f64,
    solve_t: f64,
    active: bool,
    exclude: Option<Rid>,
    rng: u64,
}

#[godot_api]
impl SecondaryBattery {
    #[func]
    fn setup(&mut self, controller: Gd<Object>, ship: Gd<RigidBody3D>, sub_controllers: AnyArray) {
        NAMES.with(|n| {
            self.subs = sub_controllers.iter_shared().filter_map(|s| s.try_to::<Gd<Object>>().ok()).collect();
            self.guns = self.subs.iter().enumerate().flat_map(|(i, s)| {
                s.get(&n.guns).to_any_array().iter_shared().filter_map(|g| g.try_to::<Gd<Node3D>>().ok())
                    .map(move |node| Gun { node, sub: i, target: None, can_shoot: false, manual: false }).collect::<Vec<_>>()
            }).collect();
            self.rng = (ship.get(&n.id).to_i64() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            self.solve_t = (self.next() % 1000) as f64 / 1000.0 * AIM_SOLVE_INTERVAL_S;
        });
        self.controller = Some(controller);
        self.ship = Some(ship);
    }

    /// One physics frame; `enemies` (the team's valid targets) only on retarget frames. Returns `active`.
    #[func]
    #[allow(clippy::too_many_arguments)]
    fn tick(&mut self, delta: f64, enabled: bool, priority: Variant, target_offset: Vector3, aim_point: Variant, fire_held: bool,
            just_switched: bool, enemies: Variant, time_mult: f32) -> bool {
        let Some(ship) = self.ship.clone() else { return false };
        let subs = self.subs_now();
        if !enabled {
            for g in &mut self.guns {
                (g.target, g.can_shoot) = (None, false);
                let mut t = Turret::load(g.node.clone());
                t.gun_home(delta, subs[g.sub].stats.traverse);
                t.store();
            }
            return self.active;
        }
        let ship_pos = ship.get_global_position();
        let max_range = subs.iter().map(|s| s.stats.range).fold(0.0, f64::max);
        let mut active = self.manual(delta, aim_point.try_to::<Vector3>().ok(), fire_held, ship_pos, &subs, max_range);
        active |= just_switched;
        let priority = priority.try_to::<Gd<Object>>().ok().map(|o| o.instance_id());
        if let Ok(en) = enemies.try_to::<AnyArray>() {
            self.retarget(en, priority, target_offset, ship_pos, &subs, max_range, time_mult, active);
        }
        self.solve_t += delta;
        let solve = self.solve_t >= AIM_SOLVE_INTERVAL_S;
        if solve {
            self.solve_t = 0.0;
        }
        let auto = self.aim(priority, target_offset, ship_pos, &subs, delta, solve, time_mult);
        if !auto && !active {
            self.active = false;
            return false;
        }
        self.active = true;
        if self.num_guns > 0 {
            let min_reload = subs.iter().map(|s| s.reload).fold(f64::INFINITY, f64::min);
            let aimed = self.guns.iter().filter(|g| g.target.is_some()).count();
            let delay = SEQ_FIRE_DELAY_S.min(min_reload / aimed as f64);
            self.seq_timer += delta;
            while self.seq_timer >= 0.0 {
                self.seq_timer -= delay;
                if !self.fire_auto() {
                    break;
                }
            }
        }
        true
    }

    #[func]
    fn manual_guns(&self) -> VarArray {
        self.guns.iter().filter(|g| g.manual).map(|g| g.node.to_variant()).collect()
    }

    /// Whether any gun has an auto target.
    #[func]
    fn shooting(&self) -> bool {
        self.guns.iter().any(|g| g.target.is_some())
    }
}

impl SecondaryBattery {
    fn next(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = (self.next() % (i as u64 + 1)) as usize;
            v.swap(i, j);
        }
    }

    fn subs_now(&self) -> Vec<Sub> {
        NAMES.with(|n| self.subs.iter().map(|s| {
            let mut s = s.clone();
            let params = s.call(&n.get_params, &[]).try_to::<Gd<Resource>>().expect("SecSubController.get_params");
            let shell = s.call(&n.get_shell_params, &[]).try_to::<Gd<Resource>>().expect("SecSubController.get_shell_params");
            Sub { reload: params.get(&n.reload_time).to_f64(), stats: GunStats::of(&params), shell }
        }).collect())
    }

    fn ready(node: &Gd<Node3D>) -> bool {
        NAMES.with(|n| node.get(&n.reload).to_f64() >= 1.0 && node.get(&n.can_fire).to_bool())
    }

    fn manual(&mut self, delta: f64, aim_point: Option<Vector3>, fire_held: bool, ship_pos: Vector3, subs: &[Sub], max_range: f64) -> bool {
        for g in &mut self.guns {
            g.manual = false;
        }
        let Some(ap) = aim_point else { return false };
        let flat = Vector3::new(ship_pos.x, 0.0, ship_pos.z);
        let off = ap - flat;
        let ap = off.normalized_or_zero() * off.length().min(max_range as f32) + flat;
        let mut active = false;
        for g in &mut self.guns {
            let s = &subs[g.sub];
            let mut t = Turret::load(g.node.clone());
            if horizontal(ap, ship_pos) < s.stats.range && t.bearing_valid(ap) {
                active = true;
                (g.manual, g.target, g.can_shoot) = (true, None, false);
                t.gun_aim(ap, delta, false, false, ship_pos, &s.stats, &s.shell);
                t.store();
            }
        }
        if !fire_held {
            self.seq_timer = 0.0;
            return active;
        }
        self.seq_timer += delta;
        let delay = SEQ_FIRE_DELAY_S.min(subs.iter().map(|s| s.reload).fold(f64::INFINITY, f64::min));
        while self.seq_timer >= delay {
            self.seq_timer -= delay;
            self.fire_manual();
        }
        active
    }

    fn fire_manual(&mut self) {
        let Some(mut c) = self.controller.clone() else { return };
        NAMES.with(|n| {
            let full = c.call(&n.fires_full_salvo, &[]).to_bool();
            for g in self.guns.iter().filter(|g| g.manual) {
                if Self::ready(&g.node) {
                    c.call(&n._fire_manual, &[g.node.to_variant()]);
                    if !full {
                        return;
                    }
                }
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn retarget(&mut self, enemies: AnyArray, priority: Option<InstanceId>, target_offset: Vector3, ship_pos: Vector3, subs: &[Sub],
            max_range: f64, time_mult: f32, clear_manual: bool) {
        let mut es: Vec<(Gd<RigidBody3D>, f32)> = enemies.iter_shared().filter_map(|e| e.try_to::<Gd<RigidBody3D>>().ok())
            .map(|e| { let d = e.get_global_position().distance_to(ship_pos); (e, d) })
            .filter(|(_, d)| *d as f64 <= max_range).collect();
        es.sort_by(|a, b| (priority != Some(a.0.instance_id())).cmp(&(priority != Some(b.0.instance_id())))
            .then(a.1.total_cmp(&b.1)));
        self.num_guns = 0;
        if es.is_empty() {
            for g in self.guns.iter_mut().filter(|g| clear_manual || !g.manual) {
                (g.target, g.can_shoot) = (None, false);
            }
            return;
        }
        let Some(clear) = self.clearance() else { return };
        let foes: Vec<(InstanceId, Vector3, Vector3)> = NAMES.with(|n| es.iter().map(|(e, _)| {
            let pos = if priority == Some(e.instance_id()) {
                e.to_global(target_offset)
            } else {
                e.get(&n.super_structure).try_to::<Gd<Node3D>>().map_or(e.get_global_position(), |s| s.get_global_position())
            };
            (e.instance_id(), pos, e.get_linear_velocity() / time_mult)
        }).collect());
        let mut leads: HashMap<(usize, InstanceId), Vector3> = HashMap::new();
        let mut num = 0;
        for g in &mut self.guns {
            (g.target, g.can_shoot) = (None, false);
            if g.manual {
                continue;
            }
            let s = &subs[g.sub];
            let t = Turret::load(g.node.clone());
            let gun_pos = g.node.get_global_position();
            for &(id, pos, vel) in &foes {
                if horizontal(pos, ship_pos) >= s.stats.range {
                    continue;
                }
                let lead = match leads.get(&(g.sub, id)) {
                    Some(&l) => l,
                    None => {
                        let sol = Drag::calculate_leading_launch_vector_impl(gun_pos, pos, vel, &s.shell);
                        let Some(l) = sol.at(0).try_to::<Vector3>().ok().and_then(|_| sol.at(2).try_to::<Vector3>().ok()) else { continue };
                        leads.insert((g.sub, id), l);
                        l
                    }
                };
                if t.bearing_valid(pos) && clear.clear(&t, lead, &s.shell) {
                    (g.target, g.can_shoot) = (Some(id), true);
                    num += 1;
                    break;
                }
            }
        }
        self.num_guns = num;
    }

    fn clearance(&mut self) -> Option<Clearance> {
        let ship = self.ship.clone()?;
        let root = Engine::singleton().get_main_loop()?.cast::<SceneTree>().get_root();
        let world = root.get_node_or_null("PrecisionPhysicsWorld");
        NAMES.with(|n| {
            if self.exclude.is_none() {
                if let Some(mut w) = world.clone() {
                    let entry = w.call(&n.get_ship_entry, &[ship.to_variant()]).try_to::<VarDictionary>().unwrap_or_default();
                    self.exclude = entry.get("obb_body").and_then(|b| b.try_to::<Gd<Object>>().ok())
                        .map(|mut b| b.call(&n.get_rid, &[]).to::<Rid>());
                }
            }
            let map = root.get_node_or_null("NavigationMapManager")
                .and_then(|mut m| m.call(&n.get_map, &[]).try_to::<Gd<NavigationMap>>().ok());
            Some(Clearance {
                map,
                space: ship.get_world_3d().and_then(|w| w.get_direct_space_state()),
                world,
                exclude: self.exclude.iter().map(|r| r.to_variant()).collect(),
                team: team_of(&ship.clone().upcast(), n)?,
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn aim(&mut self, priority: Option<InstanceId>, target_offset: Vector3, ship_pos: Vector3, subs: &[Sub], delta: f64, solve: bool,
            time_mult: f32) -> bool {
        let mut active = false;
        let mut leads: HashMap<(usize, InstanceId), Option<Vector3>> = HashMap::new();
        NAMES.with(|n| for g in &mut self.guns {
            if g.manual {
                continue;
            }
            let s = &subs[g.sub];
            let aiming = g.target.is_some() && g.can_shoot;
            if !solve && aiming && Turret::gun_track(&g.node, delta, &s.stats) {
                active = true;
                continue;
            }
            let mut t = Turret::load(g.node.clone());
            let foe = g.target.filter(|_| g.can_shoot).map(|id| (id, Gd::<RigidBody3D>::try_from_instance_id(id).ok()));
            let e = match foe {
                None => {
                    active |= t.gun_home(delta, s.stats.traverse);
                    t.store();
                    continue;
                }
                Some((_, None)) => {
                    (g.target, g.can_shoot) = (None, false);
                    active |= t.gun_home(delta, s.stats.traverse);
                    t.store();
                    continue;
                }
                Some((_, Some(e))) => e,
            };
            let pos = if priority == Some(e.instance_id()) {
                e.to_global(target_offset)
            } else {
                e.get(&n.super_structure).try_to::<Gd<Node3D>>().map_or(e.get_global_position(), |s| s.get_global_position())
            };
            let gun_pos = g.node.get_global_position();
            let lead = *leads.entry((g.sub, e.instance_id())).or_insert_with(|| {
                let sol = Drag::calculate_leading_launch_vector_impl(gun_pos, pos, e.get_linear_velocity() / time_mult, &s.shell);
                sol.at(2).try_to::<Vector3>().ok().filter(|_| horizontal(pos, ship_pos) < s.stats.range)
            });
            let valid = horizontal(pos, ship_pos) < s.stats.range && t.bearing_valid(pos);
            match lead {
                Some(l) if l != Vector3::ZERO && valid => {
                    t.gun_aim(l, delta, false, false, ship_pos, &s.stats, &s.shell);
                    active = true;
                }
                _ => {
                    g.can_shoot = false;
                    active |= t.gun_home(delta, s.stats.traverse);
                }
            }
            t.store();
        });
        active
    }

    /// Fires one ready gun at a random target; false when none is ready.
    fn fire_auto(&mut self) -> bool {
        let Some(mut c) = self.controller.clone() else { return false };
        let mut targets: Vec<InstanceId> = Vec::new();
        for g in self.guns.iter().filter(|g| g.can_shoot && !g.manual) {
            if let Some(t) = g.target.filter(|t| !targets.contains(t)) {
                targets.push(t);
            }
        }
        self.shuffle(&mut targets);
        for e in targets {
            let mut idx: Vec<usize> = (0..self.guns.len()).filter(|&i| self.guns[i].target == Some(e) && self.guns[i].can_shoot && !self.guns[i].manual).collect();
            self.shuffle(&mut idx);
            let Ok(foe) = Gd::<Object>::try_from_instance_id(e) else { continue };
            if let Some(&i) = idx.iter().find(|&&i| Self::ready(&self.guns[i].node)) {
                NAMES.with(|n| c.call(&n._fire_auto, &[self.guns[i].node.to_variant(), foe.to_variant()]));
                return true;
            }
        }
        false
    }
}
