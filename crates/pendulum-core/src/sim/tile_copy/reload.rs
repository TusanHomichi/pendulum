use std::collections::BTreeMap;

use kit_state::ModStateFile;
use pendulum_schema::MapDef;

use crate::script::{ScriptHandlerKind, ScriptOp};
use crate::vfs::GameDatabase;

use super::super::types::{spawn_pos_subpx, tile_center_subpx};
use super::{SaveData, SimError, TileCopyProvenance, WorldSim, validate_saved_tile_copies};

fn map_init_ops<'a>(db: &'a GameDatabase, map_id: &str) -> Option<&'a [ScriptOp]> {
    let script_id = db.maps.get(map_id)?.script.as_deref()?;
    db.scripts
        .get(script_id)?
        .handler(&ScriptHandlerKind::Init, map_id)
}

/// Typed baseline captured under [`HotReloadTileEditPolicy::ReevaluateInit`] so
/// unchanged `init` reloads preserve one-shot/drifted `init` edits while any
/// altered or removed `init` program or changed progression gate re-evaluates.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InitReloadBaseline {
    map_id: String,
    init_ops: Option<Vec<ScriptOp>>,
    flags: BTreeMap<String, bool>,
    vars: BTreeMap<String, u16>,
    inventory: BTreeMap<String, u16>,
    party: Vec<String>,
    gold: u32,
    effective_era: Option<String>,
}

impl InitReloadBaseline {
    fn capture(sim: &WorldSim, save: &SaveData) -> Self {
        Self {
            map_id: save.map_id.clone(),
            init_ops: map_init_ops(&sim.db, &save.map_id).map(ToOwned::to_owned),
            flags: save.flags.clone(),
            vars: save.vars.clone(),
            inventory: save.inventory.clone(),
            party: save.party.clone(),
            gold: save.gold,
            effective_era: save
                .current_era
                .clone()
                .or_else(|| sim.db.maps.get(&save.map_id).and_then(|m| m.era.clone())),
        }
    }

    fn matches(&self, db: &GameDatabase, map: &MapDef, save: &SaveData) -> bool {
        let effective_era = save.current_era.as_deref().or(map.era.as_deref());
        self.map_id == save.map_id
            && self.init_ops.as_deref() == map_init_ops(db, &save.map_id)
            && self.flags == save.flags
            && self.vars == save.vars
            && self.inventory == save.inventory
            && self.party == save.party
            && self.gold == save.gold
            && self.effective_era.as_deref() == effective_era
    }
}

/// How live `copy_tiles` edits from the previous simulation are reconciled when
/// applying a [`HotReloadSnapshot`] onto a newly mounted pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotReloadTileEditPolicy {
    /// Active edits on the current map came solely from synchronous `init` (never
    /// `new_game`, interactive handlers, post-yield script ops, or non-`init`
    /// restored saves). Re-evaluate the newly mounted pack's `init` handler
    /// whenever the map's `init` program or progression gates changed; keep the
    /// captured `init` edits (such as one-shot conditional `init` bridges) when
    /// both are unchanged and the edits remain valid for the remounted map.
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
/// with a [`HotReloadTileEditPolicy`] (and typed `init` baseline when
/// `ReevaluateInit`) so [`WorldSim::restore_hot_reload_snapshot`] refreshes
/// altered `init` handlers while keeping unchanged one-shot `init` edits intact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotReloadSnapshot {
    pub save: SaveData,
    pub mod_state: ModStateFile,
    pub tile_edits: HotReloadTileEditPolicy,
    init_baseline: Option<InitReloadBaseline>,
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
        let mut save = self.portable_save_data();
        save.map_tick = self.map_tick;
        save.overlay_cam_delta_px = self.overlay_cam_delta_px;
        let tile_edits = match self.map_tile_copy_provenance {
            TileCopyProvenance::InitOnly => HotReloadTileEditPolicy::ReevaluateInit,
            TileCopyProvenance::IncludesNonInit => HotReloadTileEditPolicy::PreserveActive,
        };
        let init_baseline = (tile_edits == HotReloadTileEditPolicy::ReevaluateInit
            && !save.map_tile_copies.is_empty())
        .then(|| InitReloadBaseline::capture(self, &save));
        HotReloadSnapshot {
            save,
            mod_state: self.mod_state().clone(),
            tile_edits,
            init_baseline,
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
        // A one-shot init may already have set its own guard. Replaying a
        // saved edit is the only way to keep that guard from closing a bridge
        // during an unrelated reload. A changed handler gets a fresh run.
        let preserve_init = snapshot.tile_edits == HotReloadTileEditPolicy::ReevaluateInit
            && snapshot
                .init_baseline
                .as_ref()
                .is_some_and(|baseline| baseline.matches(&self.db, map, &snapshot.save));
        let replay =
            preserve_init || snapshot.tile_edits == HotReloadTileEditPolicy::PreserveActive;
        let discarded = replay && validate_saved_tile_copies(&snapshot.save, map).is_err();
        if !replay || discarded {
            snapshot.save.map_tile_copies.clear();
        }
        if let Err(err) = self.restore_save_with_mod_state(&snapshot.save, snapshot.mod_state) {
            return self.reset_after_reload(format!("could not restore live save ({err})"));
        }
        if preserve_init && !discarded {
            self.map_tile_copy_provenance = TileCopyProvenance::InitOnly;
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
            self.overlay_last_cam_px = self.logical_camera_top_left_px();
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

    fn reset_after_reload(mut self, reason: String) -> Result<(Self, HotReloadRestore), SimError> {
        let preserved_runtime = self.mod_runtime.take().map(|mut rt| {
            rt.reset_transient_state();
            *rt.mod_state_mut() = kit_state::ModStateFile::empty();
            rt
        });
        let mut fresh = Self::new(self.db)?;
        if let Some(rt) = preserved_runtime {
            fresh.attach_mod_runtime(*rt);
        }
        Ok((
            fresh,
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
