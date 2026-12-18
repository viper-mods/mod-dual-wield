# Changelog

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
