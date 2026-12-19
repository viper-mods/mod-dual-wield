//! Dual Wield (`viper_dual_wield`): Visibly hold & shoot 2 guns at once in GTA VI!
//!
//! Holds a real off-hand weapon object in the player's left hand (`BONE_L_HAND`,
//! `0xA49B_BD43`) via GTA VI's `ATTACH_ENTITY_TO_ENTITY` (`0x54F8_6920_9464_42C7`) with
//! collision disabled (`SET_ENTITY_COLLISION`, `0xF6BA_C473_0990_7DF6`), automatically
//! matching the weapon in your right hand (or a custom chosen weapon) and cleaning up whenever
//! you holster, switch weapons, enter a vehicle, swap characters, enter a cutscene, die, or
//! disable/unload the mod.
//!
//! - The off-hand gun is a real weapon object, built by the game's own weapon-object creation from
//!   the right-hand gun's weapon description (components and finish included), so it looks like
//!   the gun in your right hand (see `weapon_object`).
//! - Every off-hand shot plays the weapon muzzle-flash particle at the off-hand barrel.
//! - Attaches the off-hand gun to `BONE_L_HAND` once, with the right hand's grip mirrored into the
//!   left hand (measured live per weapon model; bind-pose left/right fix-up), so the game carries it
//!   with the hand through every animation. While GTA VI's two-handed hold puts the left hand on the
//!   right-hand gun, it is attached once more, parallel to the right gun and to its left, and still
//!   rides the left hand bone. It is never moved by the mod frame to frame. The hold is judged on
//!   the left hand as the game drew it, worked back from the attached gun's own matrix (the
//!   skeleton buffer's hand can be ~30 cm off from it in the aim).
//!   `ATTACH_ENTITY_TO_ENTITY` takes its rotation in radians.
//! - Weapon-class grip profiles (`Auto`, `Pistol`, `SMG`, `Rifle`) when the mirrored grip is off.

#![no_std]

extern crate alloc;

mod weapon_object;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::RefCell;

use viper::controls::{self, Control};
use viper::facial::{quat_mul, quat_normalize, quat_rotate_vec3, SkeletonBufferView};
use viper::menu::{Event, Menu, MenuHandler, Page, Row};
use viper::native_mesh::{ped_skeleton, skeleton_bone_index};
use viper::weapons;
use viper::{DeathState, EffectOptions, Flow, Game, Mod, ParticleEffect, Ped, Result, Vec3, Weapon, WeaponModel};
use viper_rt::command::{self as raw, Args, Handle};
use viper_rt::engine::{self, Pool};
use viper_rt::layout::game as g_layout;
use viper_rt::link::game_addr;
use viper_rt::math::{self, Rotation};
use viper_rt::sys;

viper::register!(register);

const MOD_VERSION: &str = env!("CARGO_PKG_VERSION");

const CTRL_ATTACK2: Control = Control::named("INPUT_ATTACK2");
const CTRL_VEH_ATTACK: Control = Control::named("INPUT_VEH_ATTACK");
const CTRL_VEH_ATTACK2: Control = Control::named("INPUT_VEH_ATTACK2");
const CTRL_VEH_PASSENGER_ATTACK: Control = Control::named("INPUT_VEH_PASSENGER_ATTACK");
const CTRL_VEH_GUN_TRIGGER: Control = Control::named("INPUT_VEH_GUN_TRIGGER");

// Grace window (ms) after the last observed fire-trigger press so brief semi-auto taps still fire
// their paired off-hand shot, and minimum interval (ms) to suppress any async `last_fired_ms` echo
// produced by our own `SHOOT_SINGLE_BULLET_BETWEEN_COORDS` call.
const ATTACK_GRACE_MS: u64 = 180;
const MIN_OFFHAND_INTERVAL_MS: u64 = 65;

// How long a weapon-object request may take (it streams the model and its components), and how long
// to wait after the game gave one up before asking again (ms).
const WEAPON_OBJECT_TIMEOUT_MS: u64 = 10_000;
const WEAPON_OBJECT_RETRY_MS: u64 = 2_000;

// GTA VI native hashes verified in game_scarlett_master.exe (build 1.0.2.1; resolved dynamically at runtime).
const HASH_SHOOT_IGNORE_ENTITY: u64 = 0xF485_D074_1C58_8BD1;
const HASH_SHOOT_BASIC: u64 = 0x389F_90D3_7989_AB34;
const HASH_ATTACH_ENTITY_TO_ENTITY: u64 = 0x54F8_6920_9464_42C7;
const HASH_DETACH_ENTITY: u64 = 0x4071_352C_9B32_1629;
const HASH_SET_ENTITY_COLLISION: u64 = 0xF6BA_C473_0990_7DF6;
const HASH_GET_ENTITY_LOCAL_BOUNDING_BOX: u64 = 0x5BEB_396E_809C_3855;

// Verified EquipComponent lookup (`EquipComponent* (u32 entityId)`) in game_scarlett_master.exe 1.0.2.1.
const EQUIP_COMPONENT_RVA: u32 = 0x050E_1520;
const EQUIP_COMPONENT_SIG: [u8; 16] = [
    0x89, 0xC8, 0x25, 0x00, 0x00, 0x3E, 0x00, 0x3D,
    0x00, 0x00, 0x06, 0x00, 0x75, 0x3A, 0x81, 0xE1,
];
const C25_CURRENT_RIGHT: usize = 0x88;
const BONE_R_HAND: u32 = g_layout::native_mesh::BONE_R_HAND;
// A weapon model's side axis (barrel +X, sights +Z).
const GUN_SIDE_AXIS: usize = 1;

const PAGE_MAIN: u32 = 0;
const PAGE_CATEGORIES: u32 = 1;
const PAGE_WEAPONS: u32 = 2;
const PAGE_ALIGN: u32 = 3;

const ROW_ENABLE: usize = 0;
const ROW_SHOW_PROP: usize = 1;
const ROW_AIM_TRACKING: usize = 2;
const ROW_MIRROR: usize = 3;
const ROW_PICK_WEAPON: usize = 4;
const ROW_DAMAGE: usize = 5;
const ROW_ALIGN: usize = 6;
const ROW_GIVE_SECOND: usize = 7;

const ROW_ALIGN_PROFILE: usize = 0;
const ROW_ALIGN_X: usize = 1;
const ROW_ALIGN_Y: usize = 2;
const ROW_ALIGN_Z: usize = 3;
const ROW_ALIGN_PITCH: usize = 4;
const ROW_ALIGN_ROLL: usize = 5;
const ROW_ALIGN_YAW: usize = 6;
const ROW_ALIGN_FLIP: usize = 7;
const ROW_ALIGN_RESET: usize = 8;

const DAMAGE_PRESETS: &[i32] = &[35, 50, 100, 200, 500];

// Grip profiles for left-hand palm offset (centimetres in SKEL_L_Hand local space).
// Profile 0 = Auto (picks Pistol / SMG / Rifle offset based on active weapon group).
const GRIP_PROFILE_LABELS: &[&str] = &["Auto (by weapon)", "Pistol", "SMG", "Rifle"];
const GRIP_PISTOL_POS_CM: [i32; 3] = [9, 3, -1];
const GRIP_SMG_POS_CM: [i32; 3] = [11, 4, -2];
const GRIP_RIFLE_POS_CM: [i32; 3] = [14, 5, -1];

// User fine-tune defaults (zero delta in dynamic aim mode; in static bone-locked mode a 180-deg
// roll compensation accounts for SKEL_L_Hand's mirrored local axes relative to SKEL_R_Hand).
const DEFAULT_POS_CM: [i32; 3] = GRIP_PISTOL_POS_CM;
const DEFAULT_ROT_DEG: [i32; 3] = [0, 0, 0];
const STATIC_L_HAND_ROLL_COMP_DEG: i32 = 180;

const POS_X_STEPS_CM: &[i32] = &[5, 7, 9, 11, 13, 14, 15, 17, 19, 0, 3];
const POS_Y_STEPS_CM: &[i32] = &[-6, -4, -2, 0, 1, 2, 3, 4, 5, 6, 8];
const POS_Z_STEPS_CM: &[i32] = &[-8, -6, -4, -2, -1, 0, 2, 4, 6];
const ROT_STEP_DEG: i32 = 15;

fn plausible(p: usize) -> bool {
    p >= 0x10000 && p < 0x0000_8000_0000_0000 && (p & 7) == 0
}

fn readable(addr: usize, len: usize) -> bool {
    if !plausible(addr) || len == 0 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    let Some(r) = sys::query(addr) else {
        return false;
    };
    r.readable() && end <= r.base.saturating_add(r.size)
}

fn cross(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(
        a.y * b.z - a.z * b.y,
        a.z * b.x - a.x * b.z,
        a.x * b.y - a.y * b.x,
    )
}

fn normalize(v: Vec3) -> Option<Vec3> {
    let len = v.length();
    (len.is_finite() && len > 1e-5).then(|| v * (1.0 / len))
}

fn apply_basis(b: [Vec3; 3], v: Vec3) -> Vec3 {
    b[0] * v.x + b[1] * v.y + b[2] * v.z
}

fn control_active(g: &Game<'_>, c: Control) -> bool {
    controls::pressed(g, c) || controls::just_pressed(g, c) || controls::value(g, c) > 0.15
}

fn is_fire_control_active(g: &Game<'_>, in_vehicle: bool) -> bool {
    if control_active(g, controls::ATTACK) || control_active(g, CTRL_ATTACK2) {
        return true;
    }
    if in_vehicle {
        return control_active(g, CTRL_VEH_ATTACK)
            || control_active(g, CTRL_VEH_ATTACK2)
            || control_active(g, CTRL_VEH_PASSENGER_ATTACK)
            || control_active(g, CTRL_VEH_GUN_TRIGGER);
    }
    false
}

fn verify_equip_component() -> Option<usize> {
    let addr = game_addr(EQUIP_COMPONENT_RVA);
    if !readable(addr, EQUIP_COMPONENT_SIG.len()) {
        return None;
    }
    // SAFETY: verified committed and readable via VirtualQuery.
    let bytes: [u8; 16] = unsafe { engine::rd(addr) };
    (bytes == EQUIP_COMPONENT_SIG).then_some(addr)
}

/// Reads the live right-hand weapon `(CObject*, model_hash)` currently held by `ped`.
fn hand_object_info(equip_comp_fn: usize, ped_ptr: usize) -> Option<(usize, u64)> {
    if equip_comp_fn == 0 || !plausible(ped_ptr) {
        return None;
    }
    // SAFETY: `equip_comp_fn` prologue verified; `ped_ptr` is a live CPed; all pointers checked with `plausible`.
    unsafe {
        let c25_of: extern "C" fn(u32) -> usize = core::mem::transmute(equip_comp_fn);
        let ent_id = engine::rd::<u32>(ped_ptr + g_layout::entity::ID);
        let c25 = c25_of(ent_id);
        let rec = if plausible(c25) {
            engine::rd::<usize>(c25 + C25_CURRENT_RIGHT)
        } else {
            0
        };
        if !plausible(rec) {
            return None;
        }
        let h = engine::rd::<u32>(rec + 0x18);
        let pool = engine::rd::<usize>(game_addr(g_layout::OBJECT_POOL));
        if (h & 0x1FFFF) == 0x1FFFF || !plausible(pool) {
            return None;
        }
        let idx = (h & 0x1FFFF) as usize;
        let flags_arr = engine::rd::<usize>(pool + 40);
        if !plausible(flags_arr) {
            return None;
        }
        let flags = engine::rd::<u32>(flags_arr + 4 * idx);
        if (engine::rd::<u32>(pool + 48) & !flags) != 0 || (flags & 0x7FE_0000) != (h & 0xFFFE_0000)
        {
            return None;
        }
        let base = engine::rd::<usize>(pool);
        let stride = engine::rd::<u32>(pool + 8) as usize;
        if !plausible(base) || stride == 0 {
            return None;
        }
        let obj = base + stride * idx;
        if !plausible(obj) {
            return None;
        }
        let m = engine::model_of(obj);
        (m != 0).then_some((obj, m))
    }
}

