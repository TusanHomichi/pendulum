//! Shared actor presentation helpers consumed by both the software compositor
//! (`pendulum-core::frame`) and the Bevy GPU renderer (`pendulum-client::ppu_render`).
//!
//! Translates script-authored [`ActorState`] overrides (`play_actor_anim`, `set_actor_pose`,
//! `set_actor_palette`, `set_actor_priority`) into deterministic sprite frame selection,
//! palette-bank/tint modulation, and draw-order priority bands.

use pendulum_schema::{PaletteDef, Rgba8, SpriteAnimDef, SpriteFrame};

use crate::ppu::{eval_cycled_palette, resolve_sprite_frame};
use crate::sim::Direction;

/// Directional clip name for normal actor/player/follower motion.
#[must_use]
pub const fn directional_clip_name(facing: Direction, moving: bool) -> &'static str {
    match (facing, moving) {
        (Direction::Up, true) => "walk_up",
        (Direction::Down, true) => "walk_down",
        (Direction::Left, true) => "walk_left",
        (Direction::Right, true) => "walk_right",
        (Direction::Up, false) => "idle_up",
        (Direction::Down, false) => "idle_down",
        (Direction::Left, false) => "idle_left",
        (Direction::Right, false) => "idle_right",
    }
}

/// Resolves the active [`SpriteFrame`] for an actor, honoring `pose_override` and
/// `anim_override` (with `anim_looping`) before falling back to directional `walk_*`/`idle_*`.
#[must_use]
pub fn resolve_actor_sprite_frame(
    anim: &SpriteAnimDef,
    facing: Direction,
    moving: bool,
    anim_override: Option<u8>,
    anim_looping: bool,
    pose_override: Option<u8>,
    tick: u64,
) -> Option<SpriteFrame> {
    if let Some(pose_id) = pose_override {
        let named = format!("pose_{pose_id}");
        if let Some(clip) = anim.clips.get(&named)
            && let Some(&first) = clip.frames.first()
        {
            return Some(first);
        }
        let all_frames: Vec<SpriteFrame> = anim
            .clips
            .values()
            .flat_map(|clip| clip.frames.iter().copied())
            .collect();
        if !all_frames.is_empty() {
            return Some(all_frames[usize::from(pose_id) % all_frames.len()]);
        }
    }

    if let Some(anim_id) = anim_override {
        let named = format!("anim_{anim_id}");
        let clip = anim.clips.get(&named).or_else(|| {
            let len = anim.clips.len();
            (len > 0)
                .then(|| anim.clips.values().nth(usize::from(anim_id) % len))
                .flatten()
        });
        if let Some(clip) = clip
            && !clip.frames.is_empty()
        {
            let total_ticks: u64 = clip
                .frames
                .iter()
                .map(|f| u64::from(f.duration_ticks.max(1)))
                .sum();
            if total_ticks == 0 {
                return clip.frames.first().copied();
            }
            if !anim_looping && tick >= total_ticks {
                return clip.frames.last().copied();
            }
            let mut elapsed = if anim_looping {
                tick % total_ticks
            } else {
                tick
            };
            for frame in &clip.frames {
                let dur = u64::from(frame.duration_ticks.max(1));
                if elapsed < dur {
                    return Some(*frame);
                }
                elapsed -= dur;
            }
            return clip.frames.last().copied();
        }
    }

    resolve_sprite_frame(anim, directional_clip_name(facing, moving), tick)
}

/// Deterministic per-slot RGB multiplier for `set_actor_palette` (SNES OAM palette slots `0..=7`).
#[must_use]
pub const fn actor_palette_slot_tint(slot: u8) -> [u8; 3] {
    match slot & 0x07 {
        0 => [255, 255, 255],
        1 => [255, 210, 175],
        2 => [180, 235, 255],
        3 => [200, 255, 195],
        4 => [255, 190, 235],
        5 => [255, 245, 165],
        6 => [195, 205, 255],
        _ => [225, 225, 225],
    }
}

