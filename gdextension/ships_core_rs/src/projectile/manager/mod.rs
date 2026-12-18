use godot::classes::{
    Camera3D, INode, Node, Node3D, PhysicsDirectSpaceState3D, PhysicsRayQueryParameters3D, Resource,
};
use godot::prelude::*;
use crate::variant_cast::VariantCast;
use std::collections::BTreeMap;

use crate::nav::map::NavigationMap;
use crate::projectile::armor::registry::ArmorRegistry;
use crate::projectile::armor::RaycastCache;
use crate::projectile::data::ProjectileData;

mod armor_api;
pub(crate) mod ev;
mod fire;
mod lifecycle;
mod survey;
pub(crate) mod point_store;
mod point_worker;
pub(crate) mod stance_cells;
pub(crate) mod util;

fn sat_w(v: &[f64]) -> [f32; 4] {
    std::array::from_fn(|i| v.get(i).copied().unwrap_or(1.0) as f32)
}

/// Matches GDScript HitResult.
pub mod hit_result {
    pub const PENETRATION: i32 = 0;
    pub const RICOCHET: i32 = 1;
    pub const OVERPENETRATION: i32 = 2;
    pub const SHATTER: i32 = 3;
    pub const NOHIT: i32 = 4;
    pub const CITADEL: i32 = 5;
    pub const WATER: i32 = 6;
}

pub const SHELL_GRID_CELL: f32 = 500.0;
pub const SHELL_GRID_MIN: f32 = -17500.0;
pub const SHELL_GRID_MAX: f32 = 17500.0;
pub const SHELL_GRID_DIM: i32 = 70;

/// Predicted impact record, used for bot shell dodging.
#[derive(Clone, Copy, Debug, Default)]
pub struct ShellLandingEntry {
    pub shell_id: i32,
    pub landing_x: f32,
    pub landing_z: f32,
    /// Total flight time in shell-time units.
    pub time_to_impact: f32,
    /// current_time when the shell was fired.
    pub fire_time: f32,
    pub caliber: f32,
    /// Firing team, -1 if unknown.
    pub team_id: i32,
    pub landing_vx: f32,
    pub landing_vz: f32,
    /// Half-length of the danger line (steeper = shorter).
    pub threat_half_len: f32,
    /// HE rather than AP: what a player reads off the tracer.
    pub is_he: bool,
    pub secondary: bool,
}

#[derive(Default)]
pub struct ArmorRayCacheEntry {
    pub rays: RaycastCache,
    pub last_used_frame: u64,
}

#[derive(GodotClass)]
#[class(base = Node, rename = _ProjectileManager)]
pub struct ProjectileManager {
    base: Base<Node>,

    #[var(get = get_shell_time_multiplier, set = set_shell_time_multiplier)]
    pub(crate) shell_time_multiplier: f64,
    pub(crate) current_time: f64,
    pub(crate) client_time: f64,
    pub(crate) time_since_sync: f64,
    pub(crate) time_synced: bool,

    #[var(get = get_next_id, set = set_next_id)]
    pub(crate) next_id: i32,
    /// VarArray, not Array<Gd<ProjectileData>>: the C++ uses null Refs as empty
    /// slots (see the `!p.is_valid()` skip in _physics_process) and gdext's
    /// typed array cannot hold nil. This also matches the C++
    /// ADD_PROPERTY(Variant::ARRAY, "projectiles") declaration.
    #[var(get = get_projectiles, set = set_projectiles)]
    pub(crate) projectiles: VarArray,
    #[var(get = get_ids_reuse, set = set_ids_reuse)]
    pub(crate) ids_reuse: VarArray,
    #[var(get = get_shell_param_ids, set = set_shell_param_ids)]
    pub(crate) shell_param_ids: VarDictionary,
    #[var(get = get_bullet_id, set = set_bullet_id)]
    pub(crate) bullet_id: i32,
    /// Monotonically-increasing unique shell identifier.
    pub(crate) next_shell_uid: u32,

    #[var(get = get_gpu_renderer, set = set_gpu_renderer)]
    pub(crate) gpu_renderer: Option<Gd<Node>>,

    pub(crate) ray_query: Option<Gd<PhysicsRayQueryParameters3D>>,
    pub(crate) mesh_ray_query: Option<Gd<PhysicsRayQueryParameters3D>>,

    #[var(get = get_compute_particle_system, set = set_compute_particle_system)]
    pub(crate) compute_particle_system: Option<Gd<Node>>,
    #[var(get = get_trail_template, set = set_trail_template)]
    pub(crate) trail_template: Option<Gd<Resource>>,
    #[var(get = get_camera, set = set_camera)]
    pub(crate) camera: Option<Gd<Camera3D>>,