/// Computes the world-space `(position, [bx, by, bz] orthonormal basis)` of the ped's left hand
/// bone (`BONE_L_HAND`), if available.
fn left_hand_world_frame(me: &Ped<'_>) -> Option<(Vec3, [Vec3; 3])> {
    let skel = ped_skeleton(me);
    if !plausible(skel) {
        return None;
    }
    let idx = skeleton_bone_index(skel, g_layout::native_mesh::BONE_L_HAND)? as usize;
    // SAFETY: `skel` is a live `crSkeleton` returned by `ped_skeleton(me)` and verified plausible.
    let view = unsafe { SkeletonBufferView::from_skeleton(skel)? };
    let obj = view.read_object(view.bone_to_slot(idx)?)?;
    if !obj.trans[0].is_finite() || !obj.trans[1].is_finite() || !obj.trans[2].is_finite() {
        return None;
    }
    let ped_pos = me.position().ok()?;
    let [ped_right, ped_fwd, ped_up] = me.basis().ok()?;
    let pos = ped_pos + ped_right * obj.trans[0] + ped_fwd * obj.trans[1] + ped_up * obj.trans[2];

    let q = quat_normalize(obj.rot);
    let to_world = |d: [f32; 3]| ped_right * d[0] + ped_fwd * d[1] + ped_up * d[2];
    let bx = normalize(to_world(quat_rotate_vec3(q, [1.0, 0.0, 0.0])))?;
    let by = normalize(to_world(quat_rotate_vec3(q, [0.0, 1.0, 0.0])))?;
    let bz = normalize(to_world(quat_rotate_vec3(q, [0.0, 0.0, 1.0])))?;
    Some((pos, [bx, by, bz]))
}

/// Computes the world-space position of the ped's left hand bone (`BONE_L_HAND`), if available.
fn left_hand_world_pos(me: &Ped<'_>) -> Option<Vec3> {
    left_hand_world_frame(me).map(|(pos, _)| pos)
}

/// A 3x3 rotation as its three columns (the images of the local X, Y, Z axes in the parent frame).
type Mat3 = [Vec3; 3];

fn abs(x: f32) -> f32 {
    if x < 0.0 { -x } else { x }
}

fn v3(a: [f32; 3]) -> Vec3 {
    Vec3::new(a[0], a[1], a[2])
}

fn quat_mat(q: [f32; 4]) -> Mat3 {
    let q = quat_normalize(q);
    [
        v3(quat_rotate_vec3(q, [1.0, 0.0, 0.0])),
        v3(quat_rotate_vec3(q, [0.0, 1.0, 0.0])),
        v3(quat_rotate_vec3(q, [0.0, 0.0, 1.0])),
    ]
}

/// `a^T * v`: `v` (parent coordinates) in the frame whose axes are `a`'s columns.
fn mat_t_vec(a: &Mat3, v: Vec3) -> Vec3 {
    Vec3::new(a[0].dot(v), a[1].dot(v), a[2].dot(v))
}

/// `a * v`.
fn mat_vec(a: &Mat3, v: Vec3) -> Vec3 {
    a[0] * v.x + a[1] * v.y + a[2] * v.z
}

/// A bone's bind-pose rotation in skeleton object space (bind locals composed up the parent chain).
fn bind_object_rot(view: &SkeletonBufferView, bone_idx: usize) -> Option<[f32; 4]> {
    let mut chain: Vec<usize> = Vec::new();
    let mut cur = Some(bone_idx);
    while let Some(i) = cur {
        if chain.len() > 64 {
            return None;
        }
        chain.push(i);
        cur = view.parent_index(i);
    }
    let mut q = [0.0, 0.0, 0.0, 1.0];
    for &i in chain.iter().rev() {
        q = quat_normalize(quat_mul(q, view.read_bind_local(i)?.rot));
    }
    Some(q)
}

/// The left/right hand axis fix-up `S = L^T * M * R` from the bind pose, where `L` and `R` are the
/// hands' bind rotations in object space and `M` mirrors object space across the body's middle
/// plane (`x -> -x`, object X is the ped's right). A transform that is `T` in right-hand space,
/// mirrored, is `S * T` (translation) and `S * T * G` (rotation, `G` flips the gun's own side axis)
/// in left-hand space.
fn hand_mirror_fix(me: &Ped<'_>) -> Option<Mat3> {
    let skel = ped_skeleton(me);
    if !plausible(skel) {
        return None;
    }
    let li = skeleton_bone_index(skel, g_layout::native_mesh::BONE_L_HAND)? as usize;
    let ri = skeleton_bone_index(skel, BONE_R_HAND)? as usize;
    // SAFETY: `skel` is a live `crSkeleton` returned by `ped_skeleton(me)` and verified plausible.
    let view = unsafe { SkeletonBufferView::from_skeleton(skel)? };
    let l = quat_mat(bind_object_rot(&view, li)?);
    let r = quat_mat(bind_object_rot(&view, ri)?);
    let mirror = |v: Vec3| Vec3::new(-v.x, v.y, v.z);
    // Column j of S: R's axis j, mirrored, in L's frame.
    let s = [
        mat_t_vec(&l, mirror(r[0])),
        mat_t_vec(&l, mirror(r[1])),
        mat_t_vec(&l, mirror(r[2])),
    ];
    s.iter().all(|c| c.is_finite() && abs(c.length() - 1.0) < 0.05).then_some(s)
}

/// World `(position, axes)` of a skeleton bone of `me`.
fn bone_world_frame(me: &Ped<'_>, bone_id: u32) -> Option<(Vec3, Mat3)> {
    let skel = ped_skeleton(me);
    if !plausible(skel) {
        return None;
    }
    let idx = skeleton_bone_index(skel, bone_id)? as usize;
    // SAFETY: `skel` is a live `crSkeleton` returned by `ped_skeleton(me)` and verified plausible.
    let view = unsafe { SkeletonBufferView::from_skeleton(skel)? };
    let obj = view.read_object(view.bone_to_slot(idx)?)?;
    if !obj.trans[0].is_finite() || !obj.trans[1].is_finite() || !obj.trans[2].is_finite() {
        return None;
    }
    let ped_pos = me.position().ok()?;
    let [ped_right, ped_fwd, ped_up] = me.basis().ok()?;
    let to_world = |d: Vec3| ped_right * d.x + ped_fwd * d.y + ped_up * d.z;
    let pos = ped_pos + to_world(Vec3::new(obj.trans[0], obj.trans[1], obj.trans[2]));
    let m = quat_mat(obj.rot);
    Some((pos, [to_world(m[0]), to_world(m[1]), to_world(m[2])]))
}

/// The off-hand gun's attachment in left-hand space: translation (m) and gun axes (columns).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Grip {
    pos: Vec3,
    axes: Mat3,
}

impl Grip {
    /// Whether two samples agree (1 cm, ~3 degrees): a sample read while the skeleton and the gun
    /// were from different frames doesn't.
    fn close_to(&self, o: &Grip) -> bool {
        (self.pos - o.pos).length() < 0.01 && (0..3).all(|i| self.axes[i].dot(o.axes[i]) > 0.9985)
    }

    /// The attachment rotation for `ATTACH_ENTITY_TO_ENTITY`: (pitch, roll, yaw) in radians.
    fn rot_rad(&self) -> Option<Vec3> {
        let r = math::rotation_of([self.axes[0], self.axes[1], self.axes[2]]);
        let v = Vec3::new(r.pitch, r.roll, r.yaw);
        v.is_finite().then_some(v)
    }
}

// The two-handed hold ends once the grip is this much farther than the separation (metres), so a
// grip right at the edge doesn't flip between the two attachments.
const CLASP_EXIT_EXTRA_M: f32 = 0.05;
// How long after an attach the off-hand gun's matrix is read again (ms): the game applies a new
// attachment on its next frame.
const ATTACH_SETTLE_MS: u64 = 120;
// During the hold, attach again only when the hands drift this far from the pose taken (metres,
// radians): the hold settling in, not every small sway.
const CLASP_REFIT_M: f32 = 0.06;
// cos(0.25 rad, about 14 degrees).
const CLASP_REFIT_COS: f32 = 0.9689;

/// The cosine of the angle between two attachment rotations (pitch, roll, yaw in radians).
fn rot_delta_cos(a: Vec3, b: Vec3) -> f32 {
    let rot = |v: Vec3| math::basis_of(Rotation { pitch: v.x, roll: v.y, yaw: v.z });
    let (ba, bb) = (rot(a), rot(b));
    let tr = ba[0].dot(bb[0]) + ba[1].dot(bb[1]) + ba[2].dot(bb[2]);
    (tr - 1.0) * 0.5
}

/// Side-to-side separation (metres) between the right-hand and off-hand guns while GTA VI's
/// two-handed hold brings `BONE_L_HAND` onto the right-hand grip, so the guns don't merge. An
/// off-hand grip closer than this to the right-hand gun counts as that hold.
fn min_aim_separation_for_group(group: &str) -> f32 {
    match group {
        "Pistol" | "Pistols" | "Handgun" | "Handguns" | "Stun" => 0.28,
        "SMG" | "SMGs" | "Machine Pistol" | "Submachine Gun" => 0.30,
        _ => 0.34,
    }
}

/// Computes `(pos_offset_in_lhand, rot_rad_in_lhand)` that places the off-hand gun cleanly to the
/// shooter's left of `rh_pos` (at `min_sep` metres) and parallel to `rh_basis` while GTA VI's
/// two-handed pose holds the left hand on the right-hand gun: the off-hand grip would sit closer
/// than `clasp_dist` to `rh_pos`.
///
/// Returns `None` when the left hand is away from the right-hand gun (idle, walking, one-handed
/// aiming and shooting, ragdoll): the gun then stays in the hand with its normal grip. The pose is a
/// fixed offset on `BONE_L_HAND`, so while the hands stay together the game carries the gun with
/// the left hand every frame.
#[allow(clippy::too_many_arguments)]
fn compute_akimbo_attach_pose(
    l_hand_pos: Vec3,
    l_hand_basis: Mat3,
    rh_pos: Vec3,
    rh_basis: Mat3,
    ped_right: Vec3,
    base_local_pos: Vec3,
    user_delta_cm: [i32; 3],
    user_rot_deg: [i32; 3],
    static_rot_rad: Vec3,
    min_sep: f32,
    clasp_dist: f32,
    mirror_grip: bool,
) -> Option<(Vec3, Vec3)> {
    let base_world_pos = l_hand_pos + apply_basis(l_hand_basis, base_local_pos);
    let raw_dist = (base_world_pos - rh_pos).length();
    if raw_dist >= clasp_dist {
        return None;
    }

    let gun_fwd = normalize(rh_basis[0])?;
    let world_up = Vec3::new(0.0, 0.0, 1.0);
    // Right-handed Z-up: `cross(+Z, fwd)` points horizontally to the shooter's LEFT.
    let left_dir = normalize(cross(world_up, gun_fwd)).or_else(|| normalize(ped_right * -1.0))?;

    let dx = user_delta_cm[0] as f32 * 0.01;
    let dy = user_delta_cm[1] as f32 * 0.01;
    let dz = user_delta_cm[2] as f32 * 0.01;
    let sep = (min_sep + dy).max(0.18);
    let desired_world_pos = rh_pos + left_dir * sep + gun_fwd * dx + world_up * dz;
    let local_pos = mat_t_vec(&l_hand_basis, desired_world_pos - l_hand_pos);
    if !local_pos.is_finite() {
        return None;
    }

    let local_rot = if mirror_grip {
        let mut target_world_axes = rh_basis;
        if user_rot_deg != [0, 0, 0] {
            let user_r = Rotation {
                pitch: (user_rot_deg[0] as f32).to_radians(),
                roll: (user_rot_deg[1] as f32).to_radians(),
                yaw: (user_rot_deg[2] as f32).to_radians(),
            };
            let [ux, uy, uz] = math::basis_of(user_r);
            target_world_axes = [
                apply_basis(rh_basis, ux),
                apply_basis(rh_basis, uy),
                apply_basis(rh_basis, uz),
            ];
        }
        let g = Grip {
            pos: Vec3::new(0.0, 0.0, 0.0),
            axes: [
                mat_t_vec(&l_hand_basis, target_world_axes[0]),
                mat_t_vec(&l_hand_basis, target_world_axes[1]),
                mat_t_vec(&l_hand_basis, target_world_axes[2]),
            ],
        };
        g.rot_rad()?
    } else {
        static_rot_rad
    };

    Some((local_pos, local_rot))
}

