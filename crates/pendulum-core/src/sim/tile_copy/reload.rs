use super::super::types::{spawn_pos_subpx, tile_center_subpx};
use super::{SaveData, SimError, TileCopyProvenance, WorldSim, validate_saved_tile_copies};

/// How live `copy_tiles` edits from the previous simulation are reconciled when
/// applying a [`HotReloadSnapshot`] onto a newly mounted pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotReloadTileEditPolicy {
    /// Active edits on the current map came solely from synchronous `init` (never
    /// `new_game`, interactive handlers, post-yield script ops, or non-`init`
    /// restored saves). Drop them during hot reload so the newly mounted pack's
    /// `init` handler is deliberately re-evaluated against the restored snapshot
    /// state.
    ReevaluateInit,
    /// Active edits include non-`init` mutations (`new_game`, interactive triggers,
    /// post-yield script ops, or restored save edits). Replay the active
    /// `map_tile_copies` sequence as a unit when it remains valid for the new map;
    /// discard it and fall back to the new pack's `init` only if remounting
    /// invalidates its coordinates or mask.
    PreserveActive,
}

/// Live simulation snapshot captured specifically for pack hot reload.
///
/// Unlike [`WorldSim::portable_save_data`], which always keeps exact active
/// `map_tile_copies` for durable disk save slots (including `new_game` and
/// one-shot `init` edits), a `HotReloadSnapshot` pairs that portable [`SaveData`]
/// with a [`HotReloadTileEditPolicy`] so [`WorldSim::restore_hot_reload_snapshot`]
/// can re-evaluate init-only map edits on remount without weakening real saves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotReloadSnapshot {
    pub save: SaveData,
    pub tile_edits: HotReloadTileEditPolicy,
}

/// Outcome of restoring a live [`HotReloadSnapshot`] into a freshly mounted
/// [`WorldSim`] during hot reload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotReloadRestore {
    pub state_preserved: bool,
    pub note: Option<String>,
}

impl WorldSim {
    /// Captures a live snapshot for pack hot reload.
    ///
    /// Keeps the portable [`SaveData`] intact while tagging whether active
    /// `copy_tiles` edits came strictly from synchronous `init`
    /// ([`HotReloadTileEditPolicy::ReevaluateInit`]) or include non-`init` edits
    /// ([`HotReloadTileEditPolicy::PreserveActive`]).
    #[must_use]
    pub fn hot_reload_snapshot(&self) -> HotReloadSnapshot {
        let tile_edits = match self.map_tile_copy_provenance {
            TileCopyProvenance::InitOnly => HotReloadTileEditPolicy::ReevaluateInit,
            TileCopyProvenance::IncludesNonInit => HotReloadTileEditPolicy::PreserveActive,
        };
        HotReloadSnapshot {
            save: self.portable_save_data(),
            tile_edits,
        }
    }

    /// Apply a live hot-reload snapshot to a freshly mounted world. A successful
    /// reload keeps the new database in place and runs the map's `init` handler
    /// against the snapshot's saved progression state (`flags`, `vars`, `party`,
    /// `inventory`, `gold`, and `era`). On incompatible state, returns the new
    /// pack's entry state with a reason.
    pub fn restore_hot_reload_snapshot(
        mut self,
        mut snapshot: HotReloadSnapshot,
    ) -> Result<(Self, HotReloadRestore), SimError> {
        let Some(map) = self.db.maps.get(&snapshot.save.map_id) else {
            return Ok((
                self,
                HotReloadRestore {
                    state_preserved: false,
                    note: Some(format!("map '{}' removed in reload", snapshot.save.map_id)),
                },
            ));
        };
        let discarded = match snapshot.tile_edits {
            HotReloadTileEditPolicy::ReevaluateInit => {
                snapshot.save.map_tile_copies.clear();
                false
            }
            HotReloadTileEditPolicy::PreserveActive => {
                let invalid = validate_saved_tile_copies(&snapshot.save, map).is_err();
                if invalid {
                    snapshot.save.map_tile_copies.clear();
                }
                invalid
            }
        };
        if let Err(err) = self.restore_save(&snapshot.save) {
            return self.reset_after_reload(format!("could not restore live save ({err})"));
        }
        let blocked = !self.can_stand(self.player_x_subpx, self.player_y_subpx);
        if blocked {
            let Some((x, y)) = self.recovery_position() else {
                return self.reset_after_reload(format!(
                    "no walkable tile on map '{}', reset to entry map",
                    snapshot.save.map_id
                ));
            };
            self.set_restored_position(x, y);
            self.rebuild_followers_snapped();
            self.init_wind_hazard_for_current_map();
        }
        let note = match (discarded, blocked) {
            (false, false) => None,
            (true, false) => Some("incompatible map edits discarded".to_owned()),
            (false, true) => Some("player repositioned to walkable tile".to_owned()),
            (true, true) => Some(
                "incompatible map edits discarded and player repositioned to walkable tile"
                    .to_owned(),
            ),
        };
        Ok((
            self,
            HotReloadRestore {
                state_preserved: true,
                note,
            },
        ))
    }

    fn reset_after_reload(self, reason: String) -> Result<(Self, HotReloadRestore), SimError> {
        Ok((
            Self::new(self.db)?,
            HotReloadRestore {
                state_preserved: false,
                note: Some(reason),
            },
        ))
    }

    fn can_stand(&self, x: i32, y: i32) -> bool {
        !self.is_map_blocked(x, y) && self.blocking_actor_at(x, y).is_none()
    }

    /// Check actual post-init collision and actor state. A vertex spawn
    /// occupies four tiles, including the tile above and to its left.
    fn recovery_position(&self) -> Option<(i32, i32)> {
        let map = self.current_map();
        let tile = i32::from(map.tile_size);
        let spawns = map.spawns.iter().map(|spawn| spawn_pos_subpx(spawn, tile));
        let centers = (0..map.height).flat_map(|y| {
            (0..map.width).map(move |x| {
                (
                    tile_center_subpx(i32::from(x), tile),
                    tile_center_subpx(i32::from(y), tile),
                )
            })
        });
        spawns.chain(centers).find(|&(x, y)| self.can_stand(x, y))
    }
}