    // Cached autoload references. `Option<Gd<Node>>` rather than the C++ raw
    // `Node*`, so a freed autoload is a checked failure instead of a dangling
    // dereference in _physics_process.
    pub(crate) armor_interaction: Option<Gd<Node>>,
    pub(crate) armor_sim_logger: Option<Gd<Node>>,
    pub(crate) precision_physics_world: Option<Gd<Node>>,
    pub(crate) navigation_map_manager: Option<Gd<Node>>,
    pub(crate) navigation_map: Option<Gd<NavigationMap>>,
    pub(crate) tcp_thread_pool: Option<Gd<Node>>,
    pub(crate) sound_effect_manager: Option<Gd<Node>>,

    /// Shell landing spatial grid, for bot shell dodging.
    pub(crate) shell_grid: Vec<Vec<i32>>,
    /// BTreeMap, not HashMap: get_shells_near_position iterates this and Rust's
    /// HashMap randomises order per process.
    pub(crate) shell_landings: BTreeMap<i32, ShellLandingEntry>,
    pub(crate) armor_ray_cache: BTreeMap<u64, ArmorRayCacheEntry>,
    /// Per-ship armour meshes: the narrowphase the walk runs against.
    pub(crate) armor: ArmorRegistry,
    pub(crate) point_worker: Option<point_worker::PointWorker>,
    pub(crate) point_store: point_store::Store,
    /// Ship-space armour snapshots handed to point-table jobs, per target instance.
    pub(crate) point_meshes: BTreeMap<i64, std::sync::Arc<crate::projectile::armor::mesh::ArmorMesh>>,
}

#[godot_api]
impl INode for ProjectileManager {
    fn init(base: Base<Node>) -> Self {
        Self {
            base,
            shell_time_multiplier: 2.0,
            current_time: 0.0,
            client_time: 0.0,
            time_since_sync: 0.0,
            time_synced: false,
            next_id: 0,
            projectiles: VarArray::new(),
            ids_reuse: VarArray::new(),
            shell_param_ids: VarDictionary::new(),
            bullet_id: 0,
            next_shell_uid: 0,
            gpu_renderer: None,
            ray_query: None,
            mesh_ray_query: None,
            compute_particle_system: None,
            trail_template: None,
            camera: None,
            armor_interaction: None,
            armor_sim_logger: None,
            precision_physics_world: None,
            navigation_map_manager: None,
            navigation_map: None,
            tcp_thread_pool: None,
            sound_effect_manager: None,
            shell_grid: Vec::new(),
            shell_landings: BTreeMap::new(),
            armor_ray_cache: BTreeMap::new(),
            armor: ArmorRegistry::default(),
            point_worker: None,
            point_store: Default::default(),
            point_meshes: BTreeMap::new(),
        }
    }

    fn ready(&mut self) {
        self.ready_impl();
    }

    fn process(&mut self, delta: f64) {
        self.process_impl(delta);
    }

    fn physics_process(&mut self, delta: f64) {
        self.physics_process_impl(delta);
    }
}

// _init_compute_trails MUST stay bound: _ready connects it BY NAME to a
// SceneTreeTimer timeout signal (projectile_manager.cpp:319), so no
// call-site grep can see it. The C++ also binds next_pow_of_2, whose binding
// has no caller though the function is live internally.
#[godot_api]
impl ProjectileManager {
    #[func]
    pub(crate) fn get_shell_time_multiplier(&self) -> f64 {
        self.shell_time_multiplier
    }
    #[func]
    pub(crate) fn set_shell_time_multiplier(&mut self, value: f64) {
        self.set_shell_time_multiplier_impl(value);
    }
    #[func]
    pub(crate) fn get_current_time(&self) -> f64 {
        self.current_time
    }
    #[func]
    pub(crate) fn get_client_time(&self) -> f64 {
        self.client_time
    }
    #[func]
    pub(crate) fn get_next_id(&self) -> i32 {
        self.next_id
    }
    #[func]
    pub(crate) fn set_next_id(&mut self, value: i32) {
        self.next_id = value;
    }
    #[func]
    pub(crate) fn get_projectiles(&self) -> VarArray {
        self.projectiles.clone()
    }
    #[func]
    pub(crate) fn set_projectiles(&mut self, value: VarArray) {
        self.projectiles = value;
    }
    #[func]
    pub(crate) fn get_ids_reuse(&self) -> VarArray {
        self.ids_reuse.clone()
    }
    #[func]
    pub(crate) fn set_ids_reuse(&mut self, value: VarArray) {
        self.ids_reuse = value;
    }
    #[func]
    pub(crate) fn get_shell_param_ids(&self) -> VarDictionary {
        self.shell_param_ids.clone()
    }
    #[func]
    pub(crate) fn set_shell_param_ids(&mut self, value: VarDictionary) {
        self.shell_param_ids = value;
    }
    #[func]
    pub(crate) fn get_bullet_id(&self) -> i32 {
        self.bullet_id
    }
    #[func]
    pub(crate) fn set_bullet_id(&mut self, value: i32) {
        self.bullet_id = value;
    }
    #[func]
    pub(crate) fn get_last_shell_uid(&self) -> u32 {
        self.next_shell_uid.wrapping_sub(1)
    }
    #[func]
    pub(crate) fn get_gpu_renderer(&self) -> Option<Gd<Node>> {
        self.gpu_renderer.clone()
    }
    #[func]
    pub(crate) fn set_gpu_renderer(&mut self, value: Option<Gd<Node>>) {
        self.gpu_renderer = value;
    }
    #[func]
    pub(crate) fn get_compute_particle_system(&self) -> Option<Gd<Node>> {
        self.compute_particle_system.clone()
    }
    #[func]
    pub(crate) fn set_compute_particle_system(&mut self, value: Option<Gd<Node>>) {
        self.compute_particle_system = value;
    }
    #[func]
    pub(crate) fn get_trail_template(&self) -> Option<Gd<Resource>> {
        self.trail_template.clone()
    }
    #[func]
    pub(crate) fn set_trail_template(&mut self, value: Option<Gd<Resource>>) {
        self.trail_template = value;
    }
    #[func]
    pub(crate) fn get_camera(&self) -> Option<Gd<Camera3D>> {
        self.camera.clone()
    }
    #[func]
    pub(crate) fn set_camera(&mut self, value: Option<Gd<Camera3D>>) {
        self.camera = value;
    }