/// Live-world wrapper around [`compute_akimbo_attach_pose`], for the left hand at `hand`.
fn akimbo_pose_for_live_ped(
    me: &Ped<'_>,
    hand: (Vec3, Mat3),
    rh_obj: usize,
    base_local_pos: Vec3,
    user_delta_cm: [i32; 3],
    user_rot_deg: [i32; 3],
    static_rot_rad: Vec3,
    min_sep: f32,
    clasp_dist: f32,
    mirror_grip: bool,
) -> Option<(Vec3, Vec3)> {
    let (l_hand_pos, l_hand_basis) = hand;
    let [ped_right, _, _] = me.basis().ok()?;
    // SAFETY: `rh_obj` is a live CObject from `hand_object_info` (checked against the object pool).
    let (rh_pos, rh_basis) = unsafe { (engine::position(rh_obj), engine::basis(rh_obj)) };
    if !rh_pos.is_finite() {
        return None;
    }
    compute_akimbo_attach_pose(
        l_hand_pos,
        l_hand_basis,
        rh_pos,
        rh_basis,
        ped_right,
        base_local_pos,
        user_delta_cm,
        user_rot_deg,
        static_rot_rad,
        min_sep,
        clasp_dist,
        mirror_grip,
    )
}

/// The left hand's world frame `(position, axes)` as the game drew it, worked back from the
/// attached off-hand gun's own world matrix and the pose `(pos, rot_rad)` it is attached with.
///
/// The skeleton buffer that [`bone_world_frame`] reads can be off from the drawn hand: in jordan23's
/// two-handed aim (0.2.12-beta.1) it put the left hand about 30 cm from the right-hand gun while the
/// game drew it on that gun (the arm IK), so the hold was missed and the off-hand gun, riding the
/// drawn hand, sat inside the right one. The attached gun moves with the drawn hand.
fn hand_frame_from_attached(gun: usize, pose: (Vec3, Vec3)) -> Option<(Vec3, Mat3)> {
    // SAFETY: `gun` is a live object (checked against the object pool by the caller).
    let (gp, gw) = unsafe { (engine::position(gun), engine::basis(gun)) };
    hand_frame_from_gun(gp, gw, pose)
}

/// The hand frame that puts a gun attached with `pose` at world `(gp, gw)`.
fn hand_frame_from_gun(gp: Vec3, gw: Mat3, pose: (Vec3, Vec3)) -> Option<(Vec3, Mat3)> {
    let a = math::basis_of(Rotation { pitch: pose.1.x, roll: pose.1.y, yaw: pose.1.z });
    // gw[i] = H * a[i] for the hand basis H, so H = gw * a^T: H's column j is sum_i a[i][j] * gw[i].
    let col = |j: usize| {
        let c = |v: Vec3| [v.x, v.y, v.z][j];
        gw[0] * c(a[0]) + gw[1] * c(a[1]) + gw[2] * c(a[2])
    };
    let hb = [col(0), col(1), col(2)];
    let hp = gp - apply_basis(hb, pose.0);
    (gp.is_finite() && hp.is_finite() && abs(hb[0].length() - 1.0) < 0.05).then_some((hp, hb))
}

/// Measures the right-hand gun's grip (its pose in right-hand bone space) and mirrors it into
/// left-hand space.
fn measure_mirrored_grip(me: &Ped<'_>, rh_obj: usize, fix: &Mat3) -> Option<Grip> {
    let (hand_pos, hand) = bone_world_frame(me, BONE_R_HAND)?;
    // SAFETY: `rh_obj` is a live CObject from `hand_object_info` (checked against the object pool).
    let (gun_pos, gun) = unsafe { (engine::position(rh_obj), engine::basis(rh_obj)) };
    if !gun_pos.is_finite() || (gun_pos - hand_pos).length() > 0.5 {
        return None;
    }
    let t = mat_t_vec(&hand, gun_pos - hand_pos);
    // Weapon models point the barrel along +X with the sights up +Z, so +Y is the gun's side axis:
    // flipped back after the mirror, the gun keeps its handedness (and stays sights-up). A fixed
    // axis, not one picked from the pose, or the gun could come out rolled upside down.
    let side = GUN_SIDE_AXIS;
    let mut axes = [Vec3::new(0.0, 0.0, 0.0); 3];
    for (i, a) in axes.iter_mut().enumerate() {
        let local = mat_vec(fix, mat_t_vec(&hand, gun[i]));
        *a = if i == side { local * -1.0 } else { local };
    }
    // Re-orthonormalize (X, then Z, Y = Z x X keeps it right-handed).
    let x = normalize(axes[0])?;
    let z = normalize(axes[2] - x * axes[2].dot(x))?;
    let y = cross(z, x);
    if y.dot(axes[1]) < 0.9 {
        return None; // not a proper rotation: the bind-pose fix-up didn't mirror cleanly
    }
    Some(Grip { pos: mat_vec(fix, t), axes: [x, y, z] })
}

struct Natives {
    resolved: bool,
    shoot_ignore: Option<usize>,
    shoot_basic: Option<usize>,
    attach_entity: Option<usize>,
    detach_entity: Option<usize>,
    set_collision: Option<usize>,
    local_bounds: Option<usize>,
    equip_comp_fn: usize,
}

impl Natives {
    const fn new() -> Self {
        Self {
            resolved: false,
            shoot_ignore: None,
            shoot_basic: None,
            attach_entity: None,
            detach_entity: None,
            set_collision: None,
            local_bounds: None,
            equip_comp_fn: 0,
        }
    }

    fn ensure(&mut self) {
        if self.resolved {
            return;
        }
        self.resolved = true;
        // SAFETY: runs inside VIper's game hook on a verified patched image.
        let idx = unsafe { raw::index_running_game() };
        let find = |hash: u64| {
            idx.binary_search_by_key(&hash, |e| e.0)
                .ok()
                .map(|i| game_addr(idx[i].1))
        };
        self.shoot_ignore = find(HASH_SHOOT_IGNORE_ENTITY);
        self.shoot_basic = find(HASH_SHOOT_BASIC);
        self.attach_entity = find(HASH_ATTACH_ENTITY_TO_ENTITY);
        self.detach_entity = find(HASH_DETACH_ENTITY);
        self.set_collision = find(HASH_SET_ENTITY_COLLISION);
        self.local_bounds = find(HASH_GET_ENTITY_LOCAL_BOUNDING_BOX);
        self.equip_comp_fn = verify_equip_component().unwrap_or(0);
        viper::log!(
            "dual-wield v{MOD_VERSION}: resolved shoot_ignore={} shoot_basic={} attach={} detach={} collision={} equip_comp={} weapon_objects={}",
            self.shoot_ignore.is_some(),
            self.shoot_basic.is_some(),
            self.attach_entity.is_some(),
            self.detach_entity.is_some(),
            self.set_collision.is_some(),
            self.equip_comp_fn != 0,
            weapon_object::supported()
        );
    }

    fn shoot_bullet(
        &mut self,
        from: Vec3,
        to: Vec3,
        damage: i32,
        weapon_hash: u32,
        owner: Handle,
        ignore: Handle,
    ) -> bool {
        self.ensure();
        if let Some(handler) = self.shoot_ignore {
            let mut a = Args::new();
            // MISC::SHOOT_SINGLE_BULLET_BETWEEN_COORDS_IGNORE_ENTITY (16 slots, 0 ret):
            // (vec0:2, vec1:2, damage:1, p7:1, weaponHash:1, ownerPed:2,
            //  isAudible:1, speed:1, isInvisible:1, ignoreEntity:2, targetEntity:2)
            a.vec3(from)
                .vec3(to)
                .i32(damage)
                .bool(true)
                .u32(weapon_hash)
                .handle(owner)
                .bool(true)
                .f32(-1.0)
                .bool(false)
                .handle(ignore)
                .handle(Handle::NONE);
            // SAFETY: handler resolved by hash from running game; signature matches 16-slot layout.
            unsafe { raw::invoke(handler, &a, 0) };
            return true;
        }
        if let Some(handler) = self.shoot_basic {
            let mut a = Args::new();
            // MISC::SHOOT_SINGLE_BULLET_BETWEEN_COORDS (12 slots, 0 ret):
            // (vec0:2, vec1:2, damage:1, p7:1, weaponHash:1, ownerPed:2,
            //  isAudible:1, speed:1, isInvisible:1)
            a.vec3(from)
                .vec3(to)
                .i32(damage)
                .bool(true)
                .u32(weapon_hash)
                .handle(owner)
                .bool(true)
                .f32(-1.0)
                .bool(false);
            // SAFETY: handler resolved by hash from running game; signature matches 12-slot layout.
            unsafe { raw::invoke(handler, &a, 0) };
            return true;
        }
        false
    }

