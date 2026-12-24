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

mod arm_ik;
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
// their paired off-hand shot, minimum interval (ms) to suppress any async `last_fired_ms` echo
// produced by our own `SHOOT_SINGLE_BULLET_BETWEEN_COORDS` call, and alternating-fire delay (ms).
const ATTACK_GRACE_MS: u64 = 300;
const MIN_OFFHAND_INTERVAL_MS: u64 = 65;
const SELF_ECHO_WINDOW_MS: u64 = 150;
const ALTERNATING_DELAY_MS: u64 = 75;
const POST_SHOT_AIM_HOLD_MS: u64 = 1_200;
const PAD_TRIGGER_THRESHOLD: u8 = 38;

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
const ROW_LEFT_ARM_IK: usize = 2;
const ROW_FIRE_MODE: usize = 3;
const ROW_AIM_TRACKING: usize = 4;
const ROW_MIRROR: usize = 5;
const ROW_PICK_WEAPON: usize = 6;
const ROW_DAMAGE: usize = 7;
const ROW_ALIGN: usize = 8;
const ROW_GIVE_SECOND: usize = 9;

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

fn is_fire_control_active(g: &Game<'_>, in_vehicle: bool, now_ms: u64) -> bool {
    if control_active(g, controls::ATTACK)
        || control_active(g, CTRL_ATTACK2)
        || viper_rt::pad::read_game_pad(now_ms).right_trigger >= PAD_TRIGGER_THRESHOLD
    {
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

fn is_aim_control_active(g: &Game<'_>, now_ms: u64) -> bool {
    g.is_aiming()
        || control_active(g, controls::AIM)
        || viper_rt::pad::read_game_pad(now_ms).left_trigger >= PAD_TRIGGER_THRESHOLD
}

/// Decides whether a `last_fired_ms` change represents a real right-hand player shot (and not an
/// async echo from our own `SHOOT_SINGLE_BULLET_BETWEEN_COORDS` call).
///
/// Accepts the shot if the fire trigger is held / recently tapped, if the right-hand clip count
/// decreased (impossible for `SHOOT_SINGLE_BULLET_BETWEEN_COORDS`), or if enough time
/// (`SELF_ECHO_WINDOW_MS`) has passed since our last off-hand shot that no 1-frame echo can exist.
fn should_accept_fired_edge(
    fired_ms: u32,
    last_fired_ms: u32,
    now_ms: u64,
    last_offhand_shot_ms: u64,
    attack_held: bool,
    within_grace: bool,
    clip_decreased: bool,
) -> bool {
    if fired_ms == 0 || fired_ms == last_fired_ms {
        return false;
    }
    if last_offhand_shot_ms != 0
        && now_ms.saturating_sub(last_offhand_shot_ms) < MIN_OFFHAND_INTERVAL_MS
    {
        return false;
    }
    attack_held
        || within_grace
        || clip_decreased
        || last_offhand_shot_ms == 0
        || now_ms.saturating_sub(last_offhand_shot_ms) >= SELF_ECHO_WINDOW_MS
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

/// Extracts GTA VI `ATTACH_ENTITY_TO_ENTITY` (`rotationOrder = 2`, `ROT_ZXY` = `Rz * Rx * Ry`)
/// Euler angles `(pitch, roll, yaw)` in radians from a right-handed orthonormal column basis.
///
/// Orthonormalizes the basis first and handles `|pitch| ≈ 90°` gimbal lock cleanly (setting
/// `roll = 0` and absorbing the remaining spin into `yaw`), avoiding the noisy `atan2(-x.z, z.z)`
/// roll blow-up when the gun's side axis aligns with `BONE_L_HAND`'s Z axis.
fn rot_zxy_from_basis(axes: Mat3) -> Option<Vec3> {
    let x = normalize(axes[0])?;
    let z = normalize(axes[2] - x * axes[2].dot(x))?;
    let y = cross(z, x);
    if y.dot(axes[1]) < 0.9 {
        return None;
    }
    let v = if abs(y.x) + abs(y.y) > 1e-3 {
        let r = math::rotation_of([x, y, z]);
        Vec3::new(r.pitch, r.roll, r.yaw)
    } else {
        let pitch = if y.z >= 0.0 {
            core::f32::consts::FRAC_PI_2
        } else {
            -core::f32::consts::FRAC_PI_2
        };
        let yaw = math::heading_of(Vec3::new(-x.y, x.x, 0.0));
        Vec3::new(pitch, 0.0, yaw)
    };
    v.is_finite().then_some(v)
}

impl Grip {
    /// Whether two samples agree (2.5 cm, ~7 degrees): a sample read while the skeleton and the gun
    /// were from different frames doesn't, while minor breathing/walking sway still locks in fast.
    fn close_to(&self, o: &Grip) -> bool {
        (self.pos - o.pos).length() < 0.025 && (0..3).all(|i| self.axes[i].dot(o.axes[i]) > 0.992)
    }

    /// The attachment rotation for `ATTACH_ENTITY_TO_ENTITY`: (pitch, roll, yaw) in radians.
    fn rot_rad(&self) -> Option<Vec3> {
        rot_zxy_from_basis(self.axes)
    }
}

// How long after an attach the off-hand gun's matrix is read again (ms): the game applies a new
// attachment on its next frame.
const ATTACH_SETTLE_MS: u64 = 100;
// Consecutive ticks the left-hand grip must stay inside `clasp_enter_m` (or outside
// `clasp_exit_m`) before switching modes, so single-frame dive/blend spikes never flicker.
const CLASP_DEBOUNCE_TICKS: u8 = 2;

/// Coarse size class for separation and two-handed clasp thresholds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WeaponClass {
    Pistol,
    Smg,
    Rifle,
}

impl WeaponClass {
    /// Classifies a weapon by its catalog group, falling back to its measured local bounding-box
    /// length (`hi.x - lo.x`, metres) when the catalog reports `"Other"` or an unknown group.
    fn classify(group: &str, length_x: Option<f32>) -> Self {
        match group {
            "Pistol" | "Pistols" | "Handgun" | "Handguns" | "Revolver" | "Stun" | "Stun gun" => {
                Self::Pistol
            }
            "SMG" | "SMGs" | "Machine Pistol" | "Submachine Gun" => Self::Smg,
            "Rifle" | "Rifles" | "Assault Rifle" | "Shotgun" | "Shotguns" | "Sniper"
            | "Sniper Rifle" | "Machine gun" | "MG" | "Heavy" => Self::Rifle,
            _ => match length_x {
                Some(len) if len < 0.34 => Self::Pistol,
                Some(len) if len < 0.56 => Self::Smg,
                _ => Self::Rifle,
            },
        }
    }

    /// Target lateral separation (metres) between the right-hand and off-hand guns during a
    /// two-handed hold.
    fn min_aim_separation(self) -> f32 {
        match self {
            Self::Pistol => 0.28,
            Self::Smg => 0.30,
            Self::Rifle => 0.34,
        }
    }

    /// Maximum distance (metres) between the off-hand gun's normal left-hand grip and the
    /// right-hand gun that counts as entering GTA VI's two-handed hold. Kept strictly below
    /// `min_aim_separation` so normal walking, diving, and one-handed stances (~0.30-0.35 m apart)
    /// never falsely trigger a two-handed hold.
    fn clasp_enter_dist(self) -> f32 {
        match self {
            Self::Pistol => 0.20,
            Self::Smg => 0.23,
            Self::Rifle => 0.26,
        }
    }

    /// Exit distance (metres) for two-handed hold hysteresis (`clasp_enter_dist + 0.06 m`).
    fn clasp_exit_dist(self) -> f32 {
        self.clasp_enter_dist() + 0.06
    }
}

/// Distance (metres) between where the off-hand gun would sit in its normal left-hand grip and the
/// right-hand gun's position `rh_pos`.
fn clasp_grip_distance(
    l_hand_pos: Vec3,
    l_hand_basis: Mat3,
    base_local_pos: Vec3,
    rh_pos: Vec3,
) -> Option<f32> {
    let base_world_pos = l_hand_pos + apply_basis(l_hand_basis, base_local_pos);
    let d = (base_world_pos - rh_pos).length();
    d.is_finite().then_some(d)
}

/// Computes `(local_pos, local_rot_rad)` in the **right-hand weapon entity's own local frame**
/// (`+X` barrel forward, `+Y` shooter's left, `+Z` sights up) for a two-handed hold.
///
/// Attaching directly to the right-hand weapon entity with `rot = (0, 0, 0)` (+ optional user
/// fine-tune) guarantees the off-hand gun is 100% parallel to the right-hand gun on every frame
/// (including aiming up/down, recoil, strafing, and diving), with zero left-wrist twist, zero
/// gimbal lock, zero shoulder float, and zero periodic re-attach thrashing.
fn compute_right_gun_clasp_pose(
    min_sep: f32,
    user_delta_cm: [i32; 3],
    user_rot_deg: [i32; 3],
) -> (Vec3, Vec3) {
    let dx = user_delta_cm[0] as f32 * 0.01;
    let dy = user_delta_cm[1] as f32 * 0.01;
    let dz = user_delta_cm[2] as f32 * 0.01;
    let sep = (min_sep + dy).max(0.18);
    let local_pos = Vec3::new(dx, sep, dz);
    let local_rot = Vec3::new(
        (user_rot_deg[0] as f32).to_radians(),
        (user_rot_deg[1] as f32).to_radians(),
        (user_rot_deg[2] as f32).to_radians(),
    );
    (local_pos, local_rot)
}

/// Fallback two-handed clasp pose in **`BONE_R_HAND`** local space (on the player ped), used if
/// GTA VI ever refuses attaching a weapon object directly to the right-hand weapon entity.
///
/// Because the right-hand gun is itself rigidly attached to `BONE_R_HAND`, this pose is also
/// constant for the entire hold (zero wrist twist, zero refits, strictly parallel to `rh_basis`).
fn compute_right_hand_clasp_pose(
    r_hand_pos: Vec3,
    r_hand_basis: Mat3,
    rh_pos: Vec3,
    rh_basis: Mat3,
    min_sep: f32,
    user_delta_cm: [i32; 3],
    user_rot_deg: [i32; 3],
) -> Option<(Vec3, Vec3)> {
    let (rg_pos, _) = compute_right_gun_clasp_pose(min_sep, user_delta_cm, user_rot_deg);
    let desired_world_pos = rh_pos + apply_basis(rh_basis, rg_pos);
    let local_pos = mat_t_vec(&r_hand_basis, desired_world_pos - r_hand_pos);
    if !local_pos.is_finite() {
        return None;
    }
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
    let local_rot = rot_zxy_from_basis([
        mat_t_vec(&r_hand_basis, target_world_axes[0]),
        mat_t_vec(&r_hand_basis, target_world_axes[1]),
        mat_t_vec(&r_hand_basis, target_world_axes[2]),
    ])?;
    Some((local_pos, local_rot))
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

/// Parent entity used while GTA VI's two-handed hold brings the left hand onto the right-hand gun.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClaspParent {
    /// Attached directly to the right-hand weapon entity (`bone_idx = 0`, `rot = (0, 0, 0)`).
    RightGun(usize),
    /// Fallback: attached to `BONE_R_HAND` on the player ped (rigidly locked to the right-hand gun).
    RightHand(i32),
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
    /// Present while the left hand clasps the right-hand gun: the off-hand gun is rigidly attached
    /// to the right-hand weapon entity (or `BONE_R_HAND` fallback) instead of `BONE_L_HAND`.
    clasp_parent: Option<ClaspParent>,
    /// The pose `(pos, rot_rad)` it is attached with now, and when it was attached (ms).
    attached: (Vec3, Vec3),
    attached_ms: u64,
    /// Consecutive ticks asking to enter or exit `clasp_pose` (debounces 1-frame spikes).
    clasp_pending_ticks: u8,
    /// The barrel tip's distance along the gun's +X (its bounding box), when it is sane.
    muzzle: Option<f32>,
    /// Full local X length (`hi.x - lo.x`, metres) from the gun's bounding box, for size classing.
    length_x: Option<f32>,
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
    left_arm_ik: bool,
    alternating_fire: bool,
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
    last_clip: Option<u32>,
    last_offhand_shot_ms: u64,
    last_attack_input_ms: u64,
    last_aim_or_shot_ms: u64,
    pending_offhand_shot_ms: Option<u64>,
    primed: bool,
    arm_ik: arm_ik::LeftArmIk,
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
            left_arm_ik: true,
            alternating_fire: true,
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
            last_clip: None,
            last_offhand_shot_ms: 0,
            last_attack_input_ms: 0,
            last_aim_or_shot_ms: 0,
            pending_offhand_shot_ms: None,
            primed: false,
            arm_ik: arm_ik::LeftArmIk::new(),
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
        self.pending_offhand_shot_ms = None;
        self.arm_ik.reset();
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
                let wclass = WeaponClass::classify(self.weapon_group(active_weapon), prop.length_x);
                let min_sep = wclass.min_aim_separation();

                // When Left-Arm Akimbo IK is active, the player's actual left arm & hand hold and
                // aim the off-hand gun directly on `BONE_L_HAND` — never detach it onto `rh_obj`
                // floating in mid-air. Only use the legacy right-gun clasp fallback when IK is off.
                if !self.left_arm_ik {
                    let clasp_dist = if prop.clasp_parent.is_some() {
                        wclass.clasp_exit_dist()
                    } else {
                        wclass.clasp_enter_dist()
                    };
                    // SAFETY: `rh_obj` is a live CObject from `hand_object_info` (checked against the object pool).
                    let (rh_pos, rh_basis) = unsafe { (engine::position(rh_obj), engine::basis(rh_obj)) };
                    if !rh_pos.is_finite() {
                        return;
                    }
                    let hand = if prop.clasp_parent.is_none() {
                        hand_frame_from_attached(prop.ptr, prop.attached)
                            .or_else(|| bone_world_frame(me, g_layout::native_mesh::BONE_L_HAND))
                    } else {
                        bone_world_frame(me, g_layout::native_mesh::BONE_L_HAND)
                    };
                    let Some(hand) = hand else {
                        return;
                    };
                    let Some(raw_dist) = clasp_grip_distance(hand.0, hand.1, pos, rh_pos) else {
                        return;
                    };

                    if raw_dist < clasp_dist {
                        if prop.clasp_parent.is_none() {
                            prop.clasp_pending_ticks = prop.clasp_pending_ticks.saturating_add(1);
                            if prop.clasp_pending_ticks < CLASP_DEBOUNCE_TICKS {
                                self.offhand_prop = Some(prop);
                                return;
                            }
                        }
                        prop.clasp_pending_ticks = 0;
                        let needs_attach = match prop.clasp_parent {
                            None => true,
                            Some(ClaspParent::RightGun(old_rh)) => {
                                old_rh != rh_obj || self.reattach_needed
                            }
                            Some(ClaspParent::RightHand(_)) => self.reattach_needed,
                        };
                        if needs_attach {
                            if let Ok(ped_h) = ped_ent.handle() {
                                if let Some((parent, pose)) = self.attach_clasp(
                                    me,
                                    prop.handle,
                                    prop.ptr,
                                    ped_h,
                                    rh_obj,
                                    rh_pos,
                                    rh_basis,
                                    min_sep,
                                    user_delta,
                                ) {
                                    self.reattach_needed = false;
                                    prop.clasp_parent = Some(parent);
                                    prop.attached = pose;
                                    prop.attached_ms = now;
                                    self.offhand_prop = Some(prop);
                                    // SAFETY: live objects (prop is alive, rh_obj came from equip component).
                                    let guns = unsafe {
                                        (engine::position(prop.ptr) - engine::position(rh_obj)).length()
                                    };
                                    viper::log!(
                                        "dual-wield: two-handed hold ({wclass:?}, {parent:?}): attached at pos=({:.3},{:.3},{:.3}) rot=({:.1},{:.1},{:.1}) deg (grip_dist={:.3} m, guns={:.3} m)",
                                        pose.0.x, pose.0.y, pose.0.z,
                                        pose.1.x.to_degrees(), pose.1.y.to_degrees(), pose.1.z.to_degrees(),
                                        raw_dist, guns
                                    );
                                }
                            }
                        } else {
                            self.offhand_prop = Some(prop);
                        }
                        return;
                    }
                    if prop.clasp_parent.is_some() {
                        prop.clasp_pending_ticks = prop.clasp_pending_ticks.saturating_add(1);
                        if prop.clasp_pending_ticks < CLASP_DEBOUNCE_TICKS {
                            self.offhand_prop = Some(prop);
                            return;
                        }
                        prop.clasp_pending_ticks = 0;
                        prop.clasp_parent = None;
                        self.reattach_needed = true;
                        self.offhand_prop = Some(prop);
                    } else if prop.clasp_pending_ticks != 0 {
                        prop.clasp_pending_ticks = 0;
                        self.offhand_prop = Some(prop);
                    }
                } else if prop.clasp_parent.is_some() {
                    // User just re-enabled Left-Arm IK while in clasp: return gun to BONE_L_HAND.
                    prop.clasp_parent = None;
                    prop.clasp_pending_ticks = 0;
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
                        self.arm_ik.reset_alignment_correction();
                        self.offhand_prop = Some(prop);
                        viper::log!(
                            "dual-wield: re-attached off-hand gun (measured grip={measured}) pos=({:.3},{:.3},{:.3}) rot=({:.1},{:.1},{:.1}) deg",
                            pos.x, pos.y, pos.z, rot.x.to_degrees(), rot.y.to_degrees(), rot.z.to_degrees()
                        );
                    }
                }

                // Drive live left-arm 2-bone IK + 15-bone mirrored finger grip directly on crSkeleton.
                if self.left_arm_ik {
                    let cam = g.gameplay_camera();
                    let [_cam_right, cam_fwd, _cam_up] = math::basis_of(cam.rotation);
                    let aim_target = cam.position + cam_fwd * 60.0;
                    let aiming_now = is_aim_control_active(g, now);
                    if aiming_now {
                        self.last_aim_or_shot_ms = now;
                    }
                    let want_aim = aiming_now
                        || (self.last_aim_or_shot_ms != 0
                            && now.saturating_sub(self.last_aim_or_shot_ms) <= POST_SHOT_AIM_HOLD_MS);
                    // SAFETY: `rh_obj` and `prop.ptr` are live CObjects verified against the object pool.
                    let rh_basis = unsafe { engine::basis(rh_obj) };
                    let prop_basis = unsafe { engine::basis(prop.ptr) };
                    let target_gun_world = arm_ik::select_aim_gun_basis(cam_fwd, Some(rh_basis));
                    let prop_settled = now.saturating_sub(prop.attached_ms) >= ATTACH_SETTLE_MS;
                    self.arm_ik.update(
                        me,
                        now,
                        want_aim,
                        aim_target,
                        target_gun_world,
                        prop_settled.then_some(prop_basis),
                        prop.attached.1,
                        min_sep,
                    );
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

    /// Attaches the off-hand gun rigidly beside the right-hand gun during a two-handed hold.
    ///
    /// First attaches directly to `rh_obj` (`bone_idx = 0`, `rot = (0, 0, 0)` + user fine-tune)
    /// and verifies synchronously that the engine moved the off-hand gun to the expected parallel
    /// spot. If GTA VI refuses attaching a weapon object to another attached weapon object, falls
    /// back seamlessly to `BONE_R_HAND` on `ped_h` (which is also rigidly locked to `rh_obj`).
    #[allow(clippy::too_many_arguments)]
    fn attach_clasp(
        &mut self,
        me: &Ped<'_>,
        prop_handle: Handle,
        prop_ptr: usize,
        ped_h: Handle,
        rh_obj: usize,
        rh_pos: Vec3,
        rh_basis: Mat3,
        min_sep: f32,
        user_delta: [i32; 3],
    ) -> Option<(ClaspParent, (Vec3, Vec3))> {
        let (rg_pos, rg_rot) = compute_right_gun_clasp_pose(min_sep, user_delta, self.rot_deg);
        let expected_wp = rh_pos + apply_basis(rh_basis, rg_pos);
        // SAFETY: `rh_obj` is a live CObject verified against the object pool.
        let rh_h = Handle(unsafe { engine::script_handle(rh_obj) });
        if !rh_h.is_none()
            && self
                .natives
                .attach_to_bone(prop_handle, rh_h, 0, rg_pos, rg_rot)
        {
            // SAFETY: `prop_ptr` is a live object in the object pool.
            let after_pos = unsafe { engine::position(prop_ptr) };
            if after_pos.is_finite() && (after_pos - expected_wp).length() < 0.08 {
                return Some((ClaspParent::RightGun(rh_obj), (rg_pos, rg_rot)));
            }
        }
        // Fallback: attach to BONE_R_HAND on the ped (same rigid frame as `rh_obj`).
        let r_bone_idx = skeleton_bone_index(ped_skeleton(me), BONE_R_HAND)?;
        let (r_pos, r_basis) = bone_world_frame(me, BONE_R_HAND)?;
        let (rh_local_pos, rh_local_rot) = compute_right_hand_clasp_pose(
            r_pos,
            r_basis,
            rh_pos,
            rh_basis,
            min_sep,
            user_delta,
            self.rot_deg,
        )?;
        if self
            .natives
            .attach_to_bone(prop_handle, ped_h, r_bone_idx, rh_local_pos, rh_local_rot)
        {
            return Some((ClaspParent::RightHand(r_bone_idx), (rh_local_pos, rh_local_rot)));
        }
        None
    }

    /// Attaches a weapon object the game just made to the left hand (or directly beside the
    /// right-hand gun if the player is already in a two-handed hold).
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

        let bounds = self.natives.local_bounds(obj_h);
        let muzzle = bounds.map(|(_, hi)| hi.x).filter(|x| (0.05..1.6).contains(x));
        let length_x = bounds
            .map(|(lo, hi)| hi.x - lo.x)
            .filter(|x| (0.08..2.0).contains(x));

        let (base_pos, base_rot, measured) = self.grip_pose(active_weapon, held_model);
        let user_delta = [
            self.pos_cm[0] - DEFAULT_POS_CM[0],
            self.pos_cm[1] - DEFAULT_POS_CM[1],
            self.pos_cm[2] - DEFAULT_POS_CM[2],
        ];
        let wclass = WeaponClass::classify(self.weapon_group(active_weapon), length_x);
        let min_sep = wclass.min_aim_separation();

        self.natives.set_entity_collision(obj_h, false);
        // SAFETY: `rh_obj` is a live CObject from `hand_object_info`.
        let (rh_pos, rh_basis) = unsafe { (engine::position(rh_obj), engine::basis(rh_obj)) };
        let in_clasp = !self.left_arm_ik
            && rh_pos.is_finite()
            && bone_world_frame(me, g_layout::native_mesh::BONE_L_HAND)
                .and_then(|(hp, hb)| clasp_grip_distance(hp, hb, base_pos, rh_pos))
                .is_some_and(|d| d < wclass.clasp_enter_dist());

        let (clasp_parent, attached) = if in_clasp {
            if let Some((parent, pose)) = self.attach_clasp(
                me, obj_h, obj, ped_h, rh_obj, rh_pos, rh_basis, min_sep, user_delta,
            ) {
                (Some(parent), pose)
            } else if self
                .natives
                .attach_to_bone(obj_h, ped_h, bone_idx, base_pos, base_rot)
            {
                (None, (base_pos, base_rot))
            } else {
                delete_weapon_object(obj, "attach unavailable");
                return;
            }
        } else if self
            .natives
            .attach_to_bone(obj_h, ped_h, bone_idx, base_pos, base_rot)
        {
            (None, (base_pos, base_rot))
        } else {
            delete_weapon_object(obj, "attach unavailable");
            return;
        };

        self.reattach_needed = false;
        self.offhand_prop = Some(OffhandProp {
            muzzle,
            length_x,
            ptr: obj,
            slot,
            handle: obj_h,
            key,
            ped_ptr: ped_ent.address(),
            ped_slot: ped_ent.slot(),
            bone_idx,
            grip_measured: measured,
            clasp_parent,
            attached,
            attached_ms: sys::now_ms(),
            clasp_pending_ticks: 0,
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

    fn fire_offhand_shot(
        &mut self,
        g: &Game<'_>,
        me: &Ped<'_>,
        in_veh: &Option<viper::Vehicle<'_>>,
        held: Weapon,
        now: u64,
        attack_held: bool,
    ) {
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
                        .filter(|d| d.dot(cam_fwd) > 0.35)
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
        } else if let Some(hand_pos) = left_hand_world_pos(me) {
            hand_pos + cam_fwd * muzzle_len
        } else {
            pos - cam_right * 0.38 + cam_fwd * 0.65 + Vec3::new(0.0, 0.0, 0.45)
        };
        let target = cam.position + cam_fwd * 100.0;

        if self
            .natives
            .shoot_bullet(muzzle, target, self.damage(), weapon.hash(), owner, ignore)
        {
            self.last_offhand_shot_ms = now;
            self.last_aim_or_shot_ms = now;
            self.arm_ik.trigger_recoil(now);
            self.play_muzzle_flash(g, weapon, muzzle_len);
            if self.shots <= 5 {
                viper::log!(
                    "dual-wield: fired off-hand shot {} (mode={} weapon={:#x} muzzle=({:.2},{:.2},{:.2}))",
                    self.shots,
                    if self.alternating_fire { "alternating" } else { "simultaneous" },
                    weapon.hash(),
                    muzzle.x,
                    muzzle.y,
                    muzzle.z,
                );
            }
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

    fn tick(&mut self, g: &Game<'_>) {
        let Ok(me) = g.player() else {
            self.primed = false;
            self.last_clip = None;
            self.last_attack_input_ms = 0;
            self.pending_offhand_shot_ms = None;
            self.despawn_prop("no_player");
            return;
        };

        self.natives.ensure();

        let now = sys::now_ms();
        let in_veh = me.vehicle().ok().flatten();
        let attack_held = is_fire_control_active(g, in_veh.is_some(), now);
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

        let cur_clip = me.clip_in_hand().ok();
        let clip_decreased = match (self.last_clip, cur_clip) {
            (Some(prev), Some(cur)) => cur < prev,
            _ => false,
        };
        self.last_clip = cur_clip;

        // Helper closure check: player must be alive, enabled, not in menu/cutscene, holding a gun.
        let can_fire = self.enabled
            && !self.menu_open
            && !g.cutscene_active()
            && me.death_state().ok() == Some(DeathState::Alive);

        let held_firearm = if can_fire {
            me.weapon_in_hand().ok().flatten().and_then(|held| {
                self.ensure_catalog(g);
                if !self.is_dual_wieldable_firearm(held) {
                    return None;
                }
                if in_veh.is_none()
                    && self.natives.equip_comp_fn != 0
                    && hand_object_info(self.natives.equip_comp_fn, me.entity().address()).is_none()
                {
                    return None;
                }
                Some(held)
            })
        } else {
            None
        };

        // Drain any scheduled alternating off-hand shot whose delay has elapsed.
        if let Some(due_ms) = self.pending_offhand_shot_ms {
            if let Some(held) = held_firearm {
                if now >= due_ms {
                    self.pending_offhand_shot_ms = None;
                    self.fire_offhand_shot(g, &me, &in_veh, held, now, attack_held);
                }
            } else {
                self.pending_offhand_shot_ms = None;
            }
        }

        let fired_ms = me.last_fired_ms().unwrap_or(0);
        if !self.primed {
            self.last_fired_ms = fired_ms;
            self.primed = true;
            return;
        }

        let within_grace = self.last_attack_input_ms != 0
            && now.saturating_sub(self.last_attack_input_ms) <= ATTACK_GRACE_MS;

        let accepted = should_accept_fired_edge(
            fired_ms,
            self.last_fired_ms,
            now,
            self.last_offhand_shot_ms,
            attack_held,
            within_grace,
            clip_decreased,
        );
        if fired_ms != 0 && fired_ms != self.last_fired_ms {
            self.last_fired_ms = fired_ms;
        }
        if !accepted {
            return;
        }

        let Some(held) = held_firearm else {
            return;
        };
        self.last_aim_or_shot_ms = now;

        if self.alternating_fire {
            // If a previous alternating shot was still queued (rapid full-auto), fire it now
            // before scheduling the next paired shot so we never drop a round.
            if self.pending_offhand_shot_ms.is_some() {
                self.pending_offhand_shot_ms = None;
                self.fire_offhand_shot(g, &me, &in_veh, held, now, attack_held);
            }
            self.pending_offhand_shot_ms = Some(now + ALTERNATING_DELAY_MS);
        } else {
            self.fire_offhand_shot(g, &me, &in_veh, held, now, attack_held);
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

        let fire_mode_label = if st.alternating_fire {
            "Alternating (Double Trouble)"
        } else {
            "Simultaneous"
        };

        let rows = alloc::vec![
            Row::toggle("Dual Wield", st.enabled)
                .description("Hold and fire a second weapon in your left hand whenever you shoot"),
            Row::toggle("Show Off-Hand Gun", st.show_prop)
                .description("Visibly attach the second weapon model to your left hand"),
            Row::toggle("Left-Arm Akimbo IK", st.left_arm_ik)
                .description("Pose your left arm & fingers to hold and aim the off-hand gun at your crosshair with recoil"),
            Row::action("Fire Mode")
                .detail(fire_mode_label)
                .description("Switch between crisp Alternating (right-left) and Simultaneous dual firing"),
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
                row: ROW_LEFT_ARM_IK,
                on,
            } => {
                {
                    let mut st = self.state.borrow_mut();
                    st.left_arm_ik = on;
                    st.arm_ik.reset();
                    st.reattach_needed = true;
                }
                let _ = g.store().set("dual_wield.left_arm_ik", on);
                let _ = g.notify(if on {
                    "Left-Arm Akimbo IK: ON"
                } else {
                    "Left-Arm Akimbo IK: OFF"
                });
            }
            Event::Selected {
                page: PAGE_MAIN,
                row: ROW_FIRE_MODE,
            } => {
                let alt = {
                    let mut st = self.state.borrow_mut();
                    st.alternating_fire = !st.alternating_fire;
                    st.pending_offhand_shot_ms = None;
                    st.alternating_fire
                };
                let _ = g.store().set("dual_wield.alternating_fire", alt);
                let refreshed = self.build_main(g);
                if let Some(p) = menu.page_mut() {
                    p.set_rows(refreshed.rows);
                }
                let _ = g.notify(if alt {
                    "Fire Mode: Alternating"
                } else {
                    "Fire Mode: Simultaneous"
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
            st.left_arm_ik = g.store().get_bool("dual_wield.left_arm_ik").unwrap_or(true);
            st.alternating_fire = g.store().get_bool("dual_wield.alternating_fire").unwrap_or(true);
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
        g.every(1, move |g| {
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
    fn right_gun_clasp_pose_is_pure_lateral_offset_and_zero_rotation() {
        let min_sep = WeaponClass::Pistol.min_aim_separation();
        let (pos, rot) = compute_right_gun_clasp_pose(min_sep, [0, 0, 0], [0, 0, 0]);
        assert!(abs(pos.x) < 1e-6);
        assert!(abs(pos.y - 0.28) < 1e-6);
        assert!(abs(pos.z) < 1e-6);
        assert_eq!(rot, Vec3::new(0.0, 0.0, 0.0));

        // When applied to a right-hand gun pointing North (+Y) with sights up (+Z),
        // local +Y is West (-X = shooter's LEFT).
        let rh_pos = Vec3::new(-2268.940, -5699.210, 5.110);
        let rh_basis = [
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        let world_pos = rh_pos + apply_basis(rh_basis, pos);
        assert!(abs((world_pos - rh_pos).length() - min_sep) < 1e-4);
        assert!(world_pos.x < rh_pos.x - 0.27);
        assert!(abs(world_pos.y - rh_pos.y) < 1e-4);
        assert!(abs(world_pos.z - rh_pos.z) < 1e-4);

        // User deltas (+3 cm forward, +5 cm lateral, +2 cm up) on a Rifle (0.34 m base)
        let (rpos, rrot) =
            compute_right_gun_clasp_pose(WeaponClass::Rifle.min_aim_separation(), [3, 5, 2], [0, 0, 15]);
        assert!(abs(rpos.x - 0.03) < 1e-5);
        assert!(abs(rpos.y - 0.39) < 1e-5);
        assert!(abs(rpos.z - 0.02) < 1e-5);
        assert!(abs(rrot.z - 15.0f32.to_radians()) < 1e-5);
    }

    #[test]
    fn right_hand_clasp_fallback_matches_right_gun_world_pose_and_is_parallel() {
        let r_hand_pos = Vec3::new(-2268.841, -5699.316, 5.015);
        let r_hand_basis = math::basis_of(Rotation {
            pitch: 0.4,
            roll: -1.1,
            yaw: 0.7,
        });
        let rh_pos = Vec3::new(-2268.940, -5699.210, 5.110);
        let rh_basis = [
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        let min_sep = WeaponClass::Pistol.min_aim_separation();

        let (local_pos, local_rot) = compute_right_hand_clasp_pose(
            r_hand_pos,
            r_hand_basis,
            rh_pos,
            rh_basis,
            min_sep,
            [0, 0, 0],
            [0, 0, 0],
        )
        .expect("right-hand clasp fallback must succeed");

        let world_pos = r_hand_pos + apply_basis(r_hand_basis, local_pos);
        assert!(abs((world_pos - rh_pos).length() - min_sep) < 1e-4);
        assert!(world_pos.x < rh_pos.x - 0.27);
        assert!(abs(world_pos.y - rh_pos.y) < 1e-4);
        assert!(abs(world_pos.z - rh_pos.z) < 1e-4);

        let local_basis = math::basis_of(Rotation {
            pitch: local_rot.x,
            roll: local_rot.y,
            yaw: local_rot.z,
        });
        assert!(apply_basis(r_hand_basis, local_basis[0]).dot(rh_basis[0]) > 0.9999);
        assert!(apply_basis(r_hand_basis, local_basis[1]).dot(rh_basis[1]) > 0.9999);
        assert!(apply_basis(r_hand_basis, local_basis[2]).dot(rh_basis[2]) > 0.9999);
    }

    #[test]
    fn clasp_grip_distance_hysteresis_separates_two_handed_hold_from_idle_and_walk() {
        let rh_pos = Vec3::new(0.0, 0.5, 1.2);
        let cls = WeaponClass::classify("Other", Some(0.222));
        assert_eq!(cls, WeaponClass::Pistol);

        // Two-handed aim (jordan23 beta.3 log: 0.014-0.035 m) -> enters hold
        let close = clasp_grip_distance(Vec3::new(-0.02, 0.5, 1.2), ident_basis(), Vec3::new(0.0, 0.0, 0.0), rh_pos).unwrap();
        assert!(close < cls.clasp_enter_dist());

        // Hysteresis band (0.23 m): does not enter, does not exit
        let mid = clasp_grip_distance(Vec3::new(-0.23, 0.5, 1.2), ident_basis(), Vec3::new(0.0, 0.0, 0.0), rh_pos).unwrap();
        assert!(mid >= cls.clasp_enter_dist());
        assert!(mid < cls.clasp_exit_dist());

        // Normal walking / idle / one-handed stance (0.31-0.52 m) -> stays in left hand
        for dist in [0.306f32, 0.322, 0.345, 0.52] {
            let d = clasp_grip_distance(Vec3::new(-dist, 0.5, 1.2), ident_basis(), Vec3::new(0.0, 0.0, 0.0), rh_pos).unwrap();
            assert!(d >= cls.clasp_exit_dist(), "{dist}m must not stay in clasp");
        }
    }

    #[test]
    fn weapon_class_uses_bounds_when_catalog_group_is_other() {
        // jordan23's pistol 0x362c337e had catalog group "Other" and bounds X [-0.065..0.157] (0.222 m).
        let cls = WeaponClass::classify("Other", Some(0.1572015 - (-0.06482206)));
        assert_eq!(cls, WeaponClass::Pistol);
        assert!(abs(cls.clasp_enter_dist() - 0.20) < 1e-5);
        assert!(abs(cls.clasp_exit_dist() - 0.26) < 1e-5);
        assert!(abs(cls.min_aim_separation() - 0.28) < 1e-5);

        assert_eq!(WeaponClass::classify("Other", Some(0.42)), WeaponClass::Smg);
        assert_eq!(WeaponClass::classify("Other", Some(0.75)), WeaponClass::Rifle);
        assert_eq!(WeaponClass::classify("Pistol", Some(0.80)), WeaponClass::Pistol);
    }

    #[test]
    fn rot_zxy_from_basis_round_trips_general_and_gimbal_lock() {
        // 1. General rotations + jordan23's exact measured grip
        let x = normalize(Vec3::new(0.96, 0.05, 0.29)).unwrap();
        let z0 = Vec3::new(0.05, 0.94, -0.33);
        let z = normalize(z0 - x * z0.dot(x)).unwrap();
        let y = cross(z, x);
        let rot = rot_zxy_from_basis([x, y, z]).unwrap();
        let back = math::basis_of(Rotation { pitch: rot.x, roll: rot.y, yaw: rot.z });
        assert!(back[0].dot(x) > 0.9999);
        assert!(back[1].dot(y) > 0.9999);
        assert!(back[2].dot(z) > 0.9999);

        // 2. Exact and slightly-perturbed gimbal lock (|pitch| == 90 deg, y along +-Z):
        // must reconstruct the exact basis without noisy roll blow-up.
        for &(sy, cy) in &[(0.0f32, 1.0f32), (1.0, 0.0), (-0.6, 0.8), (0.70710678, -0.70710678)] {
            for &sign in &[-1.0f32, 1.0f32] {
                let gx = normalize(Vec3::new(cy, sy, 1e-5)).unwrap();
                let gy = normalize(Vec3::new(0.0, 0.0, sign)).unwrap();
                let gz = normalize(cross(gx, gy)).unwrap();
                let gy = cross(gz, gx);
                let r = rot_zxy_from_basis([gx, gy, gz]).unwrap();
                let rb = math::basis_of(Rotation { pitch: r.x, roll: r.y, yaw: r.z });
                assert!(rb[0].dot(gx) > 0.9999, "gimbal lock x mismatch: {rb:?} vs {gx:?}");
                assert!(rb[1].dot(gy) > 0.9999, "gimbal lock y mismatch: {rb:?} vs {gy:?}");
                assert!(rb[2].dot(gz) > 0.9999, "gimbal lock z mismatch: {rb:?} vs {gz:?}");
            }
        }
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
    fn fired_edge_accepts_taps_and_clip_drops_while_blocking_self_echo() {
        // Initial shot with trigger tap missed between ticks (last_offhand_shot_ms == 0): MUST fire.
        assert!(should_accept_fired_edge(1000, 0, 5000, 0, false, false, false));

        // Unchanged or zero timestamp: never fires.
        assert!(!should_accept_fired_edge(0, 1000, 5000, 0, true, true, true));
        assert!(!should_accept_fired_edge(1000, 1000, 5000, 0, true, true, true));

        // Echo within MIN_OFFHAND_INTERVAL_MS (65 ms): blocked even if trigger is held.
        assert!(!should_accept_fired_edge(1040, 1000, 5040, 5000, true, true, false));

        // Echo between 65..150 ms with NO trigger and NO clip drop: blocked.
        assert!(!should_accept_fired_edge(1100, 1000, 5100, 5000, false, false, false));

        // Real rapid shot between 65..150 ms with trigger held OR clip drop: accepted.
        assert!(should_accept_fired_edge(1100, 1000, 5100, 5000, true, false, false));
        assert!(should_accept_fired_edge(1100, 1000, 5100, 5000, false, false, true));

        // Semi-auto tap after SELF_ECHO_WINDOW_MS (150 ms) even if button released between ticks: accepted.
        assert!(should_accept_fired_edge(1200, 1000, 5200, 5000, false, false, false));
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
