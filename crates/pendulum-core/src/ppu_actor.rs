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

/// Maps `ActorState::sprite_priority` (`0` = default normal layer, `1` = behind normal actors,
/// `2..=0x3F` = above normal actors/player, `0x40..=0xFF` = topmost sprite layer) into a
/// deterministic draw-order band (`0..=3`).
#[must_use]
pub const fn actor_priority_band(priority: u8) -> u8 {
    match priority {
        1 => 0,
        0 => 1,
        2..=0x3F => 2,
        _ => 3,
    }
}

/// Returns the Bevy Z-layer offset corresponding to [`actor_priority_band`], staying within
/// the actor/player Z band (`11.5..=13.6`) between background (`<= 10`) and foreground (`>= 15`).
#[must_use]
pub const fn actor_priority_z_offset(priority: u8) -> f32 {
    match actor_priority_band(priority) {
        0 => -0.5,
        1 => 0.0,
        2 => 1.2,
        _ => 1.6,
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
        assert!(actor_priority_band(1) < actor_priority_band(0));
        assert!(actor_priority_band(0) < actor_priority_band(51));
        assert!(actor_priority_band(51) < actor_priority_band(64));
    }
}