    /// An entity's bounding box in its own frame, `(min, max)`.
    fn local_bounds(&mut self, ent: Handle) -> Option<(Vec3, Vec3)> {
        self.ensure();
        let handler = self.local_bounds?;
        #[repr(C, align(16))]
        struct V([f32; 8]);
        let mut lo = V([f32::NAN; 8]);
        let mut hi = V([f32::NAN; 8]);
        let mut a = Args::new();
        // ENTITY::_GET_ENTITY_LOCAL_BOUNDING_BOX (entity:2, Vector3* min, Vector3* max).
        a.handle(ent);
        a.push_slots(&[&mut lo as *mut V as u64, &mut hi as *mut V as u64]);
        // SAFETY: the handler writes one vector to each pointer.
        unsafe { raw::invoke(handler, &a, 0) };
        let (lo, hi) = (Vec3::new(lo.0[0], lo.0[1], lo.0[2]), Vec3::new(hi.0[0], hi.0[1], hi.0[2]));
        (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    fn set_entity_collision(&mut self, ent: Handle, enabled: bool) {
        self.ensure();
        if let Some(handler) = self.set_collision {
            let mut a = Args::new();
            a.handle(ent).bool(enabled).bool(false).bool(false);
            // SAFETY: verified SET_ENTITY_COLLISION (0xF6BA_C473_0990_7DF6) handler.
            unsafe { raw::invoke(handler, &a, 0) };
        }
    }

    fn attach_to_bone(
        &mut self,
        entity: Handle,
        target: Handle,
        bone_idx: i32,
        pos_offset: Vec3,
        rot_rad: Vec3,
    ) -> bool {
        self.ensure();
        let Some(handler) = self.attach_entity else {
            return false;
        };
        let mut a = Args::new();
        // ENTITY::ATTACH_ENTITY_TO_ENTITY (14 slots, 0 ret; verified at 0x143c05b90):
        // (entity1:2, entity2:2, boneIndex:1, pos:2, rot:2,
        //  useSoftPinning:1, collision:1, isPed:1, fixedRot:1, rotationOrder:1)
        // The rotation is in RADIANS (x pitch, y roll, z yaw; applied yaw, then pitch, then roll, as
        // `math::rotation_of`), measured live 2026-12-10: 90 turned the gun by 90 rad (cos -0.45).
        // Up to 0.2.4 this was given degrees, which spun the off-hand gun to a scrambled angle.
        a.handle(entity)
            .handle(target)
            .i32(bone_idx)
            .vec3(pos_offset)
            .vec3(rot_rad)
            .bool(false) // useSoftPinning = false
            .bool(false) // collision = false
            .bool(false) // isPed = false
            .bool(true)  // fixedRot = true
            .i32(2); // rotationOrder = 2
        // SAFETY: verified ATTACH_ENTITY_TO_ENTITY (0x54F8_6920_9464_42C7) 14-slot layout.
        unsafe { raw::invoke(handler, &a, 0) };
        true
    }

    fn detach_entity(&mut self, ent: Handle) {
        self.ensure();
        if let Some(handler) = self.detach_entity {
            let mut a = Args::new();
            a.handle(ent).bool(false).bool(false);
            // SAFETY: verified DETACH_ENTITY (0x4071_352C_9B32_1629) handler.
            unsafe { raw::invoke(handler, &a, 0) };
        }
    }
}

#[derive(Clone, Copy)]
struct OffhandProp {
    ptr: usize,
    slot: u32,
    handle: Handle,
    /// What it was built from ([`State::offhand_key`]).
    key: u64,
    ped_ptr: usize,
    ped_slot: u32,
    bone_idx: i32,
    /// Attached with a measured (mirrored) grip, not the fallback profile.
    grip_measured: bool,
    /// The fixed hand-space pose `(pos, rot)` it is attached with while the left hand clasps the
    /// right-hand gun (parallel to it, to its left), not with the grip.
    clasp_pose: Option<(Vec3, Vec3)>,
    /// The pose `(pos, rot_rad)` it is attached with now, and when it was attached (ms).
    attached: (Vec3, Vec3),
    attached_ms: u64,
    /// The barrel tip's distance along the gun's +X (its bounding box), when it is sane.
    muzzle: Option<f32>,
}

impl OffhandProp {
    fn is_alive(&self) -> bool {
        Pool::Objects.slot_of(self.ptr) == Some(self.slot)
    }
}

/// A weapon-object request in flight.
#[derive(Clone, Copy)]
struct PendingGun {
    request: u32,
    key: u64,
    ped_ptr: usize,
    ped_slot: u32,
    since_ms: u64,
}

/// Deletes a weapon object this mod asked the game for (a late or unwanted one).
fn delete_weapon_object(obj: usize, reason: &str) {
    if Pool::Objects.slot_of(obj).is_some() {
        // SAFETY: a live object in the object pool.
        unsafe { engine::delete_object(obj) };
        viper::log!("dual-wield: deleted weapon object {obj:#x} ({reason})");
    }
}

/// Every weapon muzzle-flash particle effect this looks for.
const MUZZLE_FX_ALL: &[&str] = &[
    "weap_muz_pistol",
    "weap_muz_revolver",
    "weap_muz_smg",
    "weap_muz_shotgun",
    "weap_muz_sniper",
    "weap_muz_mg",
    "weap_muz_rifle",
    "weap_muz_rifle_alt",
    "weap_muz_rifle_brake",
];

/// Muzzle-flash particle effects to try, by weapon group (the first one loaded is used), and the
/// size to play it at.
fn muzzle_fx_candidates(group: &str) -> (&'static [&'static str], f32) {
    match group {
        "Pistol" | "Revolver" | "Stun gun" => (&["weap_muz_pistol", "weap_muz_revolver", "weap_muz_rifle_alt", "weap_muz_rifle"], 0.6),
        "SMG" => (&["weap_muz_smg", "weap_muz_pistol", "weap_muz_rifle_alt", "weap_muz_rifle"], 0.75),
        "Shotgun" => (&["weap_muz_shotgun", "weap_muz_rifle", "weap_muz_rifle_alt"], 1.0),
        "Sniper" => (&["weap_muz_sniper", "weap_muz_rifle_brake", "weap_muz_rifle"], 1.0),
        "Machine gun" => (&["weap_muz_mg", "weap_muz_rifle", "weap_muz_rifle_alt"], 1.0),
        _ => (&["weap_muz_rifle", "weap_muz_rifle_alt"], 1.0),
    }
}

struct State {
    enabled: bool,
    show_prop: bool,
    mirror_grip: bool,
    mirror_held: bool,
    second_weapon: Option<Weapon>,
    damage_idx: usize,
    grip_profile: usize,
    pos_cm: [i32; 3],
    rot_deg: [i32; 3],
    reattach_needed: bool,
    menu_open: bool,
    last_fired_ms: u32,
    last_offhand_shot_ms: u64,
    last_attack_input_ms: u64,
    primed: bool,
    /// Measured mirrored grips, by the right-hand gun's model.
    grip_cache: BTreeMap<u64, Grip>,
    /// The last grip sample `(model, grip)`, kept until a second one agrees with it.
    grip_sample: Option<(u64, Grip)>,
    /// The bind-pose left/right hand fix-up, for this ped.
    hand_fix: Option<(usize, Mat3)>,
    offhand_prop: Option<OffhandProp>,
    pending_gun: Option<PendingGun>,
    /// No new weapon-object request before this time (ms) after the game gave one up.
    gun_retry_ms: u64,
    /// Weapon groups whose muzzle-flash choice was logged.
    fx_logged: Vec<String>,
    /// Off-hand shots fired (the first few are logged).
    shots: u32,
    natives: Natives,
    catalog: Vec<WeaponModel>,
    open_groups: Vec<String>,
    open_weapons: Vec<WeaponModel>,
}

impl State {
    fn new() -> Self {
        Self {
            enabled: false,
            show_prop: true,
            mirror_grip: true,
            mirror_held: true,
            second_weapon: None,
            damage_idx: 1, // 50
            grip_profile: 0, // Auto (by weapon)
            pos_cm: DEFAULT_POS_CM,
            rot_deg: DEFAULT_ROT_DEG,
            reattach_needed: false,
            menu_open: false,
            last_fired_ms: 0,
            last_offhand_shot_ms: 0,
            last_attack_input_ms: 0,
            primed: false,
            grip_cache: BTreeMap::new(),
            grip_sample: None,
            hand_fix: None,
            offhand_prop: None,
            pending_gun: None,
            gun_retry_ms: 0,
            fx_logged: Vec::new(),
            shots: 0,
            natives: Natives::new(),
            catalog: Vec::new(),
            open_groups: Vec::new(),
            open_weapons: Vec::new(),
        }
    }

    fn ensure_catalog(&mut self, g: &Game<'_>) {
        if self.catalog.is_empty() {
            self.catalog = g.weapons();
        }
    }

    fn group_of(w: &WeaponModel) -> &str {
        if w.group.is_empty() {
            "Other"
        } else {
            &w.group
        }
    }

    fn weapon_group(&self, w: Weapon) -> &str {
        self.catalog
            .iter()
            .find(|m| m.weapon == w)
            .map(Self::group_of)
            .unwrap_or("Other")
    }

    fn is_dual_wieldable_firearm(&self, w: Weapon) -> bool {
        if w == weapons::UNARMED || w == weapons::HANDS {
            return false;
        }
        if let Some(m) = self.catalog.iter().find(|m| m.weapon == w) {
            !matches!(m.group.as_str(), "Melee" | "Thrown")
        } else {
            true
        }
    }

    fn label_for(&self, w: Weapon) -> String {
        self.catalog
            .iter()
            .find(|m| m.weapon == w)
            .map(|m| m.label())
            .unwrap_or_else(|| format!("{:#010x}", w.hash()))
    }

    fn damage(&self) -> i32 {
        DAMAGE_PRESETS[self.damage_idx % DAMAGE_PRESETS.len()]
    }

    fn grip_profile_label(&self) -> &'static str {
        GRIP_PROFILE_LABELS[self.grip_profile % GRIP_PROFILE_LABELS.len()]
    }

    fn auto_pos_cm_for_group(group: &str) -> [i32; 3] {
        match group {
            "Pistol" | "Pistols" | "Handgun" | "Handguns" | "Stun" => GRIP_PISTOL_POS_CM,
            "SMG" | "SMGs" | "Machine Pistol" | "Submachine Gun" => GRIP_SMG_POS_CM,
            _ => GRIP_RIFLE_POS_CM,
        }
    }

    fn muzzle_length_for_group(group: &str) -> f32 {
        match group {
            "Pistol" | "Pistols" | "Handgun" | "Handguns" | "Stun" => 0.22,
            "SMG" | "SMGs" | "Machine Pistol" | "Submachine Gun" => 0.32,
            _ => 0.46,
        }
    }

    fn effective_pos_cm(&self, active_weapon: Option<Weapon>) -> [i32; 3] {
        match self.grip_profile % GRIP_PROFILE_LABELS.len() {
            0 => {
                // Auto profile uses weapon-class base + user delta relative to Pistol default.
                let base = active_weapon
                    .map(|w| Self::auto_pos_cm_for_group(self.weapon_group(w)))
                    .unwrap_or(GRIP_PISTOL_POS_CM);
                [
                    base[0] + (self.pos_cm[0] - DEFAULT_POS_CM[0]),
                    base[1] + (self.pos_cm[1] - DEFAULT_POS_CM[1]),
                    base[2] + (self.pos_cm[2] - DEFAULT_POS_CM[2]),
                ]
            }
            _ => self.pos_cm,
        }
    }

    fn attach_pos(&self, active_weapon: Option<Weapon>) -> Vec3 {
        let cm = self.effective_pos_cm(active_weapon);
        Vec3::new(cm[0] as f32 * 0.01, cm[1] as f32 * 0.01, cm[2] as f32 * 0.01)
    }

    /// The grip profile's rotation (radians, see `attach_to_bone`).
    fn static_attach_rot(&self) -> Vec3 {
        Vec3::new(
            (self.rot_deg[0] as f32).to_radians(),
            (wrap_deg(self.rot_deg[1] + STATIC_L_HAND_ROLL_COMP_DEG) as f32).to_radians(),
            (self.rot_deg[2] as f32).to_radians(),
        )
    }

    /// The off-hand gun's attachment `(pos_offset, rot_rad, measured)` in `BONE_L_HAND` space.
    ///
    /// The gun is attached once and then rides the left hand bone (the game moves it with the
    /// animation every frame). With "Mirror Right-Hand Grip" on, the attachment is the right-hand
    /// gun's own grip mirrored into the left hand (measured live, per weapon model); until it is
    /// measured, or with the option off, the grip profile. The alignment page's offsets and angles
    /// apply on top of either.
    fn grip_pose(&self, active_weapon: Weapon, held_model: Option<u64>) -> (Vec3, Vec3, bool) {
        if self.mirror_grip {
            if let Some(grip) = held_model.and_then(|m| self.grip_cache.get(&m)) {
                let d = [
                    self.pos_cm[0] - DEFAULT_POS_CM[0],
                    self.pos_cm[1] - DEFAULT_POS_CM[1],
                    self.pos_cm[2] - DEFAULT_POS_CM[2],
                ];
                let pos = grip.pos + Vec3::new(d[0] as f32 * 0.01, d[1] as f32 * 0.01, d[2] as f32 * 0.01);
                let mut tuned = *grip;
                if self.rot_deg != [0, 0, 0] {
                    let user_r = Rotation {
                        pitch: (self.rot_deg[0] as f32).to_radians(),
                        roll: (self.rot_deg[1] as f32).to_radians(),
                        yaw: (self.rot_deg[2] as f32).to_radians(),
                    };
                    let [ux, uy, uz] = math::basis_of(user_r);
                    tuned.axes = [
                        apply_basis(grip.axes, ux),
                        apply_basis(grip.axes, uy),
                        apply_basis(grip.axes, uz),
                    ];
                }
                if let Some(rot) = tuned.rot_rad() {
                    return (pos, rot, true);
                }
            }
        }
        (self.attach_pos(Some(active_weapon)), self.static_attach_rot(), false)
    }

