use kit_pack::manifest::GameExt;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Pendulum's block of a pack's `mod.json` (`"game": {"pendulum": {...}}`).
///
/// Everything else in `mod.json` (id, name, version, kind, relations) is
/// reborn-kit's [`kit_pack::PackManifest`]; this block only names where a
/// campaign starts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PendulumExt {
    /// Map ID where a new game starts when this pack defines a campaign.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_map: Option<String>,
    /// Spawn point ID inside `entry_map`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_spawn: Option<String>,
}

/// The entry point only places a new game: a save stores its own map and
/// position, so this block never changes what a save means and keeps the
/// kit's default (`affects_saves` false). The base root declares an entry
/// point too, and must keep the vanilla save folder.
impl GameExt for PendulumExt {
    const NAMESPACE: &'static str = "pendulum";
}

/// A decoded, validated, and serializable Pendulum `mod.json`.
pub type PackManifest = kit_pack::PackManifest<PendulumExt>;