    #[func]
    pub(crate) fn calculate_penetration_power(
        &self,
        shell_params: Option<Gd<Resource>>,
        velocity: f64,
    ) -> f64 {
        self.calculate_penetration_power_impl(shell_params.as_ref(), velocity)
    }
    #[func]
    pub(crate) fn calculate_impact_angle(&self, velocity: Vector3, surface_normal: Vector3) -> f64 {
        self.calculate_impact_angle_impl(velocity, surface_normal)
    }
    #[func]
    pub(crate) fn find_ship(&self, node: Option<Gd<Node>>) -> Option<Gd<Object>> {
        self.find_ship_impl(node)
    }
    #[func(rename = findShip)]
    pub(crate) fn find_ship_camel(&self, node: Option<Gd<Node>>) -> Option<Gd<Object>> {
        self.find_ship_impl(node)
    }

    /// Connected BY NAME to a SceneTreeTimer in _ready; do not unbind.
    /// gdext will not register a leading-underscore fn name directly, so the
    /// Godot-side name is set explicitly.
    #[func(rename = _init_compute_trails)]
    pub(crate) fn init_compute_trails(&mut self) {
        self.init_compute_trails_impl();
    }

    #[func]
    pub(crate) fn clear_all(&mut self) {
        self.clear_all_impl();
    }
    #[func]
    pub(crate) fn sync_time(&mut self, server_time: f64) {
        self.sync_time_impl(server_time);
    }
    #[func]
    pub(crate) fn profiled_process(&mut self, delta: f64) {
        self.process_impl(delta);
    }
    #[func]
    pub(crate) fn profiled_physics_process(&mut self, delta: f64) {
        self.physics_process_impl(delta);
    }
    #[func]
    pub(crate) fn _process_trails_only(&mut self, current_time: f64) {
        self.process_trails_only_impl(current_time);
    }