    /// Samples the right-hand gun's grip; a model's grip is kept once two samples in a row agree.
    fn sample_grip(&mut self, me: &Ped<'_>, rh_obj: usize, rh_model: u64) {
        if !self.mirror_grip || self.grip_cache.contains_key(&rh_model) {
            return;
        }
        let ped_ptr = me.entity().address();
        if self.hand_fix.map(|(p, _)| p) != Some(ped_ptr) {
            self.hand_fix = hand_mirror_fix(me).map(|f| (ped_ptr, f));
            if let Some((_, f)) = self.hand_fix {
                viper::log!(
                    "dual-wield: hand mirror fix-up x=({:.2},{:.2},{:.2}) y=({:.2},{:.2},{:.2}) z=({:.2},{:.2},{:.2})",
                    f[0].x, f[0].y, f[0].z, f[1].x, f[1].y, f[1].z, f[2].x, f[2].y, f[2].z
                );
            }
        }
        let Some((_, fix)) = self.hand_fix else { return };
        let Some(grip) = measure_mirrored_grip(me, rh_obj, &fix) else {
            self.grip_sample = None;
            return;
        };
        match self.grip_sample {
            Some((m, prev)) if m == rh_model && prev.close_to(&grip) => {
                self.grip_cache.insert(rh_model, grip);
                self.grip_sample = None;
                self.reattach_needed = true;
                viper::log!(
                    "dual-wield: measured grip for model={rh_model:#x}: pos=({:.3},{:.3},{:.3}) x=({:.2},{:.2},{:.2}) z=({:.2},{:.2},{:.2})",
                    grip.pos.x, grip.pos.y, grip.pos.z,
                    grip.axes[0].x, grip.axes[0].y, grip.axes[0].z, grip.axes[2].x, grip.axes[2].y, grip.axes[2].z
                );
            }
            _ => self.grip_sample = Some((rh_model, grip)),
        }
    }

    fn by_group(&mut self, g: &Game<'_>) -> BTreeMap<String, Vec<WeaponModel>> {
        self.ensure_catalog(g);
        let mut map: BTreeMap<String, Vec<WeaponModel>> = BTreeMap::new();
        for w in &self.catalog {
            let grp = Self::group_of(w).to_string();
            map.entry(grp).or_default().push(w.clone());
        }
        map
    }

    fn despawn_prop(&mut self, reason: &str) {
        // A request still in flight is dropped; its object is deleted when it arrives.
        self.pending_gun = None;
        let Some(prop) = self.offhand_prop.take() else {
            return;
        };
        if prop.is_alive() {
            self.natives.detach_entity(prop.handle);
            delete_weapon_object(prop.ptr, reason);
        }
    }

    /// What the off-hand gun is built from: the right-hand gun's model when it copies the held gun,
    /// else the custom weapon's hash (top bit set).
    fn offhand_key(active: Weapon, held: Weapon, held_model: u64) -> u64 {
        if active == held {
            held_model
        } else {
            (1 << 63) | active.hash() as u64
        }
    }

    fn active_offhand_weapon(&self, held: Weapon) -> Weapon {
        if self.mirror_held {
            held
        } else {
            self.second_weapon
                .filter(|&w| self.is_dual_wieldable_firearm(w))
                .unwrap_or(held)
        }
    }

    fn sync_offhand_prop(&mut self, g: &Game<'_>, me: &Ped<'_>) {
        if !self.enabled || !self.show_prop {
            self.despawn_prop("disabled");
            return;
        }
        if g.cutscene_active() {
            self.despawn_prop("cutscene");
            return;
        }
        if me.death_state().ok() != Some(DeathState::Alive) {
            self.despawn_prop("not_alive");
            return;
        }
        if me.vehicle().ok().flatten().is_some() {
            self.despawn_prop("in_vehicle");
            return;
        }
        let Some(held) = me.weapon_in_hand().ok().flatten() else {
            self.despawn_prop("unarmed");
            return;
        };
        self.ensure_catalog(g);
        if !self.is_dual_wieldable_firearm(held) {
            self.despawn_prop("non_firearm");
            return;
        }

        let ped_ent = me.entity();
        let ped_ptr = ped_ent.address();
        let ped_slot = ped_ent.slot();
        // The right-hand gun: its grip is measured once per model and mirrored into the left hand.
        let held_info = hand_object_info(self.natives.equip_comp_fn, ped_ptr);
        let Some((rh_obj, rh_model)) = held_info else {
            self.despawn_prop("holstered");
            return;
        };
        self.sample_grip(me, rh_obj, rh_model);
        let held_model = Some(rh_model);

        let skel = ped_skeleton(me);
        let Some(bone_idx) = skeleton_bone_index(skel, g_layout::native_mesh::BONE_L_HAND) else {
            self.despawn_prop("no_left_hand_bone");
            return;
        };

        // A custom off-hand weapon whose info isn't in memory: a copy of the right-hand gun until it is.
        let active_weapon = Some(self.active_offhand_weapon(held))
            .filter(|&w| w == held || weapon_object::weapon_loaded(w.hash()))
            .unwrap_or(held);
        let key = Self::offhand_key(active_weapon, held, rh_model);

        // Keep the existing gun while it is alive, on the same player ped and built from the same gun.
        if let Some(mut prop) = self.offhand_prop {
            if prop.is_alive()
                && prop.key == key
                && prop.ped_ptr == ped_ptr
                && prop.ped_slot == ped_slot
                && prop.bone_idx == bone_idx
            {
                // Attach once; the game then carries the gun with the hand bone every frame. Only a
                // new measured grip, an alignment change, or the left hand taking or letting go of
                // the right-hand gun (GTA VI's two-handed hold) attaches it again.
                let (pos, rot, measured) = self.grip_pose(active_weapon, held_model);
                let user_delta = [
                    self.pos_cm[0] - DEFAULT_POS_CM[0],
                    self.pos_cm[1] - DEFAULT_POS_CM[1],
                    self.pos_cm[2] - DEFAULT_POS_CM[2],
                ];
                // The game moves an attached object from the next frame on: until then its matrix
                // still has the previous attachment.
                let now = sys::now_ms();
                if now.saturating_sub(prop.attached_ms) < ATTACH_SETTLE_MS {
                    return;
                }
                let min_sep = min_aim_separation_for_group(self.weapon_group(active_weapon));
                let clasp_dist = if prop.clasp_pose.is_some() { min_sep + CLASP_EXIT_EXTRA_M } else { min_sep };
                // The left hand where the game drew it (from the gun riding it), the skeleton's as a fallback.
                let Some(hand) = hand_frame_from_attached(prop.ptr, prop.attached)
                    .or_else(|| bone_world_frame(me, g_layout::native_mesh::BONE_L_HAND))
                else {
                    return;
                };
                let akimbo = akimbo_pose_for_live_ped(
                    me,
                    hand,
                    rh_obj,
                    pos,
                    user_delta,
                    self.rot_deg,
                    rot,
                    min_sep,
                    clasp_dist,
                    self.mirror_grip,
                );
                if let (Some((ak_pos, ak_rot)), Ok(ped_h)) = (akimbo, ped_ent.handle()) {
                    // The hands hold still relative to each other in the clasp, so the pose taken
                    // when it starts stays right: attach again only if the hands moved apart since
                    // (the clasp settling in) or a setting changed.
                    let refit = match prop.clasp_pose {
                        None => true,
                        Some((p0, r0)) => {
                            (p0 - ak_pos).length() > CLASP_REFIT_M
                                || rot_delta_cos(r0, ak_rot) < CLASP_REFIT_COS
                                || self.reattach_needed
                        }
                    };
                    if refit {
                        self.reattach_needed = false;
                        self.natives.attach_to_bone(prop.handle, ped_h, bone_idx, ak_pos, ak_rot);
                        prop.clasp_pose = Some((ak_pos, ak_rot));
                        prop.attached = (ak_pos, ak_rot);
                        prop.attached_ms = now;
                        self.offhand_prop = Some(prop);
                        // What the hold was judged on: the guns' distance as drawn, and how far the
                        // skeleton buffer's left hand is from the drawn one.
                        // SAFETY: live objects (the prop is alive, `rh_obj` came from the equip component).
                        let guns = unsafe { (engine::position(prop.ptr) - engine::position(rh_obj)).length() };
                        let skel_off = bone_world_frame(me, g_layout::native_mesh::BONE_L_HAND)
                            .map_or(-1.0, |(bp, _)| (bp - hand.0).length());
                        viper::log!(
                            "dual-wield: two-handed hold: off-hand gun attached at pos=({:.3},{:.3},{:.3}) on the left hand (guns were {:.3} m apart, skeleton hand off by {:.3} m)",
                            ak_pos.x, ak_pos.y, ak_pos.z, guns, skel_off
                        );
                    }
                    return;
                }
                if prop.clasp_pose.is_some() {
                    prop.clasp_pose = None;
                    self.reattach_needed = true;
                    self.offhand_prop = Some(prop);
                }
                if self.reattach_needed || measured != prop.grip_measured {
                    if let Ok(ped_h) = ped_ent.handle() {
                        self.reattach_needed = false;
                        self.natives.set_entity_collision(prop.handle, false);
                        self.natives.attach_to_bone(prop.handle, ped_h, bone_idx, pos, rot);
                        prop.grip_measured = measured;
                        prop.attached = (pos, rot);
                        prop.attached_ms = now;
                        self.offhand_prop = Some(prop);
                        viper::log!(
                            "dual-wield: re-attached off-hand gun (measured grip={measured}) pos=({:.3},{:.3},{:.3}) rot=({:.1},{:.1},{:.1}) deg",
                            pos.x, pos.y, pos.z, rot.x.to_degrees(), rot.y.to_degrees(), rot.z.to_degrees()
                        );
                    }
                }
                return;
            }
            self.despawn_prop("weapon_or_ped_changed");
        }

        let now = sys::now_ms();
        if let Some(p) = self.pending_gun {
            let mut stale = Vec::new();
            let outcome = weapon_object::take(p.request, &mut stale);
            for obj in stale {
                delete_weapon_object(obj, "late request");
            }
            match outcome {
                None if now.saturating_sub(p.since_ms) < WEAPON_OBJECT_TIMEOUT_MS => return,
                None => {
                    viper::log!("dual-wield: weapon object request {} timed out", p.request);
                    self.pending_gun = None;
                    self.gun_retry_ms = now + WEAPON_OBJECT_RETRY_MS;
                    return;
                }
                Some(None) => {
                    viper::log!("dual-wield: the game gave up weapon object request {}", p.request);
                    self.pending_gun = None;
                    self.gun_retry_ms = now + WEAPON_OBJECT_RETRY_MS;
                    return;
                }
                Some(Some(obj)) => {
                    self.pending_gun = None;
                    if p.key != key || p.ped_ptr != ped_ptr || p.ped_slot != ped_slot {
                        delete_weapon_object(obj, "weapon or ped changed while it was made");
                        return;
                    }
                    self.attach_new_gun(me, obj, key, bone_idx, active_weapon, held_model, rh_obj);
                    return;
                }
            }
        }
        if now < self.gun_retry_ms {
            return;
        }
        let Ok(spawn_pos) = me.position() else { return };
        let source = if active_weapon == held {
            match weapon_object::desc_of(rh_obj) {
                Some(desc) => weapon_object::Source::Desc(desc),
                None => return,
            }
        } else {
            weapon_object::Source::Weapon(active_weapon.hash())
        };
        // SAFETY: inside the game hook; the description was read from the live right-hand gun now.
        let result = unsafe { weapon_object::request(source, spawn_pos) };
        match result {
            Ok(request) => {
                self.pending_gun = Some(PendingGun { request, key, ped_ptr, ped_slot, since_ms: now });
                viper::log!(
                    "dual-wield: requested off-hand weapon object {request} for {:#x} ({})",
                    active_weapon.hash(),
                    match source {
                        weapon_object::Source::Desc(d) => format!("copy of the held gun, {} components", weapon_object::component_count(d)),
                        weapon_object::Source::Weapon(_) => String::from("default weapon"),
                    }
                );
            }
            Err(e) => {
                viper::log!("dual-wield: no off-hand weapon object for {:#x}: {e:?}", active_weapon.hash());
                self.gun_retry_ms = now + WEAPON_OBJECT_RETRY_MS;
            }
        }
    }

