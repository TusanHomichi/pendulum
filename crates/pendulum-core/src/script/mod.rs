mod parser;
mod stmt;
#[cfg(test)]
mod tests;
mod tokens;

use std::collections::BTreeMap;
use std::path::Path;

use thiserror::Error;

use crate::diagnostics::Diagnostic;

pub(crate) use parser::parse_spanned_with_diagnostics;
pub use parser::parse_with_diagnostics;
#[cfg(test)]
pub(crate) use parser::{KNOWN_CONDITIONS, KNOWN_SCRIPT_INPUTS};
#[cfg(test)]
pub(crate) use stmt::KNOWN_COMMANDS;

/// Event trigger category matching Pendulum's cooperative actor script model.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ScriptHandlerKind {
    NewGame,
    EnterRow(u16),
    Init,
    Activate,
    Touch,
    Custom(String),
}

impl ScriptHandlerKind {
    /// Scope map-relative operations to the maps that can trigger this handler.
    /// Custom events have no narrower target than the script itself.
    pub(crate) fn applies_to(&self, target: &str, map: &pendulum_schema::MapDef) -> bool {
        match self {
            Self::Init | Self::NewGame | Self::EnterRow(_) => map.id == target,
            Self::Activate | Self::Touch => map.actors.iter().any(|actor| actor.id == target),
            Self::Custom(_) => true,
        }
    }
}

/// A rectangular copy in map cells. A save replays the same operation as a script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AppliedTileCopy {
    pub src_x: u16,
    pub src_y: u16,
    pub width: u16,
    pub height: u16,
    pub dst_x: u16,
    pub dst_y: u16,
    pub mask: u8,
}

impl AppliedTileCopy {
    pub(crate) const fn is_noop(self) -> bool {
        self.src_x == self.dst_x && self.src_y == self.dst_y
    }
}

/// Comparison operator used by `var(...)` and `var_cmp(...)` conditions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarCompareOp {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    BitAnd,
    BitOr,
}

impl VarCompareOp {
    pub fn from_symbol(symbol: &str) -> Option<Self> {
        match symbol {
            "==" => Some(Self::Eq),
            "!=" => Some(Self::Ne),
            "<" => Some(Self::Lt),
            ">" => Some(Self::Gt),
            "<=" => Some(Self::Le),
            ">=" => Some(Self::Ge),
            "&" => Some(Self::BitAnd),
            "|" => Some(Self::BitOr),
            _ => None,
        }
    }

    pub const fn symbol(self) -> &'static str {
        match self {
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Gt => ">",
            Self::Le => "<=",
            Self::Ge => ">=",
            Self::BitAnd => "&",
            Self::BitOr => "|",
        }
    }

    pub const fn eval(self, lhs: u16, rhs: u16) -> bool {
        match self {
            Self::Eq => lhs == rhs,
            Self::Ne => lhs != rhs,
            Self::Lt => lhs < rhs,
            Self::Gt => lhs > rhs,
            Self::Le => lhs <= rhs,
            Self::Ge => lhs >= rhs,
            Self::BitAnd => (lhs & rhs) != 0,
            Self::BitOr => (lhs | rhs) != 0,
        }
    }
}

/// Conditional predicate evaluated by `.script` `if` statements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptCondition {
    Flag(String),
    Var {
        name: String,
        op: VarCompareOp,
        value: u16,
    },
    VarCmp {
        lhs: String,
        op: VarCompareOp,
        rhs: String,
    },
    HasItem {
        item_id: String,
        min_count: u16,
    },
    InParty(String),
    HasGold(u32),
    Era(String),
    ActorActive(String),
    ActorNear(String),
    InputHeld(String),
    InputPressed(String),
}

/// One selectable branch inside a `choice("dialogue_id") { ... }` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptChoiceOption {
    pub label: String,
    pub ops: Vec<ScriptOp>,
}

/// One map actor eligible to join a field encounter, with its decoded battle slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldEnemy {
    pub actor_id: String,
    pub enemy_id: String,
    pub slot: u8,
}

