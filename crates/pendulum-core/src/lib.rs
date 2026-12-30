pub mod battle;
pub mod diagnostics;
pub mod frame;
pub mod hdma;
pub mod inspect;
pub mod mod_runtime;
pub mod mode7;
pub mod ppu;
pub mod ppu_actor;
mod ppu_gpu;
mod ppu_overlay;
mod ppu_png;
pub mod presentation;
pub mod rules;
pub mod save_store;
pub mod scaffold;
pub mod script;
pub mod session;
pub mod sim;
pub mod tiled;
pub mod validate;
pub mod vfs;
mod vfs_validate;
mod vfs_validate_enemy;
pub mod viewport;
pub mod wasm_providers;

pub use battle::{
    ACTION_ANIM_TICKS, ATB_MAX, BATTLE_INTRO_TICKS, BattleCombatant, BattleError, BattleMenuFocus,
    BattleMode, BattlePhase, BattleRewards, BattleState, BattleTickOutcome, CombatantSide,
    DamagePopup, ElementalOutcome, POPUP_MAX_TICKS, PendingPartyAction, PopupKind,
    effective_character_stats, learned_single_techs, physical_attack_raw_damage,
    resolve_elemental_damage, status_short_label, tech_participant_mp_cost, unlocked_combo_techs,
};
pub use diagnostics::{Diagnostic, DiagnosticSeverity, ValidationReport, suggest_closest};
pub use frame::{FRAME_HEIGHT, FRAME_RGB24_LEN, FRAME_WIDTH, SoftwareFrameCompositor};
pub use hdma::{HdmaScanlineSample, SNES_SCANLINES, evaluate_hdma_scanline, sample_hdma_table};
pub use inspect::{
    DatabaseCounts, LayerInspection, PackStackInspection, SaveAffectingPack, SaveIsolationSummary,
    inspect_packs,
};
pub use kit_pack::{PackFingerprint, StackFingerprint};
pub use mod_runtime::{
    CAP_MOD_STATE_CROSS_PACK, CAP_MOD_STATE_READ, CAP_MOD_STATE_READ_ANY, CAP_MOD_STATE_WRITE,
    CAP_SIM_AUDIO, CAP_SIM_BATTLE, CAP_SIM_DIALOGUE, CAP_SIM_ECONOMY, CAP_SIM_FIELD,
    CAP_SIM_PROGRESSION, HOOK_BATTLE_DAMAGE, HOOK_BATTLE_START, HOOK_BATTLE_TURN,
    HOOK_BATTLE_VICTORY, HOOK_FIELD_TICK, HOOK_MAP_ENTER, HookDispatchError, HookDispatchOutcome,
    HookInstallError, ModRuntimeInitError, PROVIDER_AI_POLICY, PROVIDER_BATTLE_DAMAGE,
    PROVIDER_PROGRESSION, PROVIDER_PROGRESSION_EXP, PendulumHook, PendulumHookContext,
    PendulumHookEvent, PendulumModCommand, PendulumModRuntime, PendulumProvider,
    PendulumScriptHost, PendulumScriptOp, ProviderEvalOutcome, ProviderInstallError,
    PushCommandError, RuntimeCloneError, pendulum_host_capabilities, provider_matches_slot,
    required_hook_capability, required_provider_capability, required_provider_capability_for,
};
pub use mode7::{
    FLIGHT_TRANSITION_TICKS, FlightPhase, MODE7_CRAFT_SCREEN_V, Mode7Camera, OverworldFlightState,
    composite_mode7_ground_rgba, composite_mode7_ground_rgba_with_clocks, mode7_project_world,
    mode7_unproject_uv, rasterize_mode7_frame,
};
pub use ppu::{
    PpuPlaneBuffer, PpuPlaneFormat, TileSheet, TileSheetData, blend_pixel, eval_cycled_palette,
    half_add_rgb5, palette_cycle_signature, rasterize_map_planes, rasterize_map_planes_with_clocks,
    rasterize_sprite_sheet_rgba, render_portal_distortion_rgba, resolve_animated_tile,
    resolve_sprite_frame, tile_animation_signature, u8_to_rgb5,
};
pub use ppu_actor::{
    ACTOR_BASE_Z, DEFAULT_ACTOR_SPRITE_PRIORITY, FOLLOWER_Z, PLAYER_Z, actor_draws_above_high_bg,
    actor_oam_priority, actor_oam_queue, actor_palette_slot_tint, actor_priority_band,
    actor_priority_z_offset, apply_actor_palette_override, directional_clip_name,
    effective_actor_tint, resolve_actor_sprite_frame,
};
pub use ppu_gpu::{rasterize_map_planes_for_gpu, rasterize_map_planes_for_gpu_with_clocks};
pub use ppu_overlay::{
    OverlayPriorityLane, PpuOverlayPlane, composite_overlay_plane_rgba, eval_layer_drift_px,
    eval_overlay_scroll_px, map_tileset_bpps, rasterize_overlay_planes_for_gpu_with_clocks,
    rasterize_overlay_planes_with_clocks,
};
pub use ppu_png::decode_tile_sheet_png;
pub use presentation::{
    BUILTIN_BATTLE_EFFECT_WGSL, CompiledPresentation, DEFAULT_AUDIO_CUE_EXTENSIONS,
    HEADLESS_POST_CRT_FALLBACK_WGSL, PresentationIssue, ReadPackShader, SHADER_SLOT_BATTLE_EFFECT,
    SHADER_SLOT_POST_CRT, ShaderLoadError, ShaderLoadOutcome, compile_stack_presentation,
    load_stack_shader_overrides, pendulum_default_moddable_theme, pendulum_shader_slots,
    read_stack_shader_sources,
};
pub use rules::{
    CompiledRules, RULE_TABLE_AI_POLICY, RULE_TABLE_ELEMENTAL_MODIFIER_PCT, RulesIssue,
    SLOT_ATB_INCREMENT, SLOT_CRIT_DAMAGE, SLOT_EVADE_CHANCE_PCT, SLOT_EXP_FOR_NEXT_LEVEL,
    SLOT_PHYSICAL_DAMAGE, SLOT_TECH_HEAL, SLOT_TECH_MAGIC_DAMAGE, SLOT_TECH_PHYSICAL_DAMAGE,
    compile_stack_rules, formula_catalog, rule_table_signatures,
};
pub use save_store::{SAVE_SLOT_COUNT, SaveSlotSummary, SaveStore, SaveStoreError};
pub use scaffold::{
    ScaffoldError, ScaffoldOptions, ScaffoldOutcome, scaffold_pack, schema_mappings,
    vscode_settings_json,
};
pub use script::{
    ScriptChoiceOption, ScriptCondition, ScriptError, ScriptHandlerKind, ScriptOp, ScriptProgram,
    ScriptSpan, VarCompareOp,
};
pub use session::{
    GameOverOption, LoadSlotReturn, MAX_CHARACTER_NAME_LEN, NamingState, NamingTarget,
    SessionActionOutcome, SessionFrontDoor, SessionPhase, TitleOption,
};
pub use sim::{
    ActiveChoice, ActiveDialogue, ActiveEnding, ActiveMinigame, ActiveMode7Race, ActiveShop,
    ActiveTimedReflex, ActorState, AppliedTileCopy, COPYABLE_LAYER_NAMES, CREDITS_TICKS_PER_LINE,
    CameraOverride, CharacterStatusView, Direction, EndingPhase, EquipmentLoadout, EquipmentSlot,
    GameOverState, HotReloadRestore, HotReloadSnapshot, HotReloadTileEditPolicy, InputFrame,
    MAX_SAVED_TILE_COPIES, MinigameResult, PartyFollower, PartyVitals, RacePhase, ReflexJudgment,
    ReflexPhase, RpgActionError, SaveData, ScreenEffectState, SimError, SpecialScreen,
    TileCopyError, WindHazardState, WindPhase, WorldSim, validate_tile_copy_op_for_map,
};
pub use tiled::{
    TILED_FLIP_D, TILED_FLIP_H, TILED_FLIP_V, TiledError, TiledLayer, TiledLayerData, TiledMap,
    TiledObject, TiledProperty, TiledTileset, export_map_file_to_tmj, export_maps_dir_to_tmj,
    import_tmj_dir_to_maps, import_tmj_file_to_map, map_def_to_tiled, tiled_to_map_def,
    tiled_to_map_def_with_defaults,
};
pub use validate::{ValidatedMount, validate_and_mount, validate_packs, validate_plan};
pub use vfs::{
    BoundedPackSource, BoundedPlanError, ContentError, ContentStack, FoundPack, GameDatabase,
    MAX_PACK_ASSET_BYTES, MountedPack, PRESENTATION, PackSet, describe_adjustments, describe_plan,
    has_unreadable_packs, load_bounded_plan,
};
pub use viewport::{
    MAX_BOTTOM_BLANK_ROWS, ViewportMetrics, ViewportRect, clamp_camera,
    compute_local_bottom_blank_rows, compute_viewport, resolve_bottom_blank_rows,
};
pub use wasm_providers::{
    CAP_WASM_BATTLE, CAP_WASM_PROGRESSION, WASM_HOST_MODULE, WasmHostCtx, WasmProviderHandle,
    WasmProviderIssue, compile_stack_wasm_providers, pendulum_wasm_limits, pendulum_wasm_policy,
    required_wasm_provider_capability, validate_stack_wasm_providers,
};
