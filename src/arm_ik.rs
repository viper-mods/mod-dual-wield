//! Live left-arm 2-bone IK, crosshair aiming, recoil kick, and mirrored 15-bone finger grip
//! for GTA VI's RAGE9 `crSkeleton`.
//!
//! Operates directly on the player's `crSkeleton::m_Buffer` via [`SkeletonBufferView`]:
//! - **Finger grip (`SKEL_L_Finger00..42`)**: mirrors the right hand's live weapon grip across
//!   the ped's sagittal plane (`x -> -x` in object space) using the exact bind-pose delta
//!   conjugation `Q_L = mirror_x(Q_R * conj(Q_R_bind)) * Q_L_bind`, so the player's left fingers
//!   wrap around the off-hand gun's grip during idle, walking, aiming, and firing.
//! - **Left-arm akimbo IK (`SKEL_L_UpperArm -> SKEL_L_Forearm -> SKEL_L_Hand`)**: while aiming
//!   or firing, mirrors the right hand's shoulder-relative reach onto the left side (enforcing
//!   lateral separation), solves analytic 2-bone IK with a natural downward-outward elbow pole,
//!   rotates `SKEL_L_Hand` so the attached off-hand barrel (`+X`) points directly at the
//!   crosshair target, and adds a crisp decaying recoil kick on every off-hand shot.

use alloc::vec::Vec;

use viper::facial::{
    quat_mul, quat_normalize, quat_rotate_vec3, quat_slerp, SkeletonBufferView, TransformV,
};
use viper::native_mesh::{ped_skeleton, skeleton_bone_index};
use viper::{Ped, Vec3};
use viper_rt::layout::game as g_layout;
use viper_rt::math::{self, Rotation};

/// Verified GTA VI 32-bit JOAAT bone IDs for the left & right arm chains.
pub const BONE_L_UPPER_ARM: u32 = g_layout::native_mesh::BONE_L_UPPER_ARM;
pub const BONE_L_FOREARM: u32 = g_layout::native_mesh::BONE_L_FOREARM;
pub const BONE_L_HAND: u32 = g_layout::native_mesh::BONE_L_HAND;
pub const BONE_R_UPPER_ARM: u32 = g_layout::native_mesh::BONE_R_UPPER_ARM;
pub const BONE_R_HAND: u32 = g_layout::native_mesh::BONE_R_HAND;

/// Verified GTA VI 32-bit JOAAT finger bone pairs `(left, right)` in parent-before-child order
/// (thumb 00-02, index 10-12, middle 20-22, ring 30-32, pinky 40-42).
pub const FINGER_PAIRS: [(u32, u32); 15] = [
    (0xDCDE_B1D9, 0xD70D_3104), // Finger00 (thumb proximal)
    (0xCB05_8E27, 0xF3D5_6A94), // Finger01 (thumb middle)
    (0x369B_6551, 0xE197_4618), // Finger02 (thumb distal)
    (0x089A_8C20, 0x74A5_E8AF), // Finger10 (index proximal)
    (0x19E2_2EAB, 0x664F_4C02), // Finger11 (index middle)
    (0x0528_0537, 0x4850_9005), // Finger12 (index distal)
    (0x9869_AA6C, 0x2010_3C31), // Finger20 (middle proximal)
    (0x8EA4_96E2, 0xF60D_682C), // Finger21 (middle middle)
    (0x9643_261B, 0xC863_8CD9), // Finger22 (middle distal)
    (0x9807_2D43, 0xB5A0_6CFF), // Finger30 (ring proximal)
    (0x8663_89FC, 0xBFA6_810B), // Finger31 (ring middle)
    (0x4A58_11E6, 0xD21B_25F4), // Finger32 (ring distal)
    (0x3AB7_7135, 0xD2B3_2788), // Finger40 (pinky proximal)
    (0x297A_4EBB, 0xBD22_FC68), // Finger41 (pinky middle)
    (0xD69A_28FC, 0x8B55_18CD), // Finger42 (pinky distal)
];

/// Duration of the decaying left-arm recoil kick after an off-hand shot (ms).
pub const RECOIL_DURATION_MS: u64 = 115;
/// Peak recoil kick-up window (ms).
const RECOIL_ATTACK_MS: u64 = 20;
/// Peak off-hand muzzle flip on each shot (degrees), matched to GTA VI's right-hand pistol kick.
const RECOIL_PEAK_PITCH_DEG: f32 = 5.5;
/// Closed-loop alignment correction filter gain per frame.
const CORR_SLERP_ALPHA: f32 = 0.25;
/// Reject single-frame closed-loop error samples larger than 35 deg (`cos(17.5 deg)`).
const MAX_MEAS_HALF_COS: f32 = 0.9537;
/// Clamp steady-state closed-loop correction to at most 25 deg (`cos(12.5 deg)`, `sin(12.5 deg)`).
const MAX_CORR_HALF_COS: f32 = 0.9763;
const MAX_CORR_HALF_SIN: f32 = 0.2164;
/// Maximum elapsed time between consecutive ticks for closed-loop alignment sampling (ms).
const CORR_MAX_DT_MS: u64 = 60;

#[inline]
fn abs_f32(x: f32) -> f32 {
    if x < 0.0 { -x } else { x }
}

#[inline]
fn sqrt_f32(x: f32) -> f32 {
    if !x.is_finite() || x <= 0.0 {
        return 0.0;
    }
    let mut g = f32::from_bits((x.to_bits() >> 1) + 0x1fc0_0000);
    g = 0.5 * (g + x / g);
    g = 0.5 * (g + x / g);
    g = 0.5 * (g + x / g);
    g
}

#[inline]
fn cross(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(
        a.y * b.z - a.z * b.y,
        a.z * b.x - a.x * b.z,
        a.x * b.y - a.y * b.x,
    )
}

#[inline]
fn normalize(v: Vec3) -> Option<Vec3> {
    let len = v.length();
    (len.is_finite() && len > 1e-5).then(|| v * (1.0 / len))
}

#[inline]
fn v3(a: [f32; 3]) -> Vec3 {
    Vec3::new(a[0], a[1], a[2])
}

#[cfg(test)]
#[inline]
fn to_arr(v: Vec3) -> [f32; 3] {
    [v.x, v.y, v.z]
}