/// Deterministic VM instruction compiled from a human-readable `.script` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptOp {
    Say {
        dialogue_id: String,
    },
    Choice {
        dialogue_id: String,
        options: Vec<ScriptChoiceOption>,
    },
    SetFlag {
        flag: String,
        value: bool,
    },
    SetVar {
        name: String,
        value: u16,
    },
    AddVar {
        name: String,
        delta: u16,
    },
    SubVar {
        name: String,
        delta: u16,
    },
    CopyVar {
        dst: String,
        src: String,
    },
    SetBits {
        name: String,
        mask: u16,
    },
    ClearBits {
        name: String,
        mask: u16,
    },
    AddVarVar {
        dst: String,
        src: String,
    },
    SubVarVar {
        dst: String,
        src: String,
    },
    AndVar {
        name: String,
        mask: u16,
    },
    XorVar {
        name: String,
        mask: u16,
    },
    ShrVar {
        name: String,
        shift: u8,
    },
    RandomVar {
        name: String,
    },
    GetActorPos {
        actor_id: String,
        dst_x: String,
        dst_y: String,
    },
    GetPlayerPos {
        dst_x: String,
        dst_y: String,
    },
    GetActorFacing {
        actor_id: String,
        dst: String,
    },
    GetPlayerFacing {
        dst: String,
    },
    GiveItem {
        item_id: String,
        count: u16,
    },
    GiveItemVar {
        var_name: String,
    },
    EquipItem {
        character_id: String,
        item_id: String,
    },
    TakeItem {
        item_id: String,
        count: u16,
    },
    CountItem {
        item_id: String,
        dst_var: String,
    },
    GiveGold {
        amount: u32,
    },
    TakeGold {
        amount: u32,
    },
    Warp {
        map_id: String,
        spawn_id: String,
    },
    PlayMusic {
        track_id: String,
    },
    StopMusic,
    SetMusicVolume {
        volume_pct: u8,
        ticks: u16,
    },
    PlaySfx {
        sfx_id: String,
    },
    Wait {
        ticks: u16,
    },
    MoveActor {
        actor_id: String,
        tile_x: u16,
        tile_y: u16,
        speed_subpx: u16,
    },
    MovePlayer {
        tile_x: u16,
        tile_y: u16,
        speed_subpx: u16,
    },
    FaceActor {
        actor_id: String,
        facing: String,
    },
    FacePlayer {
        facing: String,
    },
    SetActorVisible {
        actor_id: String,
        visible: bool,
    },
    SetActorSprite {
        actor_id: String,
        sprite_id: String,
    },
    SetActorSolid {
        actor_id: String,
        solid: bool,
    },
    PlayActorAnim {
        actor_id: String,
        anim_id: u8,
        looping: bool,
    },
    SetActorPose {
        actor_id: String,
        pose_id: u8,
    },
    ResetActorAnim {
        actor_id: String,
    },
    SetActorPriority {
        actor_id: String,
        priority: u8,
    },
    SetActorPalette {
        actor_id: String,
        palette_slot: u8,
    },
    SetActorSpeedVar {
        actor_id: String,
        var_name: String,
    },
    FaceActorPlayer {
        actor_id: String,
    },
    FaceActorActor {
        actor_id: String,
        target_actor_id: String,
    },
    MoveActorVector {
        actor_id: String,
        angle: u8,
        steps: u8,
        speed_subpx: u16,
    },
    MovePlayerVector {
        angle: u8,
        steps: u8,
        speed_subpx: u16,
    },
    MoveActorToActor {
        actor_id: String,
        target_actor_id: String,
        speed_subpx: u16,
    },
    MoveActorToPlayer {
        actor_id: String,
        speed_subpx: u16,
    },
    MoveActorVars {
        actor_id: String,
        x_var: String,
        y_var: String,
        speed_subpx: u16,
    },
    RegroupParty,
    /// Copy a rectangular region `(src_x..src_x+width, src_y..src_y+height)` to
    /// `(dst_x, dst_y)` in backing-canvas copy-cell units across `mask` (`1..=15`:
    /// `1=bg1`, `2=bg2`, `4=bg3`, `8=collision`) using in-place row-major order.
    CopyTiles(AppliedTileCopy),
    CameraPan {
        tile_x: u16,
        tile_y: u16,
        ticks: u16,
    },
    /// Position the top-left of the logical frame at a tile boundary.
    ///
    /// When `ticks` is `None`, pans each axis independently at `1 px/tick` (`$C0:91AC`).
    /// When `ticks` is `Some(0)`, snaps immediately; `Some(n)` interpolates over `n` ticks.
    CameraScroll {
        tile_x: u16,
        tile_y: u16,
        ticks: Option<u16>,
    },
    CameraReset {
        ticks: u16,
    },
    FadeScreen {
        alpha_pct: u8,
        ticks: u16,
        color: [u8; 3],
    },
    ScreenShake {
        intensity_px: u8,
        ticks: u16,
    },
    PortalEffect {
        ticks: u16,
    },
    AddParty {
        character_id: String,
    },
    RemoveParty {
        character_id: String,
    },
    SetPartyLeader {
        character_id: String,
    },
    HealParty,
    HealPartyHp,
    HealPartyMp,
    SetEra {
        era_id: String,
    },
    TravelEra {
        era_id: String,
        spawn_id: Option<String>,
    },
    StartBattle {
        encounter_id: String,
        enemies: Vec<String>,
    },
    StartFieldBattle {
        encounter_id: String,
        /// In priority order. Distinct actors can compete for the same slot.
        candidates: Vec<FieldEnemy>,
        /// Optional variable assigned the `$FD:AAB0` removed-slot bitmask on battle exit
        /// (victory, flee, or defeat).
        removed_slots: Option<String>,
    },
    StartMinigame {
        minigame_id: String,
    },
    OpenShop {
        shop_id: String,
    },
    OpenPartySwitch,
    OpenSaveMenu,
    RenameCharacter {
        character_id: String,
    },
    RenameVehicle,
    TriggerEnding {
        ending_id: Option<String>,
    },
    BoardVehicle,
    If {
        condition: ScriptCondition,
        negated: bool,
        then_ops: Vec<ScriptOp>,
        else_ops: Vec<ScriptOp>,
    },
}

