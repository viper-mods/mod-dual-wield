# Changelog

## v0.2.12-beta.6

- **Fixed: off-hand pistol aiming/firing angle now stays strictly aligned with the right-hand pistol and crosshair.**
  - Previously, Left-Arm Akimbo IK aimed open-loop at `cam + 60m` with a hardcoded vertical up axis, a large `14°` recoil kick over `150 ms`, and a `16 ms` tick period that could skip frames on 60+ FPS displays — leaving the off-hand pistol pitched slightly upward (`~10°–15°`) and yawed slightly right (`~5°–8°`) relative to the right-hand pistol during aiming and firing.
  - Now matches the live right-hand weapon's exact barrel direction and sights-up cant (`select_aim_gun_basis`, falling back cleanly to `cam_fwd` during reloads/transitions), adds a damped/clamped gun-local closed-loop alignment correction against the drawn off-hand gun's live matrix (`engine::basis(prop.ptr)`) to cancel any residual post-IK pitch/yaw/roll bias, uses `parent_obj_rot` for `SKEL_L_Hand`, tunes off-hand recoil to a crisp `5.5°` / `115 ms` matching the right-hand pistol, and runs at native frame rate (`g.every(1, ...)`).
- Thanks to **jordan23** for the beta.5 clip and feedback!

## v0.2.12-beta.5

- **Fixed: left hand now actually grips and aims the off-hand gun (true Left-Arm Akimbo IK + 15-bone mirrored finger grip).**
  - Previously, the off-hand gun clipped through an open/relaxed left hand, and during aiming the mod detached the off-hand gun onto the right-hand weapon floating 28 cm in mid-air while the player's actual left arm stayed in GTA VI's single-weapon two-handed aim pose.
  - Added live RAGE9 `crSkeleton` posing (`src/arm_ik.rs`): mirrors all 15 right-hand finger bones (`SKEL_R_Finger00..42` -> `SKEL_L_Finger00..42`) onto the left hand so the player visibly grips the off-hand weapon in idle, walking, aiming, and firing; solves analytic 2-bone left-arm IK (`SKEL_L_UpperArm -> SKEL_L_Forearm -> SKEL_L_Hand`) to raise the left arm into a true akimbo stance aiming directly at the crosshair whenever aiming or shooting, with a decaying left-arm & wrist recoil kick on every off-hand shot.
  - Kept the off-hand gun attached directly to `BONE_L_HAND` whenever Left-Arm Akimbo IK is active (toggleable in the menu; legacy right-gun clasp fallback preserved when IK is turned off).
- **Fixed: off-hand firing no longer drops semi-auto taps or controller shots, and adds Alternating (Double Trouble) fire mode.**
  - Previously, brief semi-auto taps between ticks or controller trigger pulls could be silently dropped by the strict trigger-grace gate, and simultaneous firing masked the off-hand shot behind the right-hand gunshot.
  - Added direct controller trigger (`right_trigger` / `left_trigger`) detection, ammo-clip decrement verification, and a self-echo-safe `last_fired_ms` edge filter so every player shot reliably fires the off-hand weapon.
  - Added **Fire Mode: Alternating (Double Trouble) / Simultaneous** (default: Alternating with a crisp 75 ms cadence, recoil kick, audible shot, and barrel-tip muzzle flash).
- Thanks to **.lovelly.** for the detailed report and reference!

## v0.2.12-beta.4

- **Fixed: off-hand gun going off-angle, snapping to the shoulder, or refitting every 150 ms during two-handed aiming and diving.**
  - Previously, during GTA VI's two-handed hold (where `BONE_L_HAND` clasps the right-hand grip at 1–3 cm), attaching the off-hand gun to `BONE_L_HAND` with a 28 cm lever arm meant every pitch change, wrist twist, or dive rotated the gun off-angle and forced constant 150 ms re-attaches.
  - During a two-handed hold, the off-hand gun now attaches **directly to the right-hand weapon entity** (`bone_idx = 0`, pure lateral `+Y` separation, `rot = (0, 0, 0)`), with automatic synchronous verification and a rigid `BONE_R_HAND` fallback. It stays 100% parallel to the right-hand gun at native framerate through aiming up/down, recoil, strafing, and diving, with zero periodic refits and zero shoulder float, and returns cleanly to `BONE_L_HAND` as soon as the left hand lets go.