/// Applies an optional `set_actor_palette` slot override to a sprite's [`PaletteDef`].
///
/// When the palette has 16-color sub-palette banks (`colors.len() >= (slot + 1) * 16`),
/// rotates that bank into indices `0..16`; otherwise modulates non-transparent colors by
/// [`actor_palette_slot_tint`] so every palette slot produces a deterministic visual change.
#[must_use]
pub fn apply_actor_palette_override(
    palette: Option<&PaletteDef>,
    palette_override: Option<u8>,
    pal_tick: u64,
) -> Option<PaletteDef> {
    let slot = palette_override? & 0x07;
    let base = palette?;
    let mut colors = eval_cycled_palette(base, pal_tick);
    let bank_start = usize::from(slot) * 16;
    if bank_start + 16 <= colors.len() && bank_start > 0 {
        let mut rotated = colors.clone();
        rotated[..16].copy_from_slice(&colors[bank_start..bank_start + 16]);
        colors = rotated;
    } else if slot > 0 {
        let [tr, tg, tb] = actor_palette_slot_tint(slot);
        for c in colors.iter_mut().skip(1) {
            if c.a > 0 {
                *c = Rgba8 {
                    r: ((u16::from(c.r) * u16::from(tr)) / 255) as u8,
                    g: ((u16::from(c.g) * u16::from(tg)) / 255) as u8,
                    b: ((u16::from(c.b) * u16::from(tb)) / 255) as u8,
                    a: c.a,
                };
            }
        }
    }
    Some(PaletteDef {
        id: format!("{}_slot_{slot}", base.id),
        colors,
        cycles: Vec::new(),
        keyframes: Vec::new(),
        reset_on_map_enter: false,
    })
}

/// Combines an actor's base RGBA tint with its optional `set_actor_palette` slot tint.
#[must_use]
pub const fn effective_actor_tint(base_tint: [u8; 4], palette_override: Option<u8>) -> [u8; 4] {
    let Some(slot) = palette_override else {
        return base_tint;
    };
    let [tr, tg, tb] = actor_palette_slot_tint(slot);
    [
        ((base_tint[0] as u16 * tr as u16) / 255) as u8,
        ((base_tint[1] as u16 * tg as u16) / 255) as u8,
        ((base_tint[2] as u16 * tb as u16) / 255) as u8,
        base_tint[3],
    ]
}

/// Default actor sprite priority byte initialized by `$C0:5865` (`0x80` = auto tile priority,
/// normal OAM priority 2, middle OAM queue).
pub const DEFAULT_ACTOR_SPRITE_PRIORITY: u8 = 0x80;
/// Base Bevy Z coordinate for normal-priority (`0x80`/`0x22`) world actors.
pub const ACTOR_BASE_Z: f32 = 12.0;
/// Bevy Z coordinate for party followers (above normal band-7 actors, below player and band-8 front-queue actors).
pub const FOLLOWER_Z: f32 = 12.5;
/// Bevy Z coordinate for the party leader / party combatants (above followers, below band-8 front-queue actors).
pub const PLAYER_Z: f32 = 13.0;

/// Decodes the SNES Mode 1 OAM priority level (`0..=3`) encoded in an `0x8E` priority byte
/// (`$C0:4C74`).
///
/// - Bit 7 (`0x80`) selects automatic tile-driven priority (`$7E:7000` bit `$40`), which defaults
///   to normal sprite priority `2` in Pendulum's layer stack.
/// - Otherwise bits `4..=5` encode top-half priority and bits `0..=1` encode bottom-half priority;
///   the higher of the two selects the actor's draw plane (`0..=3`).
#[must_use]
pub const fn actor_oam_priority(priority: u8) -> u8 {
    if (priority & 0x80) != 0 {
        2
    } else {
        let top = (priority >> 4) & 0x03;
        let bottom = priority & 0x03;
        if top >= bottom { top } else { bottom }
    }
}

