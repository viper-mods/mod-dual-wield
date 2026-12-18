//! The off-hand gun as a real weapon object, made the way the game makes the gun in a ped's hand.
//!
//! A plain `CREATE_OBJECT` of a weapon model is only the bare model: no weapon components (the
//! parts and attachments that are separate models), no finish, and no `CWeapon`. The game builds a
//! weapon object from a weapon description (`WeaponDesc`: weapon info, components, finish) with its
//! async object creation, the same path `_CREATE_WEAPON_OBJECT_ASYNC` (`0x369B62E9F091CA37`) and the
//! pickup / drop code use:
//!
//! 1. `ObjectParams_Init(params, 0x3FFFFF, 4)` and the position at `params + 0x30`;
//! 2. `ObjectParams_FromWeaponDesc(params, desc)` (`0x142552420`) fills the params from the
//!    description;
//! 3. `Object_CreateAsync(params, created, failed, keep, extra)` (`0x141276FA0`) queues the creation
//!    (streaming included) and later calls `created(ctx, request, CObject*)`.
//!
//! The description is copied from the right-hand gun itself: a weapon object's `CWeapon` is at
//! `*(ObjectComp29 + 0x1F08)` (`Object_GetCWeapon`, `0x14523F870`) and its description at
//! `CWeapon + 0x28`, so the off-hand gun gets the held gun's components and finish. A custom
//! off-hand weapon gets the weapon's default description (`WeaponDesc_Init`, `0x140216C50`).
//!
//! Every game function is checked against its first bytes before use (game build 1.0.2.1).

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use viper_rt::engine;
use viper_rt::link::game_addr;
use viper_rt::math::Vec3;
use viper_rt::sys;

/// A game function: RVA and its first 16 bytes.
struct Site {
    rva: u32,
    sig: [u8; 16],
}

/// `void ObjectParams_Init(ObjectParams*, u32 a, u32 b)`.
const OBJECT_PARAMS_INIT: Site = Site {
    rva: 0x0068_DE80,
    sig: [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0xc5, 0xfa, 0x10, 0x05, 0x49, 0x90, 0x93, 0x05, 0x48],
};
/// `void* ObjectParams_FromWeaponDesc(ObjectParams*, const WeaponDesc*)`.
const OBJECT_PARAMS_FROM_WEAPON_DESC: Site = Site {
    rva: 0x0255_2420,
    sig: [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0xb8, 0x88, 0x22, 0x00, 0x00, 0xe8, 0x0d],
};
/// `u32 Object_CreateAsync(ObjectParams*, Closure* created, Closure* failed, Closure* keep,
/// Closure* extra)`: the request id, `u32::MAX` when refused.
const OBJECT_CREATE_ASYNC: Site = Site {
    rva: 0x0127_6FA0,
    sig: [0x48, 0x81, 0xec, 0xb8, 0x00, 0x00, 0x00, 0x4c, 0x8b, 0x94, 0x24, 0xe0, 0x00, 0x00, 0x00, 0x48],
};
/// `CWeapon* Object_GetCWeapon(u32 ecs_id)`.
const OBJECT_GET_CWEAPON: Site = Site {
    rva: 0x0523_F870,
    sig: [0x48, 0x83, 0xec, 0x28, 0xe8, 0x57, 0xa7, 0xcf, 0xff, 0x48, 0x85, 0xc0, 0x74, 0x0c, 0x48, 0x8b],
};
/// `WeaponInfo* WeaponDesc_Init(WeaponDesc*, u32 weapon_hash)`: the weapon's default description.
const WEAPON_DESC_INIT: Site = Site {
    rva: 0x0021_6C50,
    sig: [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd6, 0x48, 0x89, 0xcf, 0x48, 0xc7, 0x01, 0x00, 0x00],
};
/// `WeaponInfo* WeaponInfo_FindByHash(u32)`: only weapons whose info is in memory are found.
const WEAPON_INFO_FIND: Site = Site {
    rva: 0x0008_1790,
    sig: [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x85, 0xc9, 0x0f],
};
/// The script command lock every weapon command holds (`RecursiveLock_Enter/Leave`).
const LOCK_ENTER: Site = Site {
    rva: 0x0000_4B40,
    sig: [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x8b, 0x69, 0x1c, 0x48],
};
const LOCK_LEAVE: Site = Site {
    rva: 0x04D9_DAB0,
    sig: [0x48, 0x8b, 0x01, 0xff, 0x49, 0x10, 0x75, 0x2a, 0x49, 0xb8, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff],
};
const SCRIPT_LOCK: u32 = 0x0AAD_44E0;