    // Every GDScript caller passes all arguments, so the C++ DEFVALs on
    // fire_bullet/fire_bullet_client are not needed on the bindings.
    #[func]
    pub(crate) fn fire_bullet(
        &mut self,
        vel: Vector3,
        pos: Vector3,
        shell: Gd<Resource>,
        t: f64,
        owner: Option<Gd<Object>>,
        exclude: VarArray,
    ) -> i32 {
        self.fire_bullet_impl(vel, pos, &shell, t, owner, exclude)
    }
    #[func(rename = fireBullet)]
    pub(crate) fn fire_bullet_camel(
        &mut self,
        vel: Vector3,
        pos: Vector3,
        shell: Gd<Resource>,
        t: f64,
        owner: Option<Gd<Object>>,
        exclude: VarArray,
    ) -> i32 {
        self.fire_bullet_impl(vel, pos, &shell, t, owner, exclude)
    }
    #[func]
    pub(crate) fn fire_bullet_client(
        &mut self,
        pos: Vector3,
        vel: Vector3,
        t: f64,
        id: i32,
        shell: Gd<Resource>,
        owner: Option<Gd<Object>>,
        muzzle_blast: bool,
        basis: Basis,
    ) {
        self.fire_bullet_client_impl(pos, vel, t, id, &shell, owner, muzzle_blast, basis);
    }
    #[func(rename = fireBulletClient)]
    pub(crate) fn fire_bullet_client_camel(
        &mut self,
        pos: Vector3,
        vel: Vector3,
        t: f64,
        id: i32,
        shell: Gd<Resource>,
        owner: Option<Gd<Object>>,
        muzzle_blast: bool,
        basis: Basis,
    ) {
        self.fire_bullet_client_impl(pos, vel, t, id, &shell, owner, muzzle_blast, basis);
    }
    #[func(rename = destroyBulletRpc)]
    pub(crate) fn destroy_bullet_rpc_camel(
        &mut self,
        id: i32,
        position: Vector3,
        hit_result: i32,
        normal: Vector3,
    ) {
        self.destroy_bullet_rpc_impl(id, position, hit_result, normal);
    }
    #[func(rename = destroyBulletRpc2)]
    pub(crate) fn destroy_bullet_rpc2_camel(
        &mut self,
        id: i32,
        pos: Vector3,
        hit_result: i32,
        normal: Vector3,
    ) {
        self.destroy_bullet_rpc2_impl(id, pos, hit_result, normal);
    }
    #[func(rename = destroyBulletRpc3)]
    pub(crate) fn destroy_bullet_rpc3_camel(&mut self, data: PackedByteArray) {
        self.destroy_bullet_rpc3_impl(data);
    }
    #[func(rename = createRicochetRpc)]
    pub(crate) fn create_ricochet_rpc_camel(
        &mut self,
        original_shell_id: i32,
        new_shell_id: i32,
        ricochet_position: Vector3,
        ricochet_velocity: Vector3,
        ricochet_time: f64,
    ) {
        self.create_ricochet_rpc_impl(
            original_shell_id,
            new_shell_id,
            ricochet_position,
            ricochet_velocity,
            ricochet_time,
        );
    }
    #[func(rename = createRicochetRpc2)]
    pub(crate) fn create_ricochet_rpc2_camel(&mut self, data: PackedByteArray) {
        self.create_ricochet_rpc2_impl(data);
    }

    #[func]
    pub(crate) fn destroy_bullet_rpc(
        &mut self,
        id: i32,
        position: Vector3,
        hit_result: i32,
        normal: Vector3,
    ) {
        self.destroy_bullet_rpc_impl(id, position, hit_result, normal);
    }
    #[func]
    pub(crate) fn destroy_bullet_rpc2(
        &mut self,
        id: i32,
        pos: Vector3,
        hit_result: i32,
        normal: Vector3,
    ) {
        self.destroy_bullet_rpc2_impl(id, pos, hit_result, normal);
    }
    #[func]
    pub(crate) fn destroy_bullet_rpc3(&mut self, data: PackedByteArray) {
        self.destroy_bullet_rpc3_impl(data);
    }
    #[func]
    pub(crate) fn create_ricochet_rpc(
        &mut self,
        original_shell_id: i32,
        new_shell_id: i32,
        ricochet_position: Vector3,
        ricochet_velocity: Vector3,
        ricochet_time: f64,
    ) {
        self.create_ricochet_rpc_impl(
            original_shell_id,
            new_shell_id,
            ricochet_position,
            ricochet_velocity,
            ricochet_time,
        );
    }
    #[func]
    pub(crate) fn create_ricochet_rpc2(&mut self, data: PackedByteArray) {
        self.create_ricochet_rpc2_impl(data);
    }

    #[func]
    pub(crate) fn apply_fire_damage(
        &mut self,
        projectile: Gd<ProjectileData>,
        ship: Option<Gd<Object>>,
        hit_position: Vector3,
    ) {
        self.apply_fire_damage_impl(&projectile, ship, hit_position);
    }
    #[func]
    pub(crate) fn print_armor_debug(&self, armor_result: VarDictionary, ship: Option<Gd<Object>>) {
        self.print_armor_debug_impl(armor_result, ship);
    }
    #[func]
    pub(crate) fn validate_penetration_formula(&self) {
        self.validate_penetration_formula_impl();
    }

    #[func]
    pub(crate) fn get_shells_near_position(
        &self,
        position: Vector2,
        radius: f32,
        exclude_team_id: i32,
    ) -> VarArray {
        self.get_shells_near_position_impl(position, radius, exclude_team_id)
    }

    /// Run one shell through the live armour path and return the outcome.
    /// The bot gunnery solver's survey walk; see `sim_process_travel_impl`.
    #[func]
    pub(crate) fn sim_process_travel(
        &mut self,
        projectile: Gd<ProjectileData>,
        prev_pos: Vector3,
        t: f64,
        space_state: Option<Gd<PhysicsDirectSpaceState3D>>,
        #[opt(default = false)] log_armor: bool,
    ) -> VarDictionary {
        self.sim_process_travel_impl(projectile, prev_pos, t, space_state, log_armor)
    }