/// Decodes the OAM draw-order queue (`0` = back, `1` = normal, `2` = front) encoded in bits `2..=3`
/// of an `0x8E` priority byte (`$C0:B334`: `0x04` -> back queue, `0x00` -> normal queue,
/// `0x08` -> front queue).
#[must_use]
pub const fn actor_oam_queue(priority: u8) -> u8 {
    match priority & 0x0C {
        0x04 => 0,
        0x00 => 1,
        _ => 2,
    }
}

/// Returns `true` when `priority` resolves to SNES Mode 1 OAM priority `3` (`0x33`/`0x37`/`0x3B`),
/// which draws in front of high-priority `BG1`/`BG2` tiles and `HighBg` overlays (still behind
/// `AboveObjAndHighBg` / `BG3(hi)` overlays and screen effects).
#[must_use]
pub const fn actor_draws_above_high_bg(priority: u8) -> bool {
    actor_oam_priority(priority) == 3
}

/// Maps `ActorState::sprite_priority` (`0x8E` byte, `$C0:4C74` / `$C0:B334`) into a monotonic
/// draw-order band (`0..=11`): `oam_priority * 3 + oam_queue`.
///
/// Default actors (`DEFAULT_ACTOR_SPRITE_PRIORITY = 0x80`) and explicit normal priority (`0x22`)
/// both map to band `7` (`oam_priority = 2, queue = 1`).
#[must_use]
pub const fn actor_priority_band(priority: u8) -> u8 {
    actor_oam_priority(priority) * 3 + actor_oam_queue(priority)
}