/// 1-based UTF-8 character span inside a `.script` source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptSpan {
    pub line: usize,
    pub column: usize,
    pub len: usize,
}

/// Parsed `.script` AST operation retaining source spans for statement and arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SpannedOpKind {
    Leaf(ScriptOp),
    Choice {
        dialogue_id: String,
        options: Vec<(String, Vec<SpannedScriptOp>)>,
    },
    If {
        condition: ScriptCondition,
        negated: bool,
        then_ops: Vec<SpannedScriptOp>,
        else_ops: Vec<SpannedScriptOp>,
    },
}

/// Spanned operation produced alongside [`ScriptProgram`] for cross-reference diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpannedScriptOp {
    pub(crate) kind: SpannedOpKind,
    pub(crate) span: ScriptSpan,
    pub(crate) arg_spans: Vec<ScriptSpan>,
}

/// Parsed handler declaration target and source span for cross-reference validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpannedHandlerTarget {
    pub(crate) kind: ScriptHandlerKind,
    pub(crate) target: String,
    pub(crate) span: ScriptSpan,
}

/// Compiled event script containing handlers keyed by `(kind, target_id)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptProgram {
    handlers: BTreeMap<(ScriptHandlerKind, String), Vec<ScriptOp>>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ScriptError {
    #[error("line {line}: {message}")]
    Syntax { line: usize, message: String },
}

impl ScriptProgram {
    pub fn handler(&self, kind: &ScriptHandlerKind, target: &str) -> Option<&[ScriptOp]> {
        self.handlers
            .get(&(kind.clone(), target.to_string()))
            .map(Vec::as_slice)
    }

    pub fn handlers(&self) -> &BTreeMap<(ScriptHandlerKind, String), Vec<ScriptOp>> {
        &self.handlers
    }

    /// Parses a `.script` source string, returning the first syntax error if invalid.
    pub fn parse(source: &str) -> Result<Self, ScriptError> {
        let (program, diagnostics) = parse_with_diagnostics(source, None);
        Self::from_diagnostics(program, &diagnostics)
    }

    /// Convert one parse to the boot result without consuming the diagnostics
    /// that the multi-error validator also needs.
    pub(crate) fn from_diagnostics(
        program: Option<Self>,
        diagnostics: &[Diagnostic],
    ) -> Result<Self, ScriptError> {
        if let Some(first_err) = diagnostics
            .iter()
            .find(|d| d.severity == crate::diagnostics::DiagnosticSeverity::Error)
        {
            return Err(ScriptError::Syntax {
                line: first_err.line.unwrap_or(1),
                message: first_err.message.clone(),
            });
        }
        Ok(program.unwrap_or_default())
    }

    /// Parses a `.script` file with multi-error recovery, returning all diagnostics with source spans.
    pub fn parse_with_diagnostics(
        source: &str,
        file: Option<&Path>,
    ) -> (Option<Self>, Vec<Diagnostic>) {
        parse_with_diagnostics(source, file)
    }
}