    /// Batch survey walk for BotGunnery; see `survey_walk_impl`.
    #[func]
    pub(crate) fn survey_walk(
        &mut self,
        target: Gd<Node3D>,
        owner: Gd<Object>,
        shell: Gd<Resource>,
        from: Vector3,
        points: PackedVector3Array,
        space_state: Option<Gd<PhysicsDirectSpaceState3D>>,
    ) -> PackedByteArray {
        self.survey_walk_impl(target, owner, shell, from, points, space_state)
    }

    #[func]
    pub(crate) fn armor_register_ship(&mut self, ship: Gd<Node3D>) {
        self.armor_register_ship_impl(ship)
    }
    #[func]
    pub(crate) fn armor_unregister_ship(&mut self, ship_id: i64) {
        self.armor_unregister_ship_impl(ship_id)
    }
    #[func]
    pub(crate) fn armor_add_part(
        &mut self,
        ship: Gd<Node3D>,
        part: Gd<Node3D>,
        local_xform: Transform3D,
        faces: PackedVector3Array,
        thickness: PackedFloat32Array,
        armor_type: i32,
        dynamic: bool,
    ) -> i32 {
        self.armor_add_part_impl(
            ship,
            part,
            local_xform,
            faces,
            thickness,
            armor_type,
            dynamic,
        )
    }
    #[func]
    pub(crate) fn armor_part_count(&self, ship: Gd<Node3D>) -> i32 {
        self.armor_part_count_impl(ship)
    }
    /// Closest armour hit along a ship-local segment: armor, position, normal, face_index.
    #[func]
    pub(crate) fn armor_raycast(
        &mut self,
        ship: Gd<Node3D>,
        from_local: Vector3,
        to_local: Vector3,
    ) -> VarDictionary {
        self.armor_raycast_impl(ship, from_local, to_local)
    }
    /// The armour part a ship-local point is inside, or null.
    #[func]
    pub(crate) fn armor_part_at(
        &mut self,
        ship: Gd<Node3D>,
        local_pos: Vector3,
    ) -> Option<Gd<Object>> {
        self.armor_part_at_impl(ship, local_pos)
    }

    /// Offline bake of every lattice; see `survey_bake_impl`.
    #[func]
    pub(crate) fn survey_bake(
        &mut self,
        hulls: Array<Gd<Node3D>>,
        ref_shell: Gd<Resource>,
        job_hull: PackedInt32Array,
        job_dir: PackedVector3Array,
        job_vref: PackedFloat32Array,
        job_nxny: PackedInt32Array,
        job_rect: PackedVector4Array,
        points: PackedVector3Array,
        pt_off: PackedInt32Array,
        edges: PackedFloat32Array,
        edge_off: PackedInt32Array,
        opts: VarDictionary,
    ) -> VarDictionary {
        self.survey_bake_impl(
            hulls, ref_shell, job_hull, job_dir, job_vref, job_nxny, job_rect, points, pt_off,
            edges, edge_off, opts,
        )
    }

    /// (value per shell fired as a fraction of alpha, landed share) from a
    /// baked expected-damage chunk; see `ev::ev_lookup`. (-1, -1) if malformed.
    #[func]
    pub(crate) fn ev_lookup(
        chunk: PackedByteArray,
        pen: f64,
        overmatch: f64,
        is_he: bool,
        bounce: f64,
        half_disp: Vector2,
        sigma: f32,
    ) -> Vector2 {
        ev::ev_lookup(
            chunk.as_slice(),
            pen,
            overmatch,
            is_he,
            bounce,
            half_disp.x,
            half_disp.y,
            sigma,
        )
        .map_or(Vector2::new(-1.0, -1.0), |(v, l)| Vector2::new(v, l))
    }

    /// (heavy, medium) shares of `ev_lookup`'s value; (-1, -1) if the chunk has none.
    #[func]
    pub(crate) fn ev_levels(chunk: PackedByteArray, pen: f64, overmatch: f64, is_he: bool, bounce: f64, half_disp: Vector2, sigma: f32) -> Vector2 {
        ev::ev_levels(chunk.as_slice(), pen, overmatch, is_he, bounce, half_disp.x, half_disp.y, sigma)
            .map_or(Vector2::new(-1.0, -1.0), |(h, m)| Vector2::new(h, m))
    }

    /// See `ev::guarantee_share`.
    #[func]
    pub(crate) fn ev_guarantee_share(frac: f64, ellipse: Vector2, sigma: f64) -> f64 {
        ev::guarantee_share(frac, (ellipse.x as f64, ellipse.y as f64), sigma)
    }