/// Returns the Bevy Z-layer offset (added to [`ACTOR_BASE_Z`] `12.0`) corresponding to
/// [`actor_priority_band`]:
///
/// - `oam_priority <= 2` normal/back queues (bands `0..=7`) span `10.6..=12.0`, strictly above
///   `LowBg` (`9.5`) and below [`FOLLOWER_Z`] (`12.5`) / [`PLAYER_Z`] (`13.0`).
/// - `oam_priority == 2` front queue (band `8`, e.g. `0x2A`/`0x88`) lands at `13.5`, strictly
///   above [`FOLLOWER_Z`] (`12.5`) and [`PLAYER_Z`] (`13.0`) (matching `SoftwareFrameCompositor`'s
///   band ordering) and strictly below high-priority BG planes (`15.0+`).
/// - `oam_priority == 3` (bands `9..=11`, e.g. `0x33`/`0x37`/`0x3B`) spans `20.5..=21.5`,
///   strictly above high-priority BG planes (`15.0..=19.5`) and strictly below `PORTAL_Z` (`30.0`)
///   and `AboveObjAndHighBg` (`BG3(hi)`) overlays.
#[must_use]
pub const fn actor_priority_z_offset(priority: u8) -> f32 {
    match actor_priority_band(priority) {
        0 => -1.4,
        1 => -1.2,
        2 => -1.0,
        3 => -0.8,
        4 => -0.6,
        5 => -0.4,
        6 => -0.2,
        7 => 0.0,
        8 => 1.5,
        9 => 8.5,
        10 => 9.0,
        _ => 9.5,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use pendulum_schema::SpriteClip;

    use super::*;

    fn test_anim() -> SpriteAnimDef {
        SpriteAnimDef {
            id: "actor_test".to_string(),
            sheet: "sprites/actor_test.png".to_string(),
            palette: None,
            hitbox: None,
            clips: BTreeMap::from([
                (
                    "idle_down".to_string(),
                    SpriteClip {
                        looping: true,
                        frames: vec![
                            SpriteFrame {
                                x: 0,
                                y: 0,
                                width: 16,
                                height: 16,
                                duration_ticks: 4,
                                offset_x: 0,
                                offset_y: 0,
                                flip_x: false,
                                flip_y: false,
                            },
                            SpriteFrame {
                                x: 16,
                                y: 0,
                                width: 16,
                                height: 16,
                                duration_ticks: 4,
                                offset_x: 0,
                                offset_y: 0,
                                flip_x: false,
                                flip_y: false,
                            },
                        ],
                    },
                ),
                (
                    "walk_up".to_string(),
                    SpriteClip {
                        looping: true,
                        frames: vec![SpriteFrame {
                            x: 32,
                            y: 0,
                            width: 16,
                            height: 16,
                            duration_ticks: 4,
                            offset_x: 0,
                            offset_y: 0,
                            flip_x: false,
                            flip_y: false,
                        }],
                    },
                ),
            ]),
        }
    }

    #[test]
    fn pose_and_anim_overrides_select_distinct_frames_and_respect_non_looping() {
        let anim = test_anim();
        let default_f =
            resolve_actor_sprite_frame(&anim, Direction::Down, false, None, true, None, 0)
                .expect("default frame");
        let pose_f =
            resolve_actor_sprite_frame(&anim, Direction::Down, false, None, true, Some(1), 0)
                .expect("pose frame");
        assert_ne!(
            default_f.x, pose_f.x,
            "pose_override must select another frame"
        );

        let anim_f =
            resolve_actor_sprite_frame(&anim, Direction::Down, false, Some(1), false, None, 100)
                .expect("non-looping anim frame");
        assert_eq!(anim_f.x, 32);
    }

    #[test]
    fn palette_override_and_priority_band_produce_distinct_results() {
        let pal = PaletteDef {
            id: "pal".to_string(),
            colors: vec![
                Rgba8 {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 0,
                },
                Rgba8 {
                    r: 200,
                    g: 200,
                    b: 200,
                    a: 255,
                },
            ],
            cycles: Vec::new(),
            keyframes: Vec::new(),
            reset_on_map_enter: false,
        };
        let shifted = apply_actor_palette_override(Some(&pal), Some(2), 0).expect("shifted pal");
        assert_ne!(shifted.colors[1], pal.colors[1]);
        assert!(actor_priority_band(0x04) < actor_priority_band(0x00));
        assert!(actor_priority_band(0x00) < actor_priority_band(0x08));
        assert!(actor_priority_band(0x08) < actor_priority_band(0x11));
        assert!(actor_priority_band(0x11) < actor_priority_band(0x26));
        assert_eq!(actor_priority_band(0x26), actor_priority_band(0x84));
        assert!(actor_priority_band(0x26) < actor_priority_band(0x22));
        assert_eq!(
            actor_priority_band(0x22),
            actor_priority_band(DEFAULT_ACTOR_SPRITE_PRIORITY)
        );
        assert!(actor_priority_band(0x80) < actor_priority_band(0x2A));
        assert_eq!(actor_priority_band(0x2A), actor_priority_band(0x88));
        assert!(actor_priority_band(0x88) < actor_priority_band(0x37));
        assert!(actor_priority_band(0x37) < actor_priority_band(0x33));
        assert!(actor_priority_band(0x33) < actor_priority_band(0x3B));

        assert!(!actor_draws_above_high_bg(DEFAULT_ACTOR_SPRITE_PRIORITY));
        assert!(!actor_draws_above_high_bg(0x22));
        assert!(!actor_draws_above_high_bg(0x88));
        assert!(actor_draws_above_high_bg(0x37));
        assert!(actor_draws_above_high_bg(0x33));
        assert!(actor_draws_above_high_bg(0x3B));

        let default_z = ACTOR_BASE_Z + actor_priority_z_offset(DEFAULT_ACTOR_SPRITE_PRIORITY);
        let front_2a_z = ACTOR_BASE_Z + actor_priority_z_offset(0x2A);
        let front_88_z = ACTOR_BASE_Z + actor_priority_z_offset(0x88);
        assert!((default_z - ACTOR_BASE_Z).abs() < 1e-6);
        assert!(ACTOR_BASE_Z + actor_priority_z_offset(0x04) > 9.5);
        assert!(default_z < FOLLOWER_Z && FOLLOWER_Z < PLAYER_Z);
        assert!(front_2a_z > PLAYER_Z && front_88_z > PLAYER_Z);
        assert!(front_88_z < 15.0);
        assert!(ACTOR_BASE_Z + actor_priority_z_offset(0x37) > 19.5);
        assert!(ACTOR_BASE_Z + actor_priority_z_offset(0x3B) < 30.0);
    }
}
