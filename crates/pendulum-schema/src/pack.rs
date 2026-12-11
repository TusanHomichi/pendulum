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

/// A decoded, validated Pendulum `mod.json`.
pub type PackManifest = kit_pack::PackManifest<PendulumExt>;

/// A `mod.json` as Pendulum's tools write it (the scaffolder and the base
/// pack exporter); reborn-kit reads and validates it into a
/// [`PackManifest`], so a field spelled wrong here fails at the first mount.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModFile {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub kind: kit_pack::PackKind,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Required packs and accepted versions (semver ranges).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub requires: std::collections::BTreeMap<String, String>,
    /// `{"pendulum": {...}}`; omitted when the block is empty.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub game: std::collections::BTreeMap<String, PendulumExt>,
}

impl ModFile {
    /// A `mod.json` at schema version 1 with no relations or game block.
    pub fn new(id: &str, name: &str, version: &str, kind: kit_pack::PackKind) -> Self {
        Self {
            schema_version: 1,
            id: id.to_owned(),
            name: name.to_owned(),
            version: version.to_owned(),
            kind,
            authors: Vec::new(),
            description: None,
            requires: std::collections::BTreeMap::new(),
            game: std::collections::BTreeMap::new(),
        }
    }

    /// The same file with Pendulum's game block.
    pub fn with_game(mut self, ext: PendulumExt) -> Self {
        if ext != PendulumExt::default() {
            self.game
                .insert(<PendulumExt as GameExt>::NAMESPACE.to_owned(), ext);
        }
        self
    }
}