    /// Attaches a weapon object the game just made to the left hand.
    #[allow(clippy::too_many_arguments)]
    fn attach_new_gun(
        &mut self,
        me: &Ped<'_>,
        obj: usize,
        key: u64,
        bone_idx: i32,
        active_weapon: Weapon,
        held_model: Option<u64>,
        rh_obj: usize,
    ) {
        let Some(slot) = Pool::Objects.slot_of(obj) else { return };
        // SAFETY: a live object in the object pool, inside the game hook.
        let obj_h = Handle(unsafe { engine::script_handle(obj) });
        let ped_ent = me.entity();
        let (Ok(ped_h), false) = (ped_ent.handle(), obj_h.is_none()) else {
            delete_weapon_object(obj, "no script handle");
            return;
        };

        let (base_pos, base_rot, measured) = self.grip_pose(active_weapon, held_model);
        let user_delta = [
            self.pos_cm[0] - DEFAULT_POS_CM[0],
            self.pos_cm[1] - DEFAULT_POS_CM[1],
            self.pos_cm[2] - DEFAULT_POS_CM[2],
        ];
        let min_sep = min_aim_separation_for_group(self.weapon_group(active_weapon));
        let clasp_pose = bone_world_frame(me, g_layout::native_mesh::BONE_L_HAND).and_then(|hand| {
            akimbo_pose_for_live_ped(
                me,
                hand,
                rh_obj,
                base_pos,
                user_delta,
                self.rot_deg,
                base_rot,
                min_sep,
                min_sep,
                self.mirror_grip,
            )
        });
        let (init_pos, init_rot) = clasp_pose.unwrap_or((base_pos, base_rot));

        self.natives.set_entity_collision(obj_h, false);
        if !self.natives.attach_to_bone(obj_h, ped_h, bone_idx, init_pos, init_rot) {
            delete_weapon_object(obj, "attach unavailable");
            return;
        }

        let bounds = self.natives.local_bounds(obj_h);
        let muzzle = bounds.map(|(_, hi)| hi.x).filter(|x| (0.05..1.6).contains(x));
        self.reattach_needed = false;
        self.offhand_prop = Some(OffhandProp {
            muzzle,
            ptr: obj,
            slot,
            handle: obj_h,
            key,
            ped_ptr: ped_ent.address(),
            ped_slot: ped_ent.slot(),
            bone_idx,
            grip_measured: measured,
            clasp_pose,
            attached: (init_pos, init_rot),
            attached_ms: sys::now_ms(),
        });
        // SAFETY: a live object.
        let model = unsafe { engine::model_of(obj) };
        viper::log!(
            "dual-wield: attached off-hand weapon object {obj:#x} model={model:#x} cweapon={:#x} components={} to BONE_L_HAND idx={bone_idx} measured_grip={measured} bounds={:?}",
            weapon_object::cweapon_of(obj),
            weapon_object::desc_of(obj).map_or(0, weapon_object::component_count),
            bounds.map(|(lo, hi)| [lo.x, lo.y, lo.z, hi.x, hi.y, hi.z]),
        );
    }

    fn tick(&mut self, g: &Game<'_>) {
        let Ok(me) = g.player() else {
            self.primed = false;
            self.last_attack_input_ms = 0;
            self.despawn_prop("no_player");
            return;
        };

        self.natives.ensure();

        let now = sys::now_ms();
        let in_veh = me.vehicle().ok().flatten();
        let attack_held = is_fire_control_active(g, in_veh.is_some());
        if attack_held {
            self.last_attack_input_ms = now;
        }

        // Weapon objects of requests that were dropped (holstered, weapon changed) arrive late.
        if self.pending_gun.is_none() {
            for obj in weapon_object::take_all() {
                delete_weapon_object(obj, "dropped request");
            }
        }

        self.sync_offhand_prop(g, &me);

        let fired_ms = me.last_fired_ms().unwrap_or(0);
        if !self.primed {
            self.last_fired_ms = fired_ms;
            self.primed = true;
            return;
        }
        if fired_ms == 0 || fired_ms == self.last_fired_ms {
            return;
        }
        self.last_fired_ms = fired_ms;

        // Suppress any asynchronous `last_fired_ms` echo produced by our own off-hand shot.
        if now.saturating_sub(self.last_offhand_shot_ms) < MIN_OFFHAND_INTERVAL_MS {
            return;
        }

        if !self.enabled || self.menu_open || g.cutscene_active() {
            return;
        }
        if me.death_state().ok() != Some(DeathState::Alive) {
            return;
        }

        // Require the player to actually be pulling (or have just tapped) the fire trigger.
        let within_grace = self.last_attack_input_ms != 0
            && now.saturating_sub(self.last_attack_input_ms) <= ATTACK_GRACE_MS;
        if !attack_held && !within_grace {
            return;
        }

        // Require the player to actively hold a dual-wieldable firearm right now.
        // Never fire when unarmed, holstered, or holding melee/thrown weapons.
        let Some(held) = me.weapon_in_hand().ok().flatten() else {
            return;
        };
        self.ensure_catalog(g);
        if !self.is_dual_wieldable_firearm(held) {
            return;
        }
        if in_veh.is_none()
            && self.natives.equip_comp_fn != 0
            && hand_object_info(self.natives.equip_comp_fn, me.entity().address()).is_none()
        {
            return;
        }

        let weapon = self.active_offhand_weapon(held);
        let muzzle_len = self
            .offhand_prop
            .filter(|p| p.is_alive())
            .and_then(|p| p.muzzle)
            .unwrap_or_else(|| Self::muzzle_length_for_group(self.weapon_group(weapon)));

        let Ok(pos) = me.position() else { return };
        let Ok(owner) = me.entity().handle() else { return };
        let ignore = in_veh
            .as_ref()
            .and_then(|v| v.entity().handle().ok())
            .unwrap_or(owner);

        let cam = g.gameplay_camera();
        let [cam_right, cam_fwd, _cam_up] = math::basis_of(cam.rotation);

        // Fire from the off-hand gun prop's actual muzzle tip (with fallback to left-hand bone,
        // then camera-relative left-side offset when in a vehicle or when the prop is hidden).
        let muzzle = if let Some(prop) = self.offhand_prop.filter(|p| p.is_alive()) {
            if let Ok(ent) = g.entity_from_handle(prop.handle) {
                if let Ok(prop_pos) = ent.position() {
                    let barrel_dir = ent
                        .basis()
                        .ok()
                        .and_then(|b| normalize(b[0]))
                        .filter(|d| d.dot(cam_fwd) > 0.5)
                        .unwrap_or(cam_fwd);
                    prop_pos + barrel_dir * muzzle_len
                } else {
                    pos - cam_right * 0.38 + cam_fwd * 0.65 + Vec3::new(0.0, 0.0, 0.45)
                }
            } else {
                pos - cam_right * 0.38 + cam_fwd * 0.65 + Vec3::new(0.0, 0.0, 0.45)
            }
        } else if in_veh.is_some() {
            pos - cam_right * 0.65 + cam_fwd * 0.95 + Vec3::new(0.0, 0.0, 0.55)
        } else if let Some(hand_pos) = left_hand_world_pos(&me) {
            hand_pos + cam_fwd * muzzle_len
        } else {
            pos - cam_right * 0.38 + cam_fwd * 0.65 + Vec3::new(0.0, 0.0, 0.45)
        };
        let target = cam.position + cam_fwd * 100.0;

        if self.natives
            .shoot_bullet(muzzle, target, self.damage(), weapon.hash(), owner, ignore)
        {
            self.last_offhand_shot_ms = now;
            self.play_muzzle_flash(g, weapon, muzzle_len);
            // Consume the tap grace window when the trigger isn't held so a single tap fires once.
            if !attack_held {
                self.last_attack_input_ms = 0;
            }
            // Immediately absorb any synchronous `last_fired_ms` update caused by our own shot
            // so `SHOOT_SINGLE_BULLET_BETWEEN_COORDS` can never re-trigger itself on the next tick.
            if let Ok(after_ms) = me.last_fired_ms() {
                if after_ms != 0 {
                    self.last_fired_ms = after_ms;
                }
            }
        }
    }
}

impl State {
    /// Plays the weapon muzzle-flash particle at the off-hand gun's barrel tip (weapon models point
    /// the barrel along +X; the flash effects fire along their +Y, hence the -90 degree yaw).
    fn play_muzzle_flash(&mut self, g: &Game<'_>, weapon: Weapon, muzzle_len: f32) {
        let Some(prop) = self.offhand_prop.filter(|p| p.is_alive()) else { return };
        let Ok(ent) = g.entity_from_handle(prop.handle) else { return };
        let group = self.weapon_group(weapon).to_string();
        self.shots += 1;
        let loaded: Vec<u32> = g.particle_effects().iter().map(|e| e.hash()).collect();
        let (candidates, scale) = muzzle_fx_candidates(&group);
        let fx = candidates
            .iter()
            .chain(MUZZLE_FX_ALL)
            .copied()
            .find(|n| loaded.binary_search(&ParticleEffect::from_name(n).hash()).is_ok());
        if !self.fx_logged.contains(&group) {
            self.fx_logged.push(group.clone());
            let found: Vec<&str> = MUZZLE_FX_ALL
                .iter()
                .copied()
                .filter(|n| loaded.binary_search(&ParticleEffect::from_name(n).hash()).is_ok())
                .collect();
            viper::log!(
                "dual-wield: muzzle flash for {:#x} ({group}): {fx:?} (of {} loaded effects; muzzle flashes loaded: {found:?})",
                weapon.hash(),
                loaded.len()
            );
        }
        let Some(fx) = fx else { return };
        let opts = EffectOptions {
            rotation: Vec3::new(0.0, 0.0, -core::f32::consts::FRAC_PI_2),
            scale,
            ..EffectOptions::default()
        };
        let played = g.play_particle_effect_on(ParticleEffect::from_name(fx), &ent, Vec3::new(muzzle_len, 0.0, 0.0), opts);
        if self.shots <= 3 || played.is_err() {
            viper::log!("dual-wield: off-hand shot {}: muzzle flash {fx} on {:#x}: {played:?}", self.shots, prop.ptr);
        }
    }
}

fn cycle_step(cur: i32, steps: &[i32]) -> i32 {
    if let Some(i) = steps.iter().position(|&v| v == cur) {
        steps[(i + 1) % steps.len()]
    } else {
        steps[0]
    }
}

fn wrap_deg(d: i32) -> i32 {
    let mut v = d % 360;
    if v > 180 {
        v -= 360;
    } else if v <= -180 {
        v += 360;
    }
    v
}

struct DualWieldMenu {
    state: Rc<RefCell<State>>,
}

impl DualWieldMenu {
    fn build_main(&self, g: &Game<'_>) -> Page {
        let mut st = self.state.borrow_mut();
        st.ensure_catalog(g);
        let second_label = if st.mirror_held {
            String::from("Mirror Held Gun")
        } else if let Some(w) = st.second_weapon {
            st.label_for(w)
        } else {
            String::from("None (pick one)")
        };

        let rows = alloc::vec![
            Row::toggle("Dual Wield", st.enabled)
                .description("Hold and fire a second weapon in your left hand whenever you shoot"),
            Row::toggle("Show Off-Hand Gun", st.show_prop)
                .description("Visibly attach the second weapon model to your left hand"),
            Row::toggle("Mirror Right-Hand Grip", st.mirror_grip)
                .description("Hold the off-hand gun the way your right hand holds its gun (off: use the grip profile)"),
            Row::toggle("Mirror Held Weapon (Akimbo)", st.mirror_held)
                .description("Automatically dual-wield a copy of whatever weapon you are holding"),
            Row::submenu("Choose Second Weapon")
                .detail(second_label)
                .description("Pick any weapon from the GTA VI catalog as your off-hand gun"),
            Row::action("Off-Hand Bullet Damage")
                .detail(format!("{}", st.damage()))
                .description("Cycle damage per shot for the second weapon"),
            Row::submenu("Off-Hand Grip Alignment")
                .detail(String::from(st.grip_profile_label()))
                .description("Pick a weapon grip profile (Auto / Pistol / SMG / Rifle) or fine-tune palm offset & angles"),
            Row::action("Give Selected Second Weapon to Player")
                .description("Adds the chosen second weapon with ammo to your inventory"),
        ];
        Page::new(PAGE_MAIN, format!("Dual Wield v{MOD_VERSION}"), rows)
    }