- Thanks to **jordan23** for the beta.3 log and feedback.

## v0.2.12-beta.3

- **Fixed: off-hand gun snapping back toward the shoulder and thrashing off-angle while moving, aiming, or diving.**
  - Previously, the two-handed hold triggered whenever the two guns were closer than the target separation (`0.34 m` for weapons whose catalog group was `"Other"`, including 22 cm pistols). Normal walking, diving, and one-handed stances naturally bring the hands within `0.31–0.34 m`, causing repeated false two-handed holds every 150–300 ms with large bone-local offsets (up to 55 cm back toward the shoulder) and off-angle swings.
  - Weapons with unknown/`"Other"` catalog groups are now classified by their measured bounding-box length (`< 0.34 m` Pistol, `< 0.56 m` SMG, else Rifle).
  - Two-handed hold entry/exit thresholds (`0.20 / 0.26 m` Pistol, `0.23 / 0.29 m` SMG, `0.26 / 0.32 m` Rifle) are now strictly below the akimbo separation, debounced over 2 ticks, guarded against diving/rolled gun poses (`gun_up.z < 0.20`), and capped against shoulder-length offsets.
  - Tightened in-hold refit tolerance to `3 cm / 4°` and added gimbal-lock-safe `ROT_ZXY` Euler extraction so the off-hand gun stays strictly parallel to the right-hand gun.
- Thanks to **jordan23** for the logs and dive report.

## v0.2.12-beta.2

- **Fixed: the two guns merged into one while aiming.** In GTA VI's two-handed aim the game puts
  your left hand on the right-hand gun, but the hand position the mod read for it could be about
  30 cm off, so the mod missed the two-handed hold and the off-hand gun stayed in the left hand,
  inside your right gun. The mod now works out where the left hand really is from the off-hand
  gun itself (it rides the hand as the game draws it) and measures the distance between the two
  guns directly: whenever they come within 28-34 cm (by weapon type), the off-hand gun moves
  beside your right gun, parallel to it, and stays attached to the left hand.
- Measured on our side through two-handed aiming, strafing and shooting: the guns stayed 34 cm
  apart (never closer than 32 cm along their whole length).
- Thanks to **jordan23** for the clip.

## v0.2.12-beta.1

- **Fixed: the second gun floated instead of moving with your left hand.** While you aimed or shot,
  the mod placed the off-hand gun next to your right-hand gun and moved it there again a few times
  a second, so with your left arm down (one-handed shooting, walking, getting up after a fall) it
  hung in the air up to half a metre from the hand, and in the two-handed aim it trailed behind.
  Now the gun is attached to the left hand bone and the game moves it with the hand every frame,
  through idle, walking, aiming, shooting and ragdolls. Only GTA VI's two-handed hold (the left hand
  on the right-hand gun) still holds it beside the right gun, so the two don't merge; that pose is
  set once when the hold starts and then rides the left hand too.
- Measured on our side: the gun's offset from the left hand stayed within 3 mm over walking,
  aiming and shooting (0.2.11: up to 57 cm while shooting on the move).
- Thanks to **jordan23** for the report and the clip.

## v0.2.11

- **The second gun is now the real gun.** The off-hand gun used to be a bare copy of the weapon's
  model, so it could look untextured or unfinished next to the gun in your right hand. It is now
  made by the game the same way it makes the gun in your hand, from your right-hand gun's own
  weapon data (its parts, attachments and finish), so both guns match. If you picked a different
  off-hand weapon, you get that weapon's real model; until the game has it in memory, the left hand
  holds a copy of your right-hand gun.
