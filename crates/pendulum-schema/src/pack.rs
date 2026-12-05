use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Metadata describing a Pendulum content pack (`pack.json`).
///
/// Both a locally extracted `base` pack and third-party story/balance mods use
/// this exact schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PackManifest {
    /// Stable lowercase identifier for the pack (e.g. `"sandbox"`, `"base"`).
    pub id: String,
    /// Human-readable pack title displayed in the Mod Manager.
    pub name: String,
    /// Semantic version string for this pack.
    pub version: String,
    /// Pack author or contributor list.
    pub author: String,
    /// Short description shown in the launcher/mod list.
    #[serde(default)]
    pub description: String,
    /// Schema format version supported by this pack.
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// When `true`, mounting this pack drops any earlier packs (total conversion).
    #[serde(default)]
    pub replaces_base: bool,
    /// Pack IDs that must appear earlier in the load order.
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// Optional map ID where a new game starts when this pack defines a campaign.
    #[serde(default)]
    pub entry_map: Option<String>,
    /// Optional spawn point ID inside `entry_map`.
    #[serde(default)]
    pub entry_spawn: Option<String>,
}

const fn default_schema_version() -> u32 {
    1
}