    fn build_align(&self) -> Page {
        let st = self.state.borrow();
        let rows = alloc::vec![
            Row::action("Grip Profile")
                .detail(String::from(st.grip_profile_label()))
                .description("Cycle preset left-hand grip profiles: Auto (by weapon), Pistol, SMG, or Rifle"),
            Row::action("Grip Offset X (Palm)")
                .detail(format!("{:+.2} m", st.pos_cm[0] as f32 * 0.01))
                .description("Cycle X offset relative to the left hand bone"),
            Row::action("Grip Offset Y (Side)")
                .detail(format!("{:+.2} m", st.pos_cm[1] as f32 * 0.01))
                .description("Cycle Y offset relative to the left hand bone"),
            Row::action("Grip Offset Z (Height)")
                .detail(format!("{:+.2} m", st.pos_cm[2] as f32 * 0.01))
                .description("Cycle Z offset relative to the left hand bone"),
            Row::action("Grip Pitch")
                .detail(format!("{} deg", st.rot_deg[0]))
                .description("Rotate off-hand gun pitch by +15 degrees"),
            Row::action("Grip Roll")
                .detail(format!("{} deg", st.rot_deg[1]))
                .description("Rotate off-hand gun roll by +15 degrees"),
            Row::action("Grip Yaw")
                .detail(format!("{} deg", st.rot_deg[2]))
                .description("Rotate off-hand gun yaw by +15 degrees"),
            Row::action("Flip Grip 180 deg (Roll)")
                .description("Quickly flip the off-hand gun upside-down / right-side-up"),
            Row::action("Reset Grip Alignment to Defaults")
                .description("Restore Auto profile and default left-hand position and rotation"),
        ];
        Page::new(PAGE_ALIGN, "Off-Hand Grip Alignment", rows)
    }

    fn build_categories(&self, g: &Game<'_>) -> Page {
        let mut st = self.state.borrow_mut();
        let groups = st.by_group(g);
        st.open_groups.clear();
        let mut rows = Vec::new();
        for (grp, list) in &groups {
            st.open_groups.push(grp.clone());
            rows.push(
                Row::submenu(format!("{grp} ({})", list.len()))
                    .description("Pick any weapon in this category as your second gun"),
            );
        }
        Page::new(PAGE_CATEGORIES, "Second Weapon Category", rows)
    }

    fn build_weapons(&self, g: &Game<'_>, grp: &str) -> Page {
        let mut st = self.state.borrow_mut();
        let groups = st.by_group(g);
        let list = groups.get(grp).cloned().unwrap_or_default();
        let selected = st.second_weapon;
        st.open_weapons = list.clone();

        let rows: Vec<Row> = list
            .iter()
            .map(|w| {
                let detail = if selected == Some(w.weapon) && !st.mirror_held {
                    "selected"
                } else {
                    ""
                };
                Row::action(w.label())
                    .detail(detail)
                    .description("Set as your off-hand dual-wield weapon")
            })
            .collect();
        Page::new(PAGE_WEAPONS, format!("{grp} ({})", list.len()), rows)
    }

    fn save_align(&self, g: &Game<'_>) {
        let st = self.state.borrow();
        let _ = g.store().set("dual_wield.grip_profile", st.grip_profile as i64);
        let _ = g.store().set("dual_wield.pos_x_cm", st.pos_cm[0] as i64);
        let _ = g.store().set("dual_wield.pos_y_cm", st.pos_cm[1] as i64);
        let _ = g.store().set("dual_wield.pos_z_cm", st.pos_cm[2] as i64);
        let _ = g.store().set("dual_wield.rot_x_deg", st.rot_deg[0] as i64);
        let _ = g.store().set("dual_wield.rot_y_deg", st.rot_deg[1] as i64);
        let _ = g.store().set("dual_wield.rot_z_deg", st.rot_deg[2] as i64);
    }
}

impl MenuHandler for DualWieldMenu {
    fn open(&mut self, g: &Game<'_>) -> Result<Page> {
        self.state.borrow_mut().menu_open = true;
        Ok(self.build_main(g))
    }