    /// Penetration as the armour walk computes it; see `walk_penetration_impl`.
    #[func]
    pub(crate) fn walk_penetration(shell: Gd<Resource>, velocity: f64) -> f64 {
        Self::walk_penetration_impl(&shell, velocity)
    }

    /// Resolve a baked lattice to result bytes for one shell; see `lattice_resolve_impl`.
    #[func]
    pub(crate) fn lattice_resolve(
        blob: PackedByteArray,
        pen: f64,
        overmatch: f64,
        is_he: bool,
        bounce: f64,
    ) -> PackedByteArray {
        Self::lattice_resolve_impl(&blob, pen, overmatch, is_he, bounce)
    }

    /// `nx`, `ny`, `rect`, `dir`, edges and feature points of a baked bucket blob; empty if malformed.
    #[func]
    pub(crate) fn lattice_header(blob: PackedByteArray) -> VarDictionary {
        let mut d = VarDictionary::new();
        if let Some(h) = survey::blob_header(blob.as_slice()) {
            d.set("nx", h.nx as i32);
            d.set("ny", h.ny as i32);
            d.set("rect", h.rect);
            d.set("dir", h.dir);
            d.set("edges", &survey::blob_v_edges(blob.as_slice(), &h));
            let anchors: PackedVector2Array = h.refine.anchors.iter().map(|a| Vector2::new(a.0, a.1)).collect();
            d.set("anchors", &anchors);
            d.set("split", h.refine.cells.len() as i32);
            d.set("sub_cells", h.refine.n_sub as i32);
            let cls = survey::bounce_classes(blob.as_slice());
            d.set("bounce_classes", &cls.iter().map(|c| c.0).collect::<PackedFloat32Array>());
            d.set("bounce_overrides", &cls.iter().map(|c| c.1 as i32).collect::<PackedInt32Array>());
        }
        d
    }

    /// Starts the runtime point-table worker with `threads` pool threads; a second call does nothing.
    #[func]
    pub(crate) fn point_worker_start(&mut self, threads: i32) {
        if self.point_worker.is_none() {
            self.point_worker = Some(point_worker::PointWorker::start(threads.max(1) as usize, self.point_store.clone()));
        }
    }

    /// Queues the table `key` for `shell` against `target`'s armour as it is now. `job` carries the shell
    /// table, ranges with half-dispersion, lead and bias rows, aspects, points, MC samples, payout
    /// components and BotGunnery's lattice constants (see PointTable.runtime_job).
    #[func]
    pub(crate) fn point_job_submit(&mut self, key: GString, target: Gd<Node3D>, shell: Gd<Resource>, job: VarDictionary) -> bool {
        let id = target.instance_id().to_i64();
        if self.point_worker.is_none() {
            return false;
        }
        self.armor_sync(id);
        let mesh = match self.point_meshes.get(&id) {
            Some(m) => m.clone(),
            None => {
                let Some(sa) = self.armor.get(id) else { return false };
                let m = std::sync::Arc::new(sa.mesh.clone());
                self.point_meshes.insert(id, m.clone());
                m
            }
        };
        let g = |k: &str| job.get(k).unwrap_or_default();
        let f64s = |k: &str| -> Vec<f64> {
            g(k).try_to::<PackedFloat64Array>().map(|a| a.as_slice().to_vec())
                .or_else(|_| g(k).try_to::<PackedFloat32Array>().map(|a| a.as_slice().iter().map(|&x| x as f64).collect()))
                .unwrap_or_default()
        };
        let v2s = |k: &str| -> Vec<Vector2> { g(k).try_to::<PackedVector2Array>().map(|a| a.as_slice().to_vec()).unwrap_or_default() };
        let v3s = |k: &str| -> Vec<Vector3> { g(k).try_to::<PackedVector3Array>().map(|a| a.as_slice().to_vec()).unwrap_or_default() };
        let c = f64s("consts");
        if c.len() < 13 {
            return false;
        }
        let consts = point_worker::Consts {
            lattice_cells: c[0], lattice_min: c[1], lattice_max: c[2], fine_y_lo: c[3], fine_y_hi: c[4],
            fine_row_m: c[5], fine_rows_max: c[6], fine_descent_max: c[7], sub_cell_m: c[8], sub_max: c[9],
            anchor_gap_cols: c[10], anchor_gap_v: c[11], cells: c[12],
        };
        let aabb: Aabb = target.get("aabb").try_to::<Aabb>().unwrap_or_default();
        self.point_worker.as_ref().unwrap().submit(point_worker::Job {
            key: key.to_string(), mesh, aabb, spec: crate::projectile::armor::walk::ShellSpec::from_params(&shell),
            shell_r: f64s("shell_r"), shell_desc: f64s("shell_desc"), shell_v: f64s("shell_v"), shell_step: g("shell_step").to_f64(),
            ranges: f64s("ranges"), half_disp: v2s("half_disp"), bias: f64s("bias"), lead: f64s("lead"),
            lead_band: g("lead_band").to_f64(), aspects: f64s("aspects"), points: v3s("points"), features: v3s("features"),
            mc_off: v2s("mc_off"), mc_lead: v2s("mc_lead"), comp: f64s("comp"), n_comp: g("n_comp").to_i32().max(1) as usize,
            sections: g("sections").try_to::<PackedInt32Array>().map(|a| a.to_vec()).unwrap_or_default(),
            sat_w: sat_w(&f64s("sat_w")),
            secondary: g("secondary").to::<bool>(),
            turret_cap: g("turret_cap").to_f64(), open_r: g("open_r").to_f64(), c: consts,
        });
        true
    }