- **Muzzle flash on the second gun.** Every off-hand shot now shows a muzzle flash at the tip of
  the off-hand barrel, and the off-hand bullet starts there too (the barrel length is now read from
  the gun itself instead of guessed per weapon class).
- Thanks to **jordan23** for reporting both.

## v0.2.10

- **Fixed: the two guns no longer combine/overlap while aiming or shooting on foot.** GTA VI's
  two-handed pistol and rifle aiming animations pull the left hand straight onto the right-hand
  gun (~7 cm apart), which placed the off-hand gun right on top of the right-hand gun (~4 cm apart).
  Now while aiming, shooting, or in a two-handed combat stance, the off-hand gun is held cleanly
  separated to your left (28 cm for pistols, 30 cm for SMGs, 34 cm for rifles) and parallel to your
  right-hand gun, with its bullets and muzzle origin aligned to its own barrel tip. In relaxed idle
  and walking it still returns to the natural mirrored left-hand grip.
- The menu title now reads the real package version automatically.

## v0.2.9

- **Fixed: double presses in mod menus.** With several mods installed, one tap of an arrow key,
  Enter, the D-pad or A / Cross could count twice (moving two rows, or selecting and then closing
  the menu). Built on VIper 08494111, which stops the controller copy that older mods needed from
  being read a second time; one updated mod with a menu fixes it for every mod menu.

## v0.2.8

- **New controller chord: View + D-pad down** (hold it, 600 ms) opens the mod menus, instead of L3 + R3, which also is the game's focus mode. Change it with `pad_menu_chord` under `[viper]` in this mod's settings (for example `"L3+R3"` for the old one), and `pad_menu_hold_ms` for the hold time. Every mod uses the same chord. Arrow keys and controller buttons count once in menus. New: `game_language` under `[viper]` runs the game in any of its 13 languages, Japanese included (VIper 3b3fe10f).

## v0.2.7

- **Controller menus work alongside every other mod**: **L3 + R3** opens the newest mod's "VIper Mods" picker even when older mods are installed, and while any mod menu is open the game gets no controller or menu-key input at all (B no longer punches, D-pad up no longer opens the phone) until you let go of the buttons. Native DualSense under every runtime, LARP included (VIper 707533a1).

## v0.2.6

- **Controller menus**: this mod's menu now works with a controller, a native DualSense included. Press **L3 + R3** to open it (with several mods, pick it in the "VIper Mods" list); the D-pad or left stick moves, A / Cross selects, B / Circle goes back, LB / RB change pages, and L3 + R3 closes it. `[viper] pad_menu = false` in its settings turns this off (VIper aa18256e).

## v0.2.5

- **Fix: the second gun now stays in your left hand.** It used to float and spin around your body
  instead of following the hand. The cause was its angle: the mod gave the game degrees where the
  game expects radians, so the gun was turned to a scrambled angle, and that was recomputed and
  re-attached every frame.
- The off-hand gun is now attached to the left hand once and moves with it through idle, walking,
  aiming and firing. It holds the gun the way your right hand holds its gun (the right-hand grip,
  measured from your character and mirrored). While you aim or shoot it lines up with your right gun.
- The menu's "Dynamic Aim Tracking" is now "Mirror Right-Hand Grip" (on by default). Turn it off to
  use the grip profiles (Auto / Pistol / SMG / Rifle) and the fine-tune angles; those angles now work
  as degrees, as the menu shows.

## v0.2.4

- **Fix: no more crash when the menu opens.** The previous release was built on a VIper menu change (text that shrinks to fit) that made the game crash with a "device removed" error whenever this mod's menu opened. The menu is back to the VIper 0.2.24 one; your keys and settings are kept (VIper 8711262f).

## v0.2.3

- Built on VIper framework 9d713180: menu text that is too long now shrinks, then ends in "…".
- No change to what the mod does or to its keys.

## v0.2.2

- Repository created from the VIper monorepo (`mods/examples/dual-wield`). Same behaviour as the
  store's v0.2.2.