    fn event(&mut self, g: &Game<'_>, menu: &mut Menu, event: Event) -> Result<()> {
        match event {
            Event::Closed => {
                let mut st = self.state.borrow_mut();
                st.menu_open = false;
                st.primed = false;
                st.last_attack_input_ms = 0;
            }
            Event::Toggled {
                page: PAGE_MAIN,
                row: ROW_ENABLE,
                on,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    st.enabled = on;
                    st.primed = false;
                    st.last_attack_input_ms = 0;
                    if !on {
                        st.despawn_prop("menu_disabled");
                    }
                }
                let _ = g.store().set("dual_wield.enabled", on);
                let _ = g.notify(if on {
                    "Dual Wield: ON"
                } else {
                    "Dual Wield: OFF"
                });
            }
            Event::Toggled {
                page: PAGE_MAIN,
                row: ROW_SHOW_PROP,
                on,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    st.show_prop = on;
                    if !on {
                        st.despawn_prop("show_prop_off");
                    }
                }
                let _ = g.store().set("dual_wield.show_prop", on);
                let _ = g.notify(if on {
                    "Off-Hand Gun Visual: ON"
                } else {
                    "Off-Hand Gun Visual: OFF"
                });
            }
            Event::Toggled {
                page: PAGE_MAIN,
                row: ROW_AIM_TRACKING,
                on,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    st.mirror_grip = on;
                    st.grip_sample = None;
                    st.reattach_needed = true;
                }
                let _ = g.store().set("dual_wield.mirror_grip", on);
                let _ = g.notify(if on {
                    "Mirror Right-Hand Grip: ON"
                } else {
                    "Mirror Right-Hand Grip: OFF (grip profile)"
                });
            }
            Event::Toggled {
                page: PAGE_MAIN,
                row: ROW_MIRROR,
                on,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    st.mirror_held = on;
                }
                let _ = g.store().set("dual_wield.mirror_held", on);
                let refreshed = self.build_main(g);
                if let Some(p) = menu.page_mut() {
                    p.set_rows(refreshed.rows);
                }
                let _ = g.notify(if on {
                    "Akimbo Mirror: ON (matches held gun)"
                } else {
                    "Akimbo Mirror: OFF (uses custom second gun)"
                });
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_PICK_WEAPON,
            } => {
                menu.push(self.build_categories(g));
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_DAMAGE,
            } => {
                let dmg = {
                    let mut st = self.state.borrow_mut();
                    st.damage_idx = (st.damage_idx + 1) % DAMAGE_PRESETS.len();
                    st.damage()
                };
                let _ = g
                    .store()
                    .set("dual_wield.damage_idx", self.state.borrow().damage_idx as i64);
                let refreshed = self.build_main(g);
                if let Some(p) = menu.page_mut() {
                    p.set_rows(refreshed.rows);
                }
                let _ = g.notify(&format!("Dual Wield damage: {dmg}"));
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_ALIGN,
            } => {
                menu.push(self.build_align());
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_GIVE_SECOND,
            } => {
                let w_opt = self.state.borrow().second_weapon;
                if let Some(w) = w_opt {
                    let label = self.state.borrow().label_for(w);
                    if let Ok(me) = g.player() {
                        let _ = me.give_weapon(w, 500);
                        let _ = g.notify(&format!("Gave {label}"));
                    }
                } else {
                    let _ = g.notify("Choose a second weapon first");
                }
            }
            Event::Selected {
                page: PAGE_ALIGN,
                row,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    match row {
                        ROW_ALIGN_PROFILE => {
                            st.grip_profile = (st.grip_profile + 1) % GRIP_PROFILE_LABELS.len();
                            match st.grip_profile {
                                0 => st.pos_cm = DEFAULT_POS_CM,
                                1 => st.pos_cm = GRIP_PISTOL_POS_CM,
                                2 => st.pos_cm = GRIP_SMG_POS_CM,
                                3 => st.pos_cm = GRIP_RIFLE_POS_CM,
                                _ => {}
                            }
                            st.rot_deg = DEFAULT_ROT_DEG;
                        }
                        ROW_ALIGN_X => st.pos_cm[0] = cycle_step(st.pos_cm[0], POS_X_STEPS_CM),
                        ROW_ALIGN_Y => st.pos_cm[1] = cycle_step(st.pos_cm[1], POS_Y_STEPS_CM),
                        ROW_ALIGN_Z => st.pos_cm[2] = cycle_step(st.pos_cm[2], POS_Z_STEPS_CM),
                        ROW_ALIGN_PITCH => {
                            st.rot_deg[0] = wrap_deg(st.rot_deg[0] + ROT_STEP_DEG)
                        }
                        ROW_ALIGN_ROLL => {
                            st.rot_deg[1] = wrap_deg(st.rot_deg[1] + ROT_STEP_DEG)
                        }
                        ROW_ALIGN_YAW => st.rot_deg[2] = wrap_deg(st.rot_deg[2] + ROT_STEP_DEG),
                        ROW_ALIGN_FLIP => st.rot_deg[1] = wrap_deg(st.rot_deg[1] + 180),
                        ROW_ALIGN_RESET => {
                            st.grip_profile = 0;
                            st.pos_cm = DEFAULT_POS_CM;
                            st.rot_deg = DEFAULT_ROT_DEG;
                        }
                        _ => {}
                    }
                    st.reattach_needed = true;
                }
                self.save_align(g);
                let refreshed = self.build_align();
                if let Some(p) = menu.page_mut() {
                    p.set_rows(refreshed.rows);
                }
            }
            Event::Selected {
                page: PAGE_CATEGORIES,
                row,
            } => {
                let grp_opt = self.state.borrow().open_groups.get(row).cloned();
                if let Some(grp) = grp_opt {
                    menu.push(self.build_weapons(g, &grp));
                }
            }
            Event::Selected {
                page: PAGE_WEAPONS,
                row,
            } => {
                let w_opt = self.state.borrow().open_weapons.get(row).cloned();
                if let Some(w) = w_opt {
                    {
                        let mut st = self.state.borrow_mut();
                        st.second_weapon = Some(w.weapon);
                        st.mirror_held = false;
                        st.enabled = true;
                        st.primed = false;
                        st.last_attack_input_ms = 0;
                    }
                    let _ = g
                        .store()
                        .set("dual_wield.second_hash", w.weapon.hash() as i64);
                    let _ = g.store().set("dual_wield.mirror_held", false);
                    let _ = g.store().set("dual_wield.enabled", true);
                    let _ = g.notify(&format!("Second weapon: {} (Dual Wield ON)", w.label()));
                    let grp = State::group_of(&w).to_string();
                    let refreshed = self.build_weapons(g, &grp);
                    if let Some(p) = menu.page_mut() {
                        p.set_rows(refreshed.rows);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn register(m: &mut Mod) {
    let state = Rc::new(RefCell::new(State::new()));

    let s_start = Rc::clone(&state);
    m.on_start(move |g| {
        {
            let mut st = s_start.borrow_mut();
            st.enabled = g.store().get_bool("dual_wield.enabled").unwrap_or(false);
            st.show_prop = g.store().get_bool("dual_wield.show_prop").unwrap_or(true);
            st.mirror_grip = g.store().get_bool("dual_wield.mirror_grip").unwrap_or(true);
            st.mirror_held = g.store().get_bool("dual_wield.mirror_held").unwrap_or(true);
            if let Some(h) = g.store().get_i64("dual_wield.second_hash") {
                if h > 0 {
                    st.second_weapon = Some(Weapon::from_hash(h as u32));
                }
            }
            if let Some(idx) = g.store().get_i64("dual_wield.damage_idx") {
                if idx >= 0 {
                    st.damage_idx = (idx as usize) % DAMAGE_PRESETS.len();
                }
            }
            if let Some(prof) = g.store().get_i64("dual_wield.grip_profile") {
                if prof >= 0 {
                    st.grip_profile = (prof as usize) % GRIP_PROFILE_LABELS.len();
                }
            }
            if let Some(v) = g.store().get_i64("dual_wield.pos_x_cm") {
                st.pos_cm[0] = v as i32;
            }
            if let Some(v) = g.store().get_i64("dual_wield.pos_y_cm") {
                st.pos_cm[1] = v as i32;
            }
            if let Some(v) = g.store().get_i64("dual_wield.pos_z_cm") {
                st.pos_cm[2] = v as i32;
            }
            if let Some(v) = g.store().get_i64("dual_wield.rot_x_deg") {
                st.rot_deg[0] = wrap_deg(v as i32);
            }
            if let Some(v) = g.store().get_i64("dual_wield.rot_y_deg") {
                st.rot_deg[1] = wrap_deg(v as i32);
            }
            if let Some(v) = g.store().get_i64("dual_wield.rot_z_deg") {
                st.rot_deg[2] = wrap_deg(v as i32);
            }
            st.natives.ensure();
            st.primed = false;
        }
        let s_tick = Rc::clone(&s_start);
        g.every(16, move |g| {
            s_tick.borrow_mut().tick(g);
            Ok(Flow::Continue)
        });
        Ok(())
    });

    let s_unload = Rc::clone(&state);
    m.on_unload(move |_g| {
        s_unload.borrow_mut().despawn_prop("mod_unload");
        Ok(())
    });

    let s_toggle = Rc::clone(&state);
    m.unbound_action("toggle_dual_wield", move |g| {
        let on = {
            let mut st = s_toggle.borrow_mut();
            st.enabled = !st.enabled;
            st.primed = false;
            st.last_attack_input_ms = 0;
            if !st.enabled {
                st.despawn_prop("hotkey_disabled");
            }
            st.enabled
        };
        let _ = g.store().set("dual_wield.enabled", on);
        let _ = g.notify(if on {
            "Dual Wield: ON"
        } else {
            "Dual Wield: OFF"
        });
        Ok(())
    });

    let s_menu = Rc::clone(&state);
    m.mod_menu(DualWieldMenu { state: s_menu });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident_basis() -> Mat3 {
        [
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ]
    }

    #[test]
    fn akimbo_separates_pistols_when_two_handed_aim_pulls_hands_together() {
        // Exact measured geometry from live GTA VI pistol aiming (r_hand and l_hand 7.7 cm apart,
        // base off-hand position only 3.7 cm from right-hand pistol).
        let l_hand_pos = Vec3::new(-2268.841, -5699.316, 5.015);
        let rh_pos = Vec3::new(-2268.940, -5699.210, 5.110);
        // Gun barrel pointing North (+Y), side along -X, sights up (+Z)
        let rh_basis = [
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        // Arbitrary rotated left hand bone
        let l_hand_basis = math::basis_of(Rotation {
            pitch: 0.4,
            roll: -1.1,
            yaw: 0.7,
        });
        let base_local_pos = Vec3::new(0.149, 0.054, 0.045);
        let ped_right = Vec3::new(1.0, 0.0, 0.0);
        let min_sep = min_aim_separation_for_group("Pistol");

        let (local_pos, local_rot) = compute_akimbo_attach_pose(
            l_hand_pos,
            l_hand_basis,
            rh_pos,
            rh_basis,
            ped_right,
            base_local_pos,
            [0, 0, 0],
            [0, 0, 0],
            Vec3::new(0.0, 0.0, 0.0),
            min_sep,
            min_sep,
            true,
        )
        .expect("the two-handed hold must return the separated pose");

        // Reconstruct world position of the attached off-hand pistol on BONE_L_HAND:
        let world_pos = l_hand_pos + apply_basis(l_hand_basis, local_pos);
        let sep = (world_pos - rh_pos).length();
        assert!(
            abs(sep - min_sep) < 1e-4,
            "expected {min_sep}m separation, got {sep}m"
        );
        // Must sit directly to the shooter's LEFT (-X when facing +Y) at the same height!
        assert!(world_pos.x < rh_pos.x - 0.27);
        assert!(abs(world_pos.y - rh_pos.y) < 1e-4);
        assert!(abs(world_pos.z - rh_pos.z) < 1e-4);

        // Reconstruct world orientation and confirm it is parallel to the right-hand pistol!
        let local_basis = math::basis_of(Rotation {
            pitch: local_rot.x,
            roll: local_rot.y,
            yaw: local_rot.z,
        });
        let world_fwd = apply_basis(l_hand_basis, local_basis[0]);
        let world_up = apply_basis(l_hand_basis, local_basis[2]);
        assert!(world_fwd.dot(rh_basis[0]) > 0.999);
        assert!(world_up.dot(rh_basis[2]) > 0.999);
    }

    #[test]
    fn akimbo_stays_separated_in_post_shot_two_handed_stance_and_releases_in_idle() {
        let rh_pos = Vec3::new(0.0, 0.5, 1.2);
        let rh_basis = [
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        let l_hand_basis = ident_basis();
        let ped_right = Vec3::new(1.0, 0.0, 0.0);
        let min_sep = min_aim_separation_for_group("Pistol");

        // 1. Hands 6 cm apart (two-handed hold, aiming or the post-shot combat stance)
        let close_l_hand = Vec3::new(-0.06, 0.5, 1.2);
        let res = compute_akimbo_attach_pose(
            close_l_hand,
            l_hand_basis,
            rh_pos,
            rh_basis,
            ped_right,
            Vec3::new(0.0, 0.0, 0.0),
            [0, 0, 0],
            [0, 0, 0],
            Vec3::new(0.0, 0.0, 0.0),
            min_sep,
            min_sep,
            true,
        );
        assert!(res.is_some(), "two-handed proximity must stay separated");
        let (lp, _) = res.unwrap();
        let wp = close_l_hand + apply_basis(l_hand_basis, lp);
        assert!(abs((wp - rh_pos).length() - min_sep) < 1e-4);

        // 2. Relaxed idle: left hand is down at the side (~0.52m away) -> returns None (keep mirrored grip)
        let idle_l_hand = Vec3::new(-0.52, 0.4, 0.9);
        let res_idle = compute_akimbo_attach_pose(
            idle_l_hand,
            l_hand_basis,
            rh_pos,
            rh_basis,
            ped_right,
            Vec3::new(0.0, 0.0, 0.0),
            [0, 0, 0],
            [0, 0, 0],
            Vec3::new(0.0, 0.0, 0.0),
            min_sep,
            min_sep,
            true,
        );
        assert!(res_idle.is_none(), "relaxed idle must preserve natural mirrored grip");
    }

    #[test]
    fn akimbo_rifle_separation_and_user_alignment_deltas() {
        let rh_pos = Vec3::new(1.0, 2.0, 3.0);
        let rh_basis = [
            Vec3::new(1.0, 0.0, 0.0), // pointing East (+X) -> left is North (+Y)
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        let l_hand_pos = Vec3::new(1.25, 2.02, 3.0); // left hand forward on rifle forend
        let l_hand_basis = ident_basis();
        let min_sep = min_aim_separation_for_group("Rifle");
        assert!(abs(min_sep - 0.34) < 1e-5);

        // User adds +5 cm lateral separation and +2 cm height delta
        let (lp, _) = compute_akimbo_attach_pose(
            l_hand_pos,
            l_hand_basis,
            rh_pos,
            rh_basis,
            Vec3::new(0.0, -1.0, 0.0),
            Vec3::new(0.0, 0.0, 0.0),
            [0, 5, 2],
            [0, 0, 0],
            Vec3::new(0.0, 0.0, 0.0),
            min_sep,
            min_sep,
            true,
        )
        .unwrap();
        let wp = l_hand_pos + apply_basis(l_hand_basis, lp);
        assert!(abs(wp.x - rh_pos.x) < 1e-4);
        assert!(abs((wp.y - rh_pos.y) - 0.39) < 1e-4); // 0.34 + 0.05
        assert!(abs((wp.z - rh_pos.z) - 0.02) < 1e-4);
    }

    #[test]
    fn one_handed_aim_and_ragdoll_keep_the_gun_in_the_left_hand() {
        // jordan23's clip (0.2.11): shooting one-handed with the left arm down, and shooting from
        // the ground after a ragdoll, put the off-hand gun 28 cm left of the right gun, away from
        // the left hand. With the hands apart there is no two-handed hold: keep the grip.
        let rh_pos = Vec3::new(0.3, 0.6, 1.45); // right arm raised, aiming
        let rh_basis = [
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        let min_sep = min_aim_separation_for_group("Pistol");
        for l_hand in [Vec3::new(-0.25, 0.05, 0.85), Vec3::new(-0.1, 0.3, 0.2)] {
            let res = compute_akimbo_attach_pose(
                l_hand,
                ident_basis(),
                rh_pos,
                rh_basis,
                Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.09, 0.03, -0.01),
                [0, 0, 0],
                [0, 0, 0],
                Vec3::new(0.0, 0.0, 0.0),
                min_sep,
                min_sep,
                true,
            );
            assert!(res.is_none(), "left hand away from the right gun must keep the grip");
        }
        // Hysteresis: a grip just past the separation stays in the hold with the wider exit distance.
        let edge = Vec3::new(rh_pos.x - min_sep - 0.02, rh_pos.y, rh_pos.z);
        let args = |clasp: f32| {
            compute_akimbo_attach_pose(
                edge, ident_basis(), rh_pos, rh_basis, Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.0, 0.0, 0.0), [0, 0, 0], [0, 0, 0], Vec3::new(0.0, 0.0, 0.0),
                min_sep, clasp, true,
            )
        };
        assert!(args(min_sep).is_none());
        assert!(args(min_sep + CLASP_EXIT_EXTRA_M).is_some());
    }

    #[test]
    fn hand_frame_worked_back_from_the_attached_gun() {
        let hb = math::basis_of(Rotation { pitch: 0.3, roll: -1.2, yaw: 2.1 });
        let hp = Vec3::new(-2268.2, -5699.6, 4.46);
        let pose = (Vec3::new(0.082, 0.027, 0.051), Vec3::new(-1.117, -2.422, -2.421));
        let a = math::basis_of(Rotation { pitch: pose.1.x, roll: pose.1.y, yaw: pose.1.z });
        let gw = [apply_basis(hb, a[0]), apply_basis(hb, a[1]), apply_basis(hb, a[2])];
        let gp = hp + apply_basis(hb, pose.0);
        let (p, b) = hand_frame_from_gun(gp, gw, pose).unwrap();
        assert!((p - hp).length() < 1e-3);
        for i in 0..3 {
            assert!(b[i].dot(hb[i]) > 0.9999);
        }
    }

    #[test]
    fn rotation_delta_cosine() {
        let a = Vec3::new(0.1, -0.4, 1.2);
        assert!(abs(rot_delta_cos(a, a) - 1.0) < 1e-5);
        let b = Vec3::new(0.1, -0.4, 1.2 + 0.3);
        assert!(rot_delta_cos(a, b) < CLASP_REFIT_COS);
        let c = Vec3::new(0.1, -0.4, 1.2 + 0.1);
        assert!(rot_delta_cos(a, c) > CLASP_REFIT_COS);
    }

    #[test]
    fn wrap_deg_and_cycle_step_helpers() {
        assert_eq!(wrap_deg(195), -165);
        assert_eq!(wrap_deg(-180), 180);
        assert_eq!(wrap_deg(0), 0);
        assert_eq!(cycle_step(9, POS_X_STEPS_CM), 11);
        assert_eq!(cycle_step(999, POS_X_STEPS_CM), POS_X_STEPS_CM[0]);
    }
}