    /// [buckets done, total, ms from submit to the last bucket (0 until then), walks, ms from submit until the two
    /// longest ranges were built (-1 until then)]; empty if never submitted.
    #[func]
    pub(crate) fn point_job_status(&self, key: GString) -> PackedFloat64Array {
        let mut out = PackedFloat64Array::new();
        if let Some((d, t, ms, w, open)) = self.point_worker.as_ref().and_then(|pw| pw.status(&key.to_string())) {
            out.extend_array(&PackedFloat64Array::from(&[d as f64, t as f64, ms, w as f64, open][..]));
        }
        out
    }

    /// Loads the user:// table file at `path` (absolute) into the store, shared across processes; false without a
    /// readable one of `version`. `cand`/`cand_sec`: the target's PointTable.candidate_points/_sections, `sat_w`
    /// PointTable.sat_weights.
    #[func]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn point_table_load(&mut self, key: GString, path: GString, version: i64, aspects: PackedFloat64Array, n_comp: i32,
            cand: PackedVector3Array, cand_sec: PackedInt32Array, sat_w: PackedFloat64Array) -> bool {
        let key = key.to_string();
        let Some(t) = point_store::PtTable::load(&key, &path.to_string(), version, aspects.to_vec(), n_comp.max(1) as usize,
            cand.as_slice(), cand_sec.as_slice(), self::sat_w(sat_w.as_slice())) else { return false };
        self.point_store.write().unwrap().insert(key, std::sync::Arc::new(std::sync::RwLock::new(t)));
        true
    }

    #[func]
    pub(crate) fn point_build_hash(&self) -> GString {
        GString::from(&format!("{:016x}", point_store::build_source_hash()))
    }

    #[func]
    pub(crate) fn point_table_has(&self, key: GString) -> bool {
        self.point_store.read().unwrap().contains_key(&key.to_string())
    }

    /// Best point of `key`: `q` = [range m, aspect deg, shell damage, raw fire chance, fire dps x burn s],
    /// `sat` the target's saturation mask, `fires` [x, y, z, burning] per target fire (target-local). Returns
    /// [point, value, damage, landed, visited, x, y, z]; empty while the table or a needed bucket is missing.
    #[func]
    pub(crate) fn point_best(&self, key: GString, q: PackedFloat64Array, sat: i64, fires: PackedFloat32Array) -> PackedFloat32Array {
        let mut out = PackedFloat32Array::new();
        let t = self.point_store.read().unwrap().get(&key.to_string()).cloned();
        let Some(t) = t else { return out };
        if q.len() < 5 {
            return out;
        }
        let f: Vec<(Vector3, bool)> = fires.as_slice().chunks_exact(4)
            .map(|c| (Vector3::new(c[0], c[1], c[2]), c[3] > 0.5)).collect();
        let g = t.read().unwrap();
        if let Some(b) = g.best(q[0], q[1], sat, q[2], q[3], q[4], &f) {
            let p = g.points[b.point];
            out.extend_array(&PackedFloat32Array::from(&[b.point as f32, b.value as f32, b.damage as f32, b.landed as f32,
                b.visited as f32, p.x, p.y, p.z][..]));
        }
        out
    }

    /// point_best's candidates, one per role: 8 floats each as point_best, point -1 where the role is missing; empty
    /// without the table or the bucket.
    #[func]
    pub(crate) fn point_roles(&self, key: GString, q: PackedFloat64Array, sat: i64, fires: PackedFloat32Array) -> PackedFloat32Array {
        let mut out = PackedFloat32Array::new();
        let t = self.point_store.read().unwrap().get(&key.to_string()).cloned();
        let Some(t) = t else { return out };
        if q.len() < 5 {
            return out;
        }
        let f: Vec<(Vector3, bool)> = fires.as_slice().chunks_exact(4)
            .map(|c| (Vector3::new(c[0], c[1], c[2]), c[3] > 0.5)).collect();
        let g = t.read().unwrap();
        if let Some(roles) = g.roles(q[0], q[1], sat, q[2], q[3], q[4], &f) {
            for r in roles {
                let row = match r {
                    Some(b) => {
                        let p = g.points[b.point];
                        [b.point as f32, b.value as f32, b.damage as f32, b.landed as f32, 0.0, p.x, p.y, p.z]
                    }
                    None => [-1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                };
                out.extend_array(&PackedFloat32Array::from(&row[..]));
            }
        }
        out
    }

    /// `point_best` at each (ranges[i], aspects[i]) (q[0], q[1] ignored): 8 floats per pair, point -1 where
    /// unanswered; empty without the table.
    #[func]
    pub(crate) fn point_best_pairs(&self, key: GString, q: PackedFloat64Array, ranges: PackedFloat64Array,
            aspects: PackedFloat64Array, sat: i64, fires: PackedFloat32Array) -> PackedFloat32Array {
        let mut out = PackedFloat32Array::new();
        let t = self.point_store.read().unwrap().get(&key.to_string()).cloned();
        let Some(t) = t else { return out };
        if q.len() < 5 {
            return out;
        }
        let f: Vec<(Vector3, bool)> = fires.as_slice().chunks_exact(4)
            .map(|c| (Vector3::new(c[0], c[1], c[2]), c[3] > 0.5)).collect();
        let g = t.read().unwrap();
        let mut v = Vec::with_capacity(aspects.len() * 8);
        for (&r, &a) in ranges.as_slice().iter().zip(aspects.as_slice()) {
            match g.best(r, a, sat, q[2], q[3], q[4], &f) {
                Some(b) => {
                    let p = g.points[b.point];
                    v.extend_from_slice(&[b.point as f32, b.value as f32, b.damage as f32, b.landed as f32,
                        b.visited as f32, p.x, p.y, p.z]);
                }
                None => v.extend_from_slice(&[-1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            }
        }
        out.extend_array(&PackedFloat32Array::from(v.as_slice()));
        out
    }

    /// The built buckets of `key`: bucket index -> PackedFloat32Array (probes).
    #[func]
    pub(crate) fn point_table_export(&self, key: GString) -> VarDictionary {
        let mut out = VarDictionary::new();
        let t = self.point_store.read().unwrap().get(&key.to_string()).cloned();
        if let Some(t) = t {
            for (b, v) in &t.read().unwrap().buckets {
                out.set(*b as i64, &PackedFloat32Array::from(v.as_slice()));
            }
        }
        out
    }

    /// {busy_ms: worker time spent so far, pending: buckets not yet started, rank_ms: per range rank from the top, ms
    /// from the first submit until every job had built it (-1 while not)}.
    #[func]
    pub(crate) fn point_worker_stats(&self) -> VarDictionary {
        let mut out = VarDictionary::new();
        if let Some(pw) = self.point_worker.as_ref() {
            out.set("busy_ms", pw.busy_ms());
            out.set("pending", pw.pending() as i64);
            out.set("rank_ms", &PackedFloat64Array::from(pw.rank_ms().as_slice()));
        }
        out
    }

    /// One point-table bucket with the real shell; see `point_bucket_impl`. `geo`: nx, ny,
    /// rect, v_edges, refine, half_disp, sigma, guarantee, ellipse, n_comp, turret_cap.
    #[func]
    pub(crate) fn point_bucket(
        &mut self,
        target: Gd<Node3D>,
        shell: Gd<Resource>,
        points: PackedVector3Array,
        dirs: PackedVector3Array,
        speeds: PackedFloat32Array,
        aims: PackedVector2Array,
        comp_payouts: PackedFloat64Array,
        geo: VarDictionary,
    ) -> PackedFloat32Array {
        self.point_bucket_impl(target, shell, points, dirs, speeds, aims, comp_payouts, geo)
    }

    /// Dispersion-kernel scoring of a survey lattice; see `lattice_score_impl`.
    #[func]
    pub(crate) fn lattice_score(
        cells: PackedByteArray,
        nx: i32,
        ny: i32,
        rect: Vector4,
        v_edges: PackedFloat32Array,
        aims: PackedVector2Array,
        half_disp: Vector2,
        sigma: f64,
        guarantee: f64,
        ellipse: Vector2,
        payouts: PackedFloat64Array,
        turret_cap: f64,
        blob: PackedByteArray,
    ) -> PackedFloat64Array {
        Self::lattice_score_impl(
            &cells, nx, ny, rect, &v_edges, &aims, half_disp, sigma, guarantee, ellipse, &payouts,
            turret_cap, &blob,
        )
    }
}