/// `CWeapon + WEAPON_DESC` is the weapon's description.
const CWEAPON_DESC: usize = 0x28;
/// `WeaponDesc`: `+0x18` component capacity (40), `+0x1C` component count.
const DESC_COMPONENT_CAP: usize = 0x18;
const DESC_COMPONENT_COUNT: usize = 0x1C;
/// Bytes `ObjectParams_FromWeaponDesc` reads from a description.
const DESC_SIZE: usize = 0x198;

fn plausible(p: usize) -> bool {
    (0x10000..0x0000_8000_0000_0000).contains(&p) && (p & 7) == 0
}

fn readable(addr: usize, len: usize) -> bool {
    if !plausible(addr) {
        return false;
    }
    let Some(r) = sys::query(addr) else {
        return false;
    };
    r.readable() && addr + len <= r.base.saturating_add(r.size)
}

fn site(s: &Site) -> Option<usize> {
    let a = game_addr(s.rva);
    // SAFETY: the bytes are checked readable first.
    (readable(a & !7, 24) && unsafe { engine::rd::<[u8; 16]>(a) } == s.sig).then_some(a)
}

/// Whether every function this needs is the one it was written for.
pub fn supported() -> bool {
    [
        &OBJECT_PARAMS_INIT,
        &OBJECT_PARAMS_FROM_WEAPON_DESC,
        &OBJECT_CREATE_ASYNC,
        &OBJECT_GET_CWEAPON,
        &WEAPON_DESC_INIT,
        &WEAPON_INFO_FIND,
        &LOCK_ENTER,
        &LOCK_LEAVE,
    ]
    .iter()
    .all(|s| site(s).is_some())
}

/// Whether a weapon's info is in memory, so [`Source::Weapon`] can build it.
pub fn weapon_loaded(hash: u32) -> bool {
    let Some(f) = site(&WEAPON_INFO_FIND) else { return false };
    // SAFETY: a verified game function taking a weapon hash.
    unsafe { core::mem::transmute::<usize, extern "C" fn(u32) -> usize>(f)(hash) != 0 }
}

/// The `CWeapon` of a weapon object (0 for an object without one).
pub fn cweapon_of(obj: usize) -> usize {
    let Some(f) = site(&OBJECT_GET_CWEAPON) else { return 0 };
    if !readable(obj, 0xA0) {
        return 0;
    }
    // SAFETY: a verified game function; the object is readable.
    let w = unsafe {
        let id = engine::rd::<u32>(obj + 0x9C);
        core::mem::transmute::<usize, extern "C" fn(u32) -> usize>(f)(id)
    };
    if plausible(w) { w } else { 0 }
}

/// The description of a weapon object's weapon (its components and finish), if it has a sane one.
pub fn desc_of(obj: usize) -> Option<usize> {
    let w = cweapon_of(obj);
    let d = w + CWEAPON_DESC;
    if w == 0 || !readable(d, DESC_SIZE) {
        return None;
    }
    // SAFETY: checked readable.
    let (info, cap, count) = unsafe {
        (
            engine::rd::<usize>(d),
            engine::rd::<u32>(d + DESC_COMPONENT_CAP),
            engine::rd::<u32>(d + DESC_COMPONENT_COUNT),
        )
    };
    (plausible(info) && cap == 40 && count <= cap).then_some(d)
}

/// The component count of a description (for the log).
pub fn component_count(desc: usize) -> u32 {
    // SAFETY: callers pass a description from `desc_of`.
    unsafe { engine::rd::<u32>(desc + DESC_COMPONENT_COUNT) }
}

/// What to build the off-hand gun from.
#[derive(Clone, Copy)]
pub enum Source {
    /// The description of a live weapon object (the right-hand gun).
    Desc(usize),
    /// A weapon's default description.
    Weapon(u32),
}

/// A game closure: context, call, copy-into-storage, destroy.
#[repr(C, align(32))]
struct Closure {
    ctx: *const u32,
    invoke: usize,
    copy: usize,
    destroy: usize,
}

static TOKEN: AtomicU32 = AtomicU32::new(0);
/// Finished requests: `(request, object or 0 when the game gave up)`.
static DONE: sys::Mutex<Vec<(u32, usize)>> = sys::Mutex::new(Vec::new());

extern "C" fn on_created(_ctx: *const u32, request: u32, obj: usize) {
    DONE.lock().push((request, obj));
}

extern "C" fn on_failed(_ctx: *const u32, request: u32) {
    DONE.lock().push((request, 0));
}

extern "C" fn keep(_ctx: *const u32) -> bool {
    true
}