/// Conjugate (inverse for unit quaternions) of `[x, y, z, w]`.
#[inline]
pub fn quat_conj(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

/// Mirrors a ped-object-space delta quaternion across the sagittal plane (`x -> -x`).
///
/// Under reflection `M = diag(-1, 1, 1)`, a rotation around `(ux, uy, uz)` by `theta` maps to
/// a proper rotation around `(ux, -uy, -uz)` by `theta` (`M * R * M`), which in `[x, y, z, w]`
/// form is simply `[x, -y, -z, w]`.
#[inline]
pub fn quat_mirror_x(q: [f32; 4]) -> [f32; 4] {
    [q[0], -q[1], -q[2], q[3]]
}

/// Shortest-arc unit quaternion rotating unit vector `from` to unit vector `to`.
pub fn quat_from_two_vectors(from: Vec3, to: Vec3) -> [f32; 4] {
    let Some(f) = normalize(from) else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let Some(t) = normalize(to) else {
        return [0.0, 0.0, 0.0, 1.0];
    };
    let dot = f.dot(t);
    if dot > 0.99995 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    if dot < -0.99995 {
        // 180-degree rotation around any axis orthogonal to `f`.
        let orth = if abs_f32(f.x) < 0.9 {
            Vec3::new(1.0, 0.0, 0.0)
        } else {
            Vec3::new(0.0, 1.0, 0.0)
        };
        let axis = normalize(cross(f, orth)).unwrap_or(Vec3::new(0.0, 0.0, 1.0));
        return [axis.x, axis.y, axis.z, 0.0];
    }
    let c = cross(f, t);
    quat_normalize([c.x, c.y, c.z, 1.0 + dot])
}

/// Converts a right-handed orthonormal 3x3 column basis `[bx, by, bz]` into a unit quaternion
/// `[x, y, z, w]` using Shepperd's method (singularity-free for all rotations).
pub fn quat_from_basis(b: [Vec3; 3]) -> [f32; 4] {
    let (m00, m01, m02) = (b[0].x, b[1].x, b[2].x);
    let (m10, m11, m12) = (b[0].y, b[1].y, b[2].y);
    let (m20, m21, m22) = (b[0].z, b[1].z, b[2].z);
    let trace = m00 + m11 + m22;
    let q = if trace > 0.0 {
        let s = sqrt_f32(trace + 1.0) * 2.0;
        let inv = 1.0 / s.max(1e-6);
        [(m21 - m12) * inv, (m02 - m20) * inv, (m10 - m01) * inv, 0.25 * s]
    } else if m00 > m11 && m00 > m22 {
        let s = sqrt_f32(1.0 + m00 - m11 - m22) * 2.0;
        let inv = 1.0 / s.max(1e-6);
        [0.25 * s, (m01 + m10) * inv, (m02 + m20) * inv, (m21 - m12) * inv]
    } else if m11 > m22 {
        let s = sqrt_f32(1.0 + m11 - m00 - m22) * 2.0;
        let inv = 1.0 / s.max(1e-6);
        [(m01 + m10) * inv, 0.25 * s, (m12 + m21) * inv, (m02 - m20) * inv]
    } else {
        let s = sqrt_f32(1.0 + m22 - m00 - m11) * 2.0;
        let inv = 1.0 / s.max(1e-6);
        [(m02 + m20) * inv, (m12 + m21) * inv, 0.25 * s, (m10 - m01) * inv]
    };
    quat_normalize(q)
}

/// Evaluates the smooth left-arm recoil impulse envelope in `[0.0, 1.0]` at `elapsed_ms` since the
/// last off-hand shot. Fast kick-up over 25 ms, smooth quadratic decay over the remaining 125 ms.
pub fn recoil_envelope(elapsed_ms: u64) -> f32 {
    if elapsed_ms >= RECOIL_DURATION_MS {
        return 0.0;
    }
    if elapsed_ms < RECOIL_ATTACK_MS {
        elapsed_ms as f32 / RECOIL_ATTACK_MS as f32
    } else {
        let rem = (RECOIL_DURATION_MS - elapsed_ms) as f32
            / (RECOIL_DURATION_MS - RECOIL_ATTACK_MS) as f32;
        rem * rem
    }
}

/// Analytic 2-bone IK solver (law of cosines) in ped object space.
///
/// Given `shoulder`, `target_hand`, elbow pole preference `pole_dir`, upper-arm length `l1`,
/// and forearm length `l2`, returns `(elbow_pos, clamped_hand_pos)` satisfying
/// `||elbow - shoulder|| == l1` and `||hand - elbow|| == l2`.
pub fn solve_two_bone_ik(
    shoulder: Vec3,
    target_hand: Vec3,
    pole_dir: Vec3,
    l1: f32,
    l2: f32,
) -> Option<(Vec3, Vec3)> {
    if !l1.is_finite() || !l2.is_finite() || l1 < 0.05 || l2 < 0.05 {
        return None;
    }
    let to_target = target_hand - shoulder;
    let raw_dist = to_target.length();
    let dir = if raw_dist > 1e-4 {
        to_target * (1.0 / raw_dist)
    } else {
        Vec3::new(0.0, 1.0, 0.0)
    };

    let min_reach = abs_f32(l1 - l2) + 0.02;
    let max_reach = (l1 + l2 - 0.015).max(min_reach + 0.01);
    let dist = raw_dist.clamp(min_reach, max_reach);

    let cos_a = ((l1 * l1 + dist * dist - l2 * l2) / (2.0 * l1 * dist)).clamp(-1.0, 1.0);
    let sin_a = sqrt_f32((1.0 - cos_a * cos_a).max(0.0));

    let pole_perp = pole_dir - dir * pole_dir.dot(dir);
    let bend = normalize(pole_perp)
        .or_else(|| normalize(cross(dir, Vec3::new(0.0, 0.0, 1.0))))
        .or_else(|| normalize(cross(dir, Vec3::new(1.0, 0.0, 0.0))))?;

    let elbow = shoulder + dir * (l1 * cos_a) + bend * (l1 * sin_a);
    let hand = shoulder + dir * dist;
    (elbow.is_finite() && hand.is_finite()).then_some((elbow, hand))
}

/// Converts a unit quaternion to its 3x3 column basis `[bx, by, bz]`.
fn quat_to_basis(q: [f32; 4]) -> [Vec3; 3] {
    let q = quat_normalize(q);
    [
        v3(quat_rotate_vec3(q, [1.0, 0.0, 0.0])),
        v3(quat_rotate_vec3(q, [0.0, 1.0, 0.0])),
        v3(quat_rotate_vec3(q, [0.0, 0.0, 1.0])),
    ]
}

/// Applies a gun-local rotation quaternion `q` to world/object gun basis `g` (`G * R(q)`).
pub fn apply_gun_local_quat(g: [Vec3; 3], q: [f32; 4]) -> [Vec3; 3] {
    let c = quat_to_basis(q);
    let mul_col = |v: Vec3| g[0] * v.x + g[1] * v.y + g[2] * v.z;
    [mul_col(c[0]), mul_col(c[1]), mul_col(c[2])]
}

/// Clamps a unit quaternion's rotation angle to at most the half-angle `(max_half_cos, max_half_sin)`.
pub fn clamp_quat_angle(q: [f32; 4], max_half_cos: f32, max_half_sin: f32) -> [f32; 4] {
    let mut q = quat_normalize(q);
    if q[3] < 0.0 {
        q = [-q[0], -q[1], -q[2], -q[3]];
    }
    if q[3] >= max_half_cos {
        return q;
    }
    let v_len = sqrt_f32(q[0] * q[0] + q[1] * q[1] + q[2] * q[2]);
    if v_len <= 1e-6 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let scale = max_half_sin / v_len;
    quat_normalize([q[0] * scale, q[1] * scale, q[2] * scale, max_half_cos])
}

/// Computes the gun-local closed-loop alignment correction quaternion `M = G_actual^T * G_cmd`
/// that cancels systematic pitch/yaw/roll bias between the commanded gun basis `cmd_world` and
/// the game's actual drawn off-hand gun basis `actual_world`.
///
/// Returns `None` if either basis is degenerate or the measured angle exceeds the outlier gate.
pub fn measure_alignment_correction(
    actual_world: [Vec3; 3],
    cmd_world: [Vec3; 3],
) -> Option<[f32; 4]> {
    let ax = normalize(actual_world[0])?;
    let az = normalize(actual_world[2] - ax * actual_world[2].dot(ax))?;
    let ay = cross(az, ax);
    if ay.dot(actual_world[1]) < 0.9 {
        return None;
    }
    let col = |v: Vec3| Vec3::new(ax.dot(v), ay.dot(v), az.dot(v));
    let m0 = normalize(col(cmd_world[0]))?;
    let m2 = normalize(col(cmd_world[2]) - m0 * col(cmd_world[2]).dot(m0))?;
    let m1 = cross(m2, m0);
    if m1.dot(col(cmd_world[1])) < 0.9 {
        return None;
    }
    let mut q = quat_from_basis([m0, m1, m2]);
    if q[3] < 0.0 {
        q = [-q[0], -q[1], -q[2], -q[3]];
    }
    (q[3] >= MAX_MEAS_HALF_COS).then_some(q)
}

/// Builds the desired world-space off-hand gun basis `[fwd (+X), side (+Y), up (+Z)]`.
///
/// Whenever the right-hand gun (`rh_basis`) is aimed forward (`rx.dot(cam_fwd) > 0.75`) and
/// upright (`rz.z > 0.25`), matches the right-hand gun's exact barrel direction and sights-up
/// cant so both pistols stay strictly parallel to each other and the crosshair. Otherwise falls
/// back to `cam_fwd` with vertical world-up (zero parallax bias).
pub fn select_aim_gun_basis(
    cam_fwd: Vec3,
    rh_basis: Option<[Vec3; 3]>,
) -> Option<[Vec3; 3]> {
    let cam_n = normalize(cam_fwd)?;
    if let Some([rx, _ry, rz]) = rh_basis {
        if let (Some(fwd), Some(up_raw)) = (normalize(rx), normalize(rz)) {
            if fwd.dot(cam_n) > 0.75 && up_raw.z > 0.25 {
                if let Some(side) = normalize(cross(up_raw, fwd)) {
                    let up = normalize(cross(fwd, side))?;
                    return Some([fwd, side, up]);
                }
            }
        }
    }
    let up_ref = if abs_f32(cam_n.z) < 0.96 {
        Vec3::new(0.0, 0.0, 1.0)
    } else {
        Vec3::new(0.0, -1.0, 0.0)
    };
    let side = normalize(cross(up_ref, cam_n))?;
    let up = normalize(cross(cam_n, side))?;
    Some([cam_n, side, up])
}

/// Computes the desired object-space `SKEL_L_Hand` rotation quaternion so that an off-hand gun
/// attached with `grip_rot_rad` (`ROT_ZXY`, barrel along `+X`, sights along `+Z`) matches
/// `gun_basis_obj = [fwd (+X), side (+Y), up (+Z)]`, plus optional `recoil_pitch_rad` kick-up.
pub fn hand_aim_quat_from_gun_basis(
    gun_basis_obj: [Vec3; 3],
    grip_rot_rad: Vec3,
    recoil_pitch_rad: f32,
) -> Option<[f32; 4]> {
    let mut fwd = normalize(gun_basis_obj[0])?;
    let side = normalize(gun_basis_obj[1] - fwd * gun_basis_obj[1].dot(fwd))?;
    let mut up = normalize(cross(fwd, side))?;

    // Apply upward recoil pitch around the gun's side axis (+Y = shooter's left):
    // pitching nose UP rotates +X toward +Z.
    if abs_f32(recoil_pitch_rad) > 1e-4 {
        let rb = math::basis_of(Rotation {
            pitch: recoil_pitch_rad,
            roll: 0.0,
            yaw: 0.0,
        });
        let (c, s) = (rb[1].y, rb[1].z); // cos(p), sin(p)
        let new_fwd = normalize(fwd * c + up * s)?;
        let new_up = normalize(cross(new_fwd, side))?;
        fwd = new_fwd;
        up = new_up;
    }

    // Gun target basis G = [fwd (+X), side (+Y), up (+Z)].
    // Since G = H * A (where A = basis_of(grip_rot_rad)), H = G * A^T.
    let g = [fwd, side, up];
    let a = math::basis_of(Rotation {
        pitch: grip_rot_rad.x,
        roll: grip_rot_rad.y,
        yaw: grip_rot_rad.z,
    });
    let col = |j: usize| {
        let c = |v: Vec3| [v.x, v.y, v.z][j];
        g[0] * c(a[0]) + g[1] * c(a[1]) + g[2] * c(a[2])
    };
    let h_x = normalize(col(0))?;
    let h_z = normalize(col(2) - h_x * col(2).dot(h_x))?;
    let h_y = cross(h_z, h_x);
    Some(quat_from_basis([h_x, h_y, h_z]))
}

/// Computes the desired object-space `SKEL_L_Hand` rotation quaternion so that an off-hand gun
/// attached with `grip_rot_rad` (`ROT_ZXY`, barrel along `+X`, sights along `+Z`) points its
/// barrel along `aim_dir_obj` with sights upright (`+Z`), plus optional `recoil_pitch_rad` kick-up.
pub fn hand_aim_quat_obj(
    aim_dir_obj: Vec3,
    grip_rot_rad: Vec3,
    recoil_pitch_rad: f32,
) -> Option<[f32; 4]> {
    let fwd = normalize(aim_dir_obj)?;
    let up_ref = if abs_f32(fwd.z) < 0.96 {
        Vec3::new(0.0, 0.0, 1.0)
    } else {
        Vec3::new(0.0, -1.0, 0.0)
    };
    let side = normalize(cross(up_ref, fwd))?;
    let up = normalize(cross(fwd, side))?;
    hand_aim_quat_from_gun_basis([fwd, side, up], grip_rot_rad, recoil_pitch_rad)
}

/// Computes the mirrored left-hand target position in ped object space from the right arm's
/// current reach, enforcing at least `min_sep` lateral separation from `r_hand`.
pub fn mirrored_akimbo_hand_target(
    l_shoulder: Vec3,
    r_shoulder: Vec3,
    r_hand: Vec3,
    aim_dir_obj: Vec3,
    min_sep: f32,
    recoil_amount: f32,
) -> Vec3 {
    let r_reach = r_hand - r_shoulder;
    // Mirror X across the sagittal plane; keep forward reach (+Y) and height (+Z).
    let mut target = l_shoulder + Vec3::new(-r_reach.x, r_reach.y, r_reach.z);

    // Ensure the left hand is extended forward toward the aim direction if the right hand is
    // closer to the body (e.g. hipfire transition).
    if r_reach.y < 0.25 {
        target = l_shoulder + aim_dir_obj * 0.44 + Vec3::new(-0.04, 0.0, -0.02);
    }

    // Enforce minimum lateral separation from the right hand (`-X` is ped's left).
    let lateral_sep = r_hand.x - target.x;
    if lateral_sep < min_sep {
        target.x = r_hand.x - min_sep;
    }

    // Apply decaying recoil kickback along `-aim_dir` and slightly upward (`+Z`).
    if recoil_amount > 1e-4 {
        target = target - aim_dir_obj * (0.028 * recoil_amount)
            + Vec3::new(0.0, 0.0, 0.010 * recoil_amount);
    }
    target
}

/// Mirrors a right-side bone's live object-space rotation onto its symmetric left-side bone
/// using both bones' bind-pose object rotations.
#[inline]
pub fn mirror_bone_obj_rot(
    r_obj_rot: [f32; 4],
    r_bind_obj_rot: [f32; 4],
    l_bind_obj_rot: [f32; 4],
) -> [f32; 4] {
    let delta_r = quat_normalize(quat_mul(r_obj_rot, quat_conj(r_bind_obj_rot)));
    let delta_l = quat_mirror_x(delta_r);
    quat_normalize(quat_mul(delta_l, l_bind_obj_rot))
}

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

#[derive(Clone, Copy)]
struct FingerCacheEntry {
    l_idx: usize,
    r_idx: usize,
    l_bind_obj: [f32; 4],
    r_bind_obj: [f32; 4],
}

/// Cached bone indices and bind-pose object rotations for one `crSkeleton*`.
struct ArmBoneCache {
    skel: usize,
    l_upper: usize,
    l_forearm: usize,
    l_hand: usize,
    r_upper: usize,
    r_hand: usize,
    l_upper_bind_obj: [f32; 4],
    r_upper_bind_obj: [f32; 4],
    fingers: Vec<FingerCacheEntry>,
}

/// Stateful per-player left-arm IK & finger-grip controller.
pub struct LeftArmIk {
    cache: Option<ArmBoneCache>,
    aim_blend: f32,
    last_tick_ms: u64,
    recoil_start_ms: u64,
    /// Filtered gun-local closed-loop correction quaternion canceling any residual post-IK
    /// pitch/yaw/roll bias between the commanded and drawn off-hand weapon basis.
    aim_corr_q: [f32; 4],
    /// Commanded world-space gun basis from the previous steady aiming frame `(timestamp_ms, basis)`.
    last_cmd_world: Option<(u64, [Vec3; 3])>,
    logged_init: bool,
}

impl LeftArmIk {
    pub const fn new() -> Self {
        Self {
            cache: None,
            aim_blend: 0.0,
            last_tick_ms: 0,
            recoil_start_ms: 0,
            aim_corr_q: [0.0, 0.0, 0.0, 1.0],
            last_cmd_world: None,
            logged_init: false,
        }
    }

    /// Triggers a decaying recoil kick on the left arm & wrist.
    pub fn trigger_recoil(&mut self, now_ms: u64) {
        self.recoil_start_ms = now_ms.max(1);
    }

    /// Clears the learned closed-loop alignment correction (e.g. after re-attaching the gun).
    pub fn reset_alignment_correction(&mut self) {
        self.aim_corr_q = [0.0, 0.0, 0.0, 1.0];
        self.last_cmd_world = None;
    }

    /// Resets transient blend state (e.g. when dual wield is toggled off or player changes).
    pub fn reset(&mut self) {
        self.aim_blend = 0.0;
        self.last_tick_ms = 0;
        self.recoil_start_ms = 0;
        self.reset_alignment_correction();
    }

    fn ensure_cache(&mut self, skel: usize, view: &SkeletonBufferView) -> Option<&ArmBoneCache> {
        if self.cache.as_ref().is_some_and(|c| c.skel == skel) {
            return self.cache.as_ref();
        }
        let resolve = |id: u32| -> Option<usize> {
            let idx = skeleton_bone_index(skel, id)?;
            (idx >= 0).then_some(idx as usize)
        };
        let l_upper = resolve(BONE_L_UPPER_ARM)?;
        let l_forearm = resolve(BONE_L_FOREARM)?;
        let l_hand = resolve(BONE_L_HAND)?;
        let r_upper = resolve(BONE_R_UPPER_ARM)?;
        let r_hand = resolve(BONE_R_HAND)?;
        let l_upper_bind_obj = bind_object_rot(view, l_upper)?;
        let r_upper_bind_obj = bind_object_rot(view, r_upper)?;

        let mut fingers = Vec::with_capacity(FINGER_PAIRS.len());
        for &(l_id, r_id) in &FINGER_PAIRS {
            if let (Some(l_idx), Some(r_idx)) = (resolve(l_id), resolve(r_id)) {
                if let (Some(l_bind_obj), Some(r_bind_obj)) =
                    (bind_object_rot(view, l_idx), bind_object_rot(view, r_idx))
                {
                    fingers.push(FingerCacheEntry {
                        l_idx,
                        r_idx,
                        l_bind_obj,
                        r_bind_obj,
                    });
                }
            }
        }
        if !self.logged_init {
            self.logged_init = true;
            viper::log!(
                "dual-wield: left-arm IK ready (l_upper={l_upper} l_forearm={l_forearm} l_hand={l_hand} fingers={}/15)",
                fingers.len()
            );
        }
        self.cache = Some(ArmBoneCache {
            skel,
            l_upper,
            l_forearm,
            l_hand,
            r_upper,
            r_hand,
            l_upper_bind_obj,
            r_upper_bind_obj,
            fingers,
        });
        self.cache.as_ref()
    }

    /// Applies the mirrored 15-bone left-hand finger grip (always while holding an off-hand gun)
    /// and, when `want_aim` is true (or blending out), solves 2-bone left-arm IK aiming directly
    /// along `target_gun_world` (aligned to the right-hand weapon / crosshair) with closed-loop
    /// feedback from `actual_gun_world` and crisp recoil kickback.
    ///
    /// Returns `true` if the skeleton was posed this tick.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        me: &Ped<'_>,
        now_ms: u64,
        want_aim: bool,
        aim_target_world: Vec3,
        target_gun_world: Option<[Vec3; 3]>,
        actual_gun_world: Option<[Vec3; 3]>,
        grip_rot_rad: Vec3,
        min_sep: f32,
    ) -> bool {
        let skel = ped_skeleton(me);
        if skel < 0x10000 || skel >= 0x0000_8000_0000_0000 || (skel & 7) != 0 {
            return false;
        }
        // SAFETY: `skel` is a live `crSkeleton` returned by `ped_skeleton(me)`.
        let Some(mut view) = (unsafe { SkeletonBufferView::from_skeleton(skel) }) else {
            return false;
        };

        let dt_ms = if self.last_tick_ms == 0 {
            16
        } else {
            now_ms.saturating_sub(self.last_tick_ms).clamp(1, 100)
        };
        self.last_tick_ms = now_ms;

        // Smooth blend in (~100 ms) and out (~180 ms).
        let rate = if want_aim { 1.0 / 100.0 } else { -1.0 / 180.0 };
        self.aim_blend = (self.aim_blend + rate * dt_ms as f32).clamp(0.0, 1.0);

        let recoil = if self.recoil_start_ms != 0 {
            recoil_envelope(now_ms.saturating_sub(self.recoil_start_ms))
        } else {
            0.0
        };

        let Some(cache) = self.ensure_cache(skel, &view) else {
            return false;
        };
        let (l_upper, l_forearm, l_hand, r_upper, r_hand) = (
            cache.l_upper,
            cache.l_forearm,
            cache.l_hand,
            cache.r_upper,
            cache.r_hand,
        );
        let (l_upper_bind_obj, r_upper_bind_obj) = (cache.l_upper_bind_obj, cache.r_upper_bind_obj);
        let fingers: Vec<FingerCacheEntry> = cache.fingers.clone();

        let blend = self.aim_blend;

        // Closed-loop alignment update: compare the game's actual drawn off-hand gun basis
        // against the steady basis we commanded on the previous frame to cancel any residual
        // post-IK pitch/yaw/roll bias.
        if blend >= 0.99 && recoil < 0.01 {
            if let (Some((prev_ms, last_cmd)), Some(actual)) =
                (self.last_cmd_world, actual_gun_world)
            {
                if now_ms.saturating_sub(prev_ms) <= CORR_MAX_DT_MS {
                    if let Some(q_meas) = measure_alignment_correction(actual, last_cmd) {
                        let filtered = quat_slerp(self.aim_corr_q, q_meas, CORR_SLERP_ALPHA);
                        self.aim_corr_q =
                            clamp_quat_angle(filtered, MAX_CORR_HALF_COS, MAX_CORR_HALF_SIN);
                    }
                }
            }
        } else {
            self.last_cmd_world = None;
        }

        // 1. Left-arm 2-bone IK + crosshair wrist aiming (when aiming, shooting, or blending out).
        if blend > 0.01 {
            if let (Ok(ped_pos), Ok([ped_right, ped_fwd, ped_up])) = (me.position(), me.basis()) {
                let world_to_obj = |w: Vec3| -> Vec3 {
                    let d = w - ped_pos;
                    Vec3::new(d.dot(ped_right), d.dot(ped_fwd), d.dot(ped_up))
                };
                let dir_world_to_obj = |v: Vec3| -> Vec3 {
                    Vec3::new(v.dot(ped_right), v.dot(ped_fwd), v.dot(ped_up))
                };
                let aim_target_obj = world_to_obj(aim_target_world);

                let (Some(lu_slot), Some(lf_slot), Some(lh_slot), Some(ru_slot), Some(rh_slot)) = (
                    view.bone_to_slot(l_upper),
                    view.bone_to_slot(l_forearm),
                    view.bone_to_slot(l_hand),
                    view.bone_to_slot(r_upper),
                    view.bone_to_slot(r_hand),
                ) else {
                    return false;
                };

                if let (
                    Some(lu_obj),
                    Some(lf_obj),
                    Some(lh_obj),
                    Some(ru_obj),
                    Some(rh_obj),
                ) = (
                    view.read_object(lu_slot),
                    view.read_object(lf_slot),
                    view.read_object(lh_slot),
                    view.read_object(ru_slot),
                    view.read_object(rh_slot),
                ) {
                    let l_shoulder = Vec3::new(lu_obj.trans[0], lu_obj.trans[1], lu_obj.trans[2]);
                    let l_elbow = Vec3::new(lf_obj.trans[0], lf_obj.trans[1], lf_obj.trans[2]);
                    let l_hand_pos = Vec3::new(lh_obj.trans[0], lh_obj.trans[1], lh_obj.trans[2]);
                    let r_shoulder = Vec3::new(ru_obj.trans[0], ru_obj.trans[1], ru_obj.trans[2]);
                    let r_hand_pos = Vec3::new(rh_obj.trans[0], rh_obj.trans[1], rh_obj.trans[2]);

                    let l1 = (l_elbow - l_shoulder).length();
                    let l2 = (l_hand_pos - l_elbow).length();

                    let rough_aim = normalize(aim_target_obj - l_shoulder)
                        .unwrap_or(Vec3::new(0.0, 1.0, 0.0));
                    let target_hand = mirrored_akimbo_hand_target(
                        l_shoulder,
                        r_shoulder,
                        r_hand_pos,
                        rough_aim,
                        min_sep,
                        recoil,
                    );
                    // Natural downward + slightly outward-left elbow pole in ped object space.
                    let pole_dir = Vec3::new(-0.55, -0.15, -0.82);

                    if let Some((des_elbow, des_hand)) =
                        solve_two_bone_ik(l_shoulder, target_hand, pole_dir, l1, l2)
                    {
                        // 1a. Pose SKEL_L_UpperArm: start from mirrored right upper-arm roll, then
                        // swing to point exactly from l_shoulder -> des_elbow.
                        if let Some(lu_parent_rot) = parent_obj_rot(&view, l_upper) {
                            let base_u_rot = mirror_bone_obj_rot(
                                ru_obj.rot,
                                r_upper_bind_obj,
                                l_upper_bind_obj,
                            );
                            // Determine which direction the base upper arm points the forearm offset.
                            if let Some(lf_local) = view.read_local(lf_slot) {
                                let base_u_dir = v3(quat_rotate_vec3(
                                    base_u_rot,
                                    [lf_local.trans[0], lf_local.trans[1], lf_local.trans[2]],
                                ));
                                let des_u_dir = des_elbow - l_shoulder;
                                let swing = quat_from_two_vectors(base_u_dir, des_u_dir);
                                let target_u_obj = quat_normalize(quat_mul(swing, base_u_rot));
                                let final_u_obj = quat_slerp(lu_obj.rot, target_u_obj, blend);

                                if let Some(mut lu_local) = view.read_local(lu_slot) {
                                    lu_local.rot = quat_normalize(quat_mul(
                                        quat_conj(lu_parent_rot),
                                        final_u_obj,
                                    ));
                                    view.write_local(lu_slot, lu_local);
                                    view.propagate_bone(l_upper);
                                    view.propagate_bone(l_forearm);
                                    view.propagate_bone(l_hand);
                                }
                            }
                        }

                        // 1b. Pose SKEL_L_Forearm: swing from updated elbow -> hand onto elbow -> des_hand.
                        if let (Some(lu_after), Some(lf_after), Some(lh_after)) = (
                            view.read_object(lu_slot),
                            view.read_object(lf_slot),
                            view.read_object(lh_slot),
                        ) {
                            let cur_elbow =
                                Vec3::new(lf_after.trans[0], lf_after.trans[1], lf_after.trans[2]);
                            let cur_hand =
                                Vec3::new(lh_after.trans[0], lh_after.trans[1], lh_after.trans[2]);
                            let swing_f =
                                quat_from_two_vectors(cur_hand - cur_elbow, des_hand - cur_elbow);
                            let target_f_obj = quat_normalize(quat_mul(swing_f, lf_after.rot));
                            let final_f_obj = quat_slerp(lf_after.rot, target_f_obj, blend);

                            if let Some(mut lf_local) = view.read_local(lf_slot) {
                                lf_local.rot = quat_normalize(quat_mul(
                                    quat_conj(lu_after.rot),
                                    final_f_obj,
                                ));
                                view.write_local(lf_slot, lf_local);
                                view.propagate_bone(l_forearm);
                                view.propagate_bone(l_hand);
                            }
                        }

                        // 1c. Pose SKEL_L_Hand: align off-hand gun barrel (+X) and sights (+Z)
                        // with the right-hand weapon / crosshair, applying closed-loop alignment
                        // compensation and subtle shot recoil.
                        if let (Some(lf_after), Some(lh_after)) =
                            (view.read_object(lf_slot), view.read_object(lh_slot))
                        {
                            let cur_hand =
                                Vec3::new(lh_after.trans[0], lh_after.trans[1], lh_after.trans[2]);
                            let recoil_pitch_rad = recoil * RECOIL_PEAK_PITCH_DEG.to_radians();
                            let target_h_obj = if let Some(tgt_world) = target_gun_world {
                                let cmd_world = apply_gun_local_quat(tgt_world, self.aim_corr_q);
                                if blend >= 0.99 && recoil < 0.01 {
                                    self.last_cmd_world = Some((now_ms, cmd_world));
                                } else {
                                    self.last_cmd_world = None;
                                }
                                let cmd_obj = [
                                    dir_world_to_obj(cmd_world[0]),
                                    dir_world_to_obj(cmd_world[1]),
                                    dir_world_to_obj(cmd_world[2]),
                                ];
                                hand_aim_quat_from_gun_basis(cmd_obj, grip_rot_rad, recoil_pitch_rad)
                            } else {
                                self.last_cmd_world = None;
                                let aim_dir = aim_target_obj - cur_hand;
                                hand_aim_quat_obj(aim_dir, grip_rot_rad, recoil_pitch_rad)
                            };
                            if let Some(target_h_obj) = target_h_obj {
                                let final_h_obj = quat_slerp(lh_after.rot, target_h_obj, blend);
                                let hand_parent_rot =
                                    parent_obj_rot(&view, l_hand).unwrap_or(lf_after.rot);
                                if let Some(mut lh_local) = view.read_local(lh_slot) {
                                    lh_local.rot = quat_normalize(quat_mul(
                                        quat_conj(hand_parent_rot),
                                        final_h_obj,
                                    ));
                                    view.write_local(lh_slot, lh_local);
                                    view.propagate_bone(l_hand);
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Always mirror the right hand's 15-bone finger grip onto the left hand so the player
        //    visibly grips the off-hand gun in idle, walk, aim, and fire.
        for f in &fingers {
            let (Some(l_slot), Some(r_slot)) =
                (view.bone_to_slot(f.l_idx), view.bone_to_slot(f.r_idx))
            else {
                continue;
            };
            let (Some(r_obj), Some(l_parent_rot), Some(mut l_local)) = (
                view.read_object(r_slot),
                parent_obj_rot(&view, f.l_idx),
                view.read_local(l_slot),
            ) else {
                continue;
            };
            let target_l_obj = mirror_bone_obj_rot(r_obj.rot, f.r_bind_obj, f.l_bind_obj);
            l_local.rot = quat_normalize(quat_mul(quat_conj(l_parent_rot), target_l_obj));
            view.write_local(l_slot, l_local);
            view.propagate_bone(f.l_idx);
        }

        // 3. Propagate the entire left-arm subtree so helper/roll/attachment bones stay in sync.
        let propagate_root = if blend > 0.01 { l_upper } else { l_hand };
        view.propagate_subtree(propagate_root);
        true
    }
}

fn parent_obj_rot(view: &SkeletonBufferView, bone_idx: usize) -> Option<[f32; 4]> {
    match view.parent_index(bone_idx) {
        Some(p) => view.bone_to_slot(p).and_then(|s| view.read_object(s)).map(|t: TransformV| t.rot),
        None => Some(view.read_root().rot),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use viper::facial::quat_from_euler;

    #[test]
    fn two_bone_ik_preserves_bone_lengths_and_elbow_pole() {
        let shoulder = Vec3::new(-0.18, 0.0, 0.42);
        let l1 = 0.28;
        let l2 = 0.26;
        let pole = Vec3::new(-0.55, -0.15, -0.82);

        for target in [
            Vec3::new(-0.18, 0.45, 0.42), // straight ahead
            Vec3::new(-0.22, 0.35, 0.62), // aiming up
            Vec3::new(-0.14, 0.38, 0.15), // aiming down
            Vec3::new(-0.18, 0.90, 0.42), // beyond max reach (must clamp cleanly)
        ] {
            let (elbow, hand) =
                solve_two_bone_ik(shoulder, target, pole, l1, l2).expect("IK must solve");
            assert!(abs_f32((elbow - shoulder).length() - l1) < 1e-3);
            assert!(abs_f32((hand - elbow).length() - l2) < 1e-3);
            // Elbow must lie below the shoulder-hand midpoint (downward pole).
            let mid = (shoulder + hand) * 0.5;
            assert!(elbow.z < mid.z + 0.05, "elbow should bend downward: elbow={elbow:?} mid={mid:?}");
        }
    }

    #[test]
    fn quat_from_basis_round_trips_arbitrary_rotations() {
        for &(p, r, y) in &[
            (0.0f32, 0.0f32, 0.0f32),
            (0.4, -1.1, 0.7),
            (1.5, 0.2, -2.3),
            (-0.9, 3.0, 1.8),
        ] {
            let b = math::basis_of(Rotation { pitch: p, roll: r, yaw: y });
            let q = quat_from_basis(b);
            let back = quat_to_basis(q);
            for i in 0..3 {
                assert!(back[i].dot(b[i]) > 0.9995, "basis col {i} mismatch: {back:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn hand_aim_quat_points_attached_gun_barrel_at_crosshair() {
        // Use a realistic measured left-hand grip rotation (radians).
        let grip_rot = Vec3::new(-1.117, -2.422, -2.421);
        let grip_basis = math::basis_of(Rotation {
            pitch: grip_rot.x,
            roll: grip_rot.y,
            yaw: grip_rot.z,
        });
        for aim_dir in [
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.2, 0.95, 0.25),
            Vec3::new(-0.15, 0.85, -0.45),
        ] {
            let aim_n = normalize(aim_dir).unwrap();
            let h_q = hand_aim_quat_obj(aim_dir, grip_rot, 0.0).unwrap();
            let gun_fwd = v3(quat_rotate_vec3(h_q, to_arr(grip_basis[0])));
            let gun_up = v3(quat_rotate_vec3(h_q, to_arr(grip_basis[2])));
            assert!(gun_fwd.dot(aim_n) > 0.999, "barrel must point at crosshair: {gun_fwd:?} vs {aim_n:?}");
            assert!(gun_up.z > 0.5, "sights must stay upright: {gun_up:?}");
        }

        // Recoil pitch-up must elevate the barrel above the aim direction.
        let h_rec = hand_aim_quat_obj(Vec3::new(0.0, 1.0, 0.0), grip_rot, 14.0f32.to_radians()).unwrap();
        let rec_fwd = v3(quat_rotate_vec3(h_rec, to_arr(grip_basis[0])));
        assert!(rec_fwd.z > 0.20, "recoil must pitch barrel upward: {rec_fwd:?}");
    }

    #[test]
    fn mirror_bone_obj_rot_mirrors_across_sagittal_plane() {
        let bind_r = quat_from_euler(0.2, 0.3, -0.4);
        let bind_l = quat_mirror_x(bind_r);
        // On bind pose, mirrored output equals left bind pose.
        let at_bind = mirror_bone_obj_rot(bind_r, bind_r, bind_l);
        let dot_bind = at_bind[0] * bind_l[0] + at_bind[1] * bind_l[1] + at_bind[2] * bind_l[2] + at_bind[3] * bind_l[3];
        assert!(abs_f32(dot_bind) > 0.9999);

        // A pitch-only delta (+0.5 rad around +X) mirrors to the SAME +0.5 rad pitch on left.
        let pitch_delta = quat_from_euler(0.5, 0.0, 0.0);
        let r_posed = quat_normalize(quat_mul(pitch_delta, bind_r));
        let l_posed = mirror_bone_obj_rot(r_posed, bind_r, bind_l);
        let expected = quat_normalize(quat_mul(pitch_delta, bind_l));
        let dot = l_posed[0] * expected[0] + l_posed[1] * expected[1] + l_posed[2] * expected[2] + l_posed[3] * expected[3];
        assert!(abs_f32(dot) > 0.9995);
    }

    #[test]
    fn recoil_envelope_peaks_and_decays_to_zero() {
        assert_eq!(recoil_envelope(0), 0.0);
        assert!(recoil_envelope(RECOIL_ATTACK_MS) > 0.99);
        assert!(recoil_envelope(60) > 0.2 && recoil_envelope(60) < 0.6);
        assert_eq!(recoil_envelope(RECOIL_DURATION_MS), 0.0);
        assert_eq!(recoil_envelope(RECOIL_DURATION_MS + 50), 0.0);
    }

    #[test]
    fn mirrored_akimbo_hand_target_enforces_separation_and_recoil() {
        let l_sh = Vec3::new(-0.18, 0.0, 0.42);
        let r_sh = Vec3::new(0.18, 0.0, 0.42);
        let r_hand = Vec3::new(0.06, 0.45, 0.42);
        let aim = Vec3::new(0.0, 1.0, 0.0);

        let t0 = mirrored_akimbo_hand_target(l_sh, r_sh, r_hand, aim, 0.28, 0.0);
        assert!(r_hand.x - t0.x >= 0.279, "must keep >= 28cm separation: {t0:?}");

        let t1 = mirrored_akimbo_hand_target(l_sh, r_sh, r_hand, aim, 0.28, 1.0);
        assert!(t1.y < t0.y - 0.025, "recoil must pull hand back");
        assert!(t1.z > t0.z + 0.008, "recoil must kick hand up");
    }

    #[test]
    fn select_aim_gun_basis_matches_right_hand_when_aimed_and_falls_back_to_cam() {
        let cam_fwd = normalize(Vec3::new(0.0, 1.0, 0.0)).unwrap();
        // Right-hand pistol aimed slightly right (4 deg) and slightly down (3 deg) with slight cant.
        let rh_fwd = normalize(Vec3::new(0.07, 0.996, -0.05)).unwrap();
        let rh_up = normalize(Vec3::new(0.08, 0.05, 0.995)).unwrap();
        let rh_side = normalize(cross(rh_up, rh_fwd)).unwrap();
        let rh_up = normalize(cross(rh_fwd, rh_side)).unwrap();

        let sel = select_aim_gun_basis(cam_fwd, Some([rh_fwd, rh_side, rh_up])).unwrap();
        assert!(sel[0].dot(rh_fwd) > 0.9999, "must match right-hand barrel");
        assert!(sel[2].dot(rh_up) > 0.9999, "must match right-hand sights up");

        // When right-hand gun points sideways (e.g. mid-reload), must fall back to cam_fwd.
        let reload_rh = [
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        ];
        let fb = select_aim_gun_basis(cam_fwd, Some(reload_rh)).unwrap();
        assert!(fb[0].dot(cam_fwd) > 0.9999, "must fall back to cam_fwd");
        assert!(fb[2].z > 0.999, "fallback must keep sights upright");
    }

    #[test]
    fn closed_loop_alignment_cancels_pitch_up_and_yaw_right_bias() {
        // Simulate a systematic +12 deg pitch-up and +6 deg yaw-right bias on the off-hand gun.
        let target = [
            Vec3::new(0.0, 1.0, 0.0),  // +X barrel North
            Vec3::new(-1.0, 0.0, 0.0), // +Y gun left = West
            Vec3::new(0.0, 0.0, 1.0),  // +Z sights Up
        ];
        // Gun-local bias: +12 deg pitch (around +Y) and -6 deg yaw (rightward, around +Z).
        let bias_q = quat_from_euler(0.0, 12.0f32.to_radians(), -6.0f32.to_radians());

        // 1. Gun-local (right-multiplied) bias: G_actual = G_cmd * E.
        let mut corr = [0.0, 0.0, 0.0, 1.0];
        let mut actual = target;
        for _ in 0..24 {
            let cmd = apply_gun_local_quat(target, corr);
            actual = apply_gun_local_quat(cmd, bias_q);
            let meas = measure_alignment_correction(actual, cmd).expect("within 35 deg gate");
            corr = clamp_quat_angle(
                quat_slerp(corr, meas, CORR_SLERP_ALPHA),
                MAX_CORR_HALF_COS,
                MAX_CORR_HALF_SIN,
            );
        }
        assert!(
            actual[0].dot(target[0]) > 0.99999,
            "barrel must converge to exact target: actual={:?}",
            actual[0]
        );
        assert!(
            actual[2].dot(target[2]) > 0.99999,
            "sights must converge to exact target: actual={:?}",
            actual[2]
        );

        // 2. Object-space (left-multiplied) bias: G_actual = E_obj * G_cmd.
        let mut corr_l = [0.0, 0.0, 0.0, 1.0];
        let mut actual_l = target;
        for _ in 0..24 {
            let cmd = apply_gun_local_quat(target, corr_l);
            actual_l = [
                v3(quat_rotate_vec3(bias_q, to_arr(cmd[0]))),
                v3(quat_rotate_vec3(bias_q, to_arr(cmd[1]))),
                v3(quat_rotate_vec3(bias_q, to_arr(cmd[2]))),
            ];
            let meas = measure_alignment_correction(actual_l, cmd).expect("within 35 deg gate");
            corr_l = clamp_quat_angle(
                quat_slerp(corr_l, meas, CORR_SLERP_ALPHA),
                MAX_CORR_HALF_COS,
                MAX_CORR_HALF_SIN,
            );
        }
        assert!(
            actual_l[0].dot(target[0]) > 0.99999,
            "left-multiplied bias must also converge: actual={:?}",
            actual_l[0]
        );

        // 3. Outlier (> 35 deg) must be rejected cleanly.
        let huge_bias = quat_from_euler(0.0, 50.0f32.to_radians(), 0.0);
        let bad_actual = apply_gun_local_quat(target, huge_bias);
        assert!(measure_alignment_correction(bad_actual, target).is_none());

        // 4. Clamping must cap correction angle at 25 deg.
        let big_q = quat_from_euler(0.0, 32.0f32.to_radians(), 0.0);
        let clamped = clamp_quat_angle(big_q, MAX_CORR_HALF_COS, MAX_CORR_HALF_SIN);
        assert!(abs_f32(clamped[3] - MAX_CORR_HALF_COS) < 1e-3);
    }
}