extern "C" fn copy_ctx(dst: *mut u32, src: *const u32) {
    if !dst.is_null() && !src.is_null() {
        // SAFETY: the game hands the storage it made for this closure and our context.
        unsafe { *dst = *src };
    }
}

extern "C" fn drop_ctx(_ctx: *mut u32) {}

/// Why [`request`] made no request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The game code differs from what this was written for.
    Unsupported,
    /// The weapon's info isn't in memory (nobody nearby has that weapon).
    WeaponNotLoaded,
    /// The game's object creation said no.
    Refused,
}

/// Asks the game for a weapon object at `at`. The request id, to pass to [`take`].
///
/// # Safety
/// Inside VIper's game hook. A `Source::Desc` must come from [`desc_of`] this tick.
pub unsafe fn request(src: Source, at: Vec3) -> Result<u32, Refused> {
    #[repr(C, align(32))]
    struct Params([u8; 0x100]);
    #[repr(C, align(16))]
    struct Desc([u8; 0x400]);

    let (Some(init), Some(from_desc), Some(create), Some(desc_init), Some(enter), Some(leave)) = (
        site(&OBJECT_PARAMS_INIT),
        site(&OBJECT_PARAMS_FROM_WEAPON_DESC),
        site(&OBJECT_CREATE_ASYNC),
        site(&WEAPON_DESC_INIT),
        site(&LOCK_ENTER),
        site(&LOCK_LEAVE),
    ) else {
        return Err(Refused::Unsupported);
    };
    let lock = game_addr(SCRIPT_LOCK);

    let mut own = Desc([0u8; 0x400]);
    let desc = match src {
        Source::Desc(d) => d,
        Source::Weapon(hash) => {
            let info = unsafe {
                core::mem::transmute::<usize, extern "C" fn(*mut Desc, u32) -> usize>(desc_init)(&mut own, hash)
            };
            if info == 0 {
                return Err(Refused::WeaponNotLoaded);
            }
            &own as *const Desc as usize
        }
    };

    let mut p = Params([0u8; 0x100]);
    let token = TOKEN.fetch_add(1, Ordering::Relaxed);
    let created = Closure { ctx: &token, invoke: on_created as *const () as usize, copy: copy_ctx as *const () as usize, destroy: drop_ctx as *const () as usize };
    let failed = Closure { ctx: &token, invoke: on_failed as *const () as usize, copy: copy_ctx as *const () as usize, destroy: drop_ctx as *const () as usize };
    let keep_c = Closure { ctx: &token, invoke: keep as *const () as usize, copy: copy_ctx as *const () as usize, destroy: drop_ctx as *const () as usize };
    let extra = Closure { ctx: core::ptr::null(), invoke: 0, copy: 0, destroy: 0 };

    // SAFETY: verified game functions, called as the weapon commands call them, under their lock.
    let req = unsafe {
        core::mem::transmute::<usize, extern "C" fn(usize)>(enter)(lock);
        core::mem::transmute::<usize, extern "C" fn(*mut Params, u32, u32)>(init)(&mut p, 0x3F_FFFF, 4);
        for (i, v) in [at.x, at.y, at.z, 0.0f32].iter().enumerate() {
            p.0[0x30 + 4 * i..0x34 + 4 * i].copy_from_slice(&v.to_bits().to_le_bytes());
        }
        p.0[0x91] |= 1;
        core::mem::transmute::<usize, extern "C" fn(*mut Params, usize) -> usize>(from_desc)(&mut p, desc);
        let r = core::mem::transmute::<
            usize,
            extern "C" fn(*mut Params, *const Closure, *const Closure, *const Closure, *const Closure) -> u32,
        >(create)(&mut p, &created, &failed, &keep_c, &extra);
        core::mem::transmute::<usize, extern "C" fn(usize)>(leave)(lock);
        r
    };
    if req == u32::MAX { Err(Refused::Refused) } else { Ok(req) }
}

/// The outcome of a request once the game has finished it: `Some(Some(object))`, `Some(None)`
/// when it gave up, `None` while it is still pending. Objects of other (stale) requests are
/// returned in `stale` for deletion.
pub fn take(request: u32, stale: &mut Vec<usize>) -> Option<Option<usize>> {
    let mut done = DONE.lock();
    let mut out = None;
    done.retain(|&(r, obj)| {
        if r == request {
            out = Some((obj != 0).then_some(obj));
        } else if obj != 0 {
            stale.push(obj);
        }
        false
    });
    out
}

/// Every finished request's object (with no request in flight, they are all unwanted).
pub fn take_all() -> Vec<usize> {
    DONE.lock().drain(..).filter_map(|(_, obj)| (obj != 0).then_some(obj)).collect()
}
