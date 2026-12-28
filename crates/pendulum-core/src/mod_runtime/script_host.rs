//! Typed `kit-script` host opcode enum and authoritative [`ScriptHost`]
//! implementation for Pendulum mod coroutines.

use std::collections::BTreeMap;

use kit_pack::manifest::PackId;
use kit_runtime::{CapabilitySet, CommandBuffer};
use kit_script::{ExecContext, HostStep, ScriptHost, ScriptVal};
use kit_state::{ModStateFile, StateKey};

use super::{CAP_MOD_STATE_CROSS_PACK, CAP_MOD_STATE_READ, PendulumModCommand};

/// Explicit typed host opcodes callable by `kit-script` coroutines running
/// alongside Pendulum's existing `.script` event system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendulumScriptOp {
    /// Queues an SFX cue ID (`arity = 1`: `[Str(sfx_id)]`).
    QueueSfx,
    /// Emits a dialogue/status notice (`arity = 1`: `[Str(text)]`).
    EmitNotice,
    /// Grants gold to the party (`arity = 1`: `[Int(amount)]`).
    GrantGold,
    /// Grants an item stack (`arity = 2`: `[Str(item_id), Int(count)]`).
    GrantItem,
    /// Suspends the coroutine until the host resumes `token` (`arity = 1`: `[Int(token)]`).
    WaitHostEvent,
    /// Returns the current 60Hz simulation tick (`arity = 0`).
    QueryTick,
}

/// Authoritative [`ScriptHost`] using the scheduler-supplied [`ExecContext`]
/// (`ctx.owner`, `ctx.layer`, `ctx.coroutine`) so mixed-owner coroutines cannot
/// spoof capabilities or `<pack_id>:` state namespaces.
pub struct PendulumScriptHost<'a> {
    grants: &'a BTreeMap<PackId, CapabilitySet>,
    mod_state: &'a ModStateFile,
    commands: &'a mut CommandBuffer<PendulumModCommand>,
    sim_tick: u64,
}

impl<'a> PendulumScriptHost<'a> {
    pub(crate) fn new(
        grants: &'a BTreeMap<PackId, CapabilitySet>,
        mod_state: &'a ModStateFile,
        commands: &'a mut CommandBuffer<PendulumModCommand>,
        sim_tick: u64,
    ) -> Self {
        Self {
            grants,
            mod_state,
            commands,
            sim_tick,
        }
    }

    fn caps_for(&self, pack: &PackId) -> CapabilitySet {
        self.grants.get(pack).cloned().unwrap_or_default()
    }

    fn authorize_read_key(&self, ctx: &ExecContext<'_>, key: &str) -> Result<StateKey, String> {
        let caps = self.caps_for(ctx.owner);
        if !caps.contains(CAP_MOD_STATE_READ) {
            return Err(format!(
                "pack `{}` lacks required capability `{CAP_MOD_STATE_READ}`",
                ctx.owner
            ));
        }
        let parsed =
            StateKey::parse(key).map_err(|err| format!("invalid state key `{key}`: {err}"))?;
        if parsed.pack_id() != ctx.owner.as_str() && !caps.contains(CAP_MOD_STATE_CROSS_PACK) {
            return Err(format!(
                "pack `{}` cannot read foreign state namespace `{}` (`{key}`)",
                ctx.owner,
                parsed.pack_id()
            ));
        }
        Ok(parsed)
    }
}

impl ScriptHost<PendulumScriptOp> for PendulumScriptHost<'_> {
    fn exec(
        &mut self,
        ctx: &ExecContext<'_>,
        op: &PendulumScriptOp,
        args: &[ScriptVal],
    ) -> Result<HostStep, String> {
        let caps = self.caps_for(ctx.owner);
        match op {
            PendulumScriptOp::QueueSfx => {
                let sfx_id = args
                    .first()
                    .and_then(ScriptVal::as_str)
                    .ok_or_else(|| "QueueSfx expects a string sfx_id argument".to_owned())?;
                self.commands
                    .push(
                        ctx.layer,
                        ctx.owner,
                        &caps,
                        PendulumModCommand::QueueSfx {
                            sfx_id: sfx_id.to_owned(),
                        },
                    )
                    .map_err(|err| err.to_string())?;
                Ok(HostStep::Return(ScriptVal::Unit))
            }
            PendulumScriptOp::EmitNotice => {
                let text = args
                    .first()
                    .and_then(ScriptVal::as_str)
                    .ok_or_else(|| "EmitNotice expects a string text argument".to_owned())?;
                self.commands
                    .push(
                        ctx.layer,
                        ctx.owner,
                        &caps,
                        PendulumModCommand::EmitNotice {
                            text: text.to_owned(),
                        },
                    )
                    .map_err(|err| err.to_string())?;
                Ok(HostStep::Return(ScriptVal::Unit))
            }
            PendulumScriptOp::GrantGold => {
                let raw = args
                    .first()
                    .and_then(ScriptVal::as_int)
                    .ok_or_else(|| "GrantGold expects an integer amount argument".to_owned())?;
                let amount = u32::try_from(raw)
                    .map_err(|_| format!("GrantGold amount {raw} out of u32 range"))?;
                self.commands
                    .push(
                        ctx.layer,
                        ctx.owner,
                        &caps,
                        PendulumModCommand::GrantGold { amount },
                    )
                    .map_err(|err| err.to_string())?;
                Ok(HostStep::Return(ScriptVal::Unit))
            }
            PendulumScriptOp::GrantItem => {
                let item_id = args
                    .first()
                    .and_then(ScriptVal::as_str)
                    .ok_or_else(|| "GrantItem expects (item_id: str, count: int)".to_owned())?;
                let raw_count = args
                    .get(1)
                    .and_then(ScriptVal::as_int)
                    .ok_or_else(|| "GrantItem expects (item_id: str, count: int)".to_owned())?;
                let count = u16::try_from(raw_count)
                    .map_err(|_| format!("GrantItem count {raw_count} out of u16 range"))?;
                self.commands
                    .push(
                        ctx.layer,
                        ctx.owner,
                        &caps,
                        PendulumModCommand::GrantItem {
                            item_id: item_id.to_owned(),
                            count,
                        },
                    )
                    .map_err(|err| err.to_string())?;
                Ok(HostStep::Return(ScriptVal::Unit))
            }
            PendulumScriptOp::WaitHostEvent => {
                let raw = args
                    .first()
                    .and_then(ScriptVal::as_int)
                    .ok_or_else(|| "WaitHostEvent expects an integer token argument".to_owned())?;
                let token = u64::try_from(raw)
                    .map_err(|_| format!("WaitHostEvent token {raw} must be non-negative"))?;
                Ok(HostStep::Yield { token })
            }
            PendulumScriptOp::QueryTick => {
                let tick = i64::try_from(self.sim_tick).unwrap_or(i64::MAX);
                Ok(HostStep::Return(ScriptVal::Int(tick)))
            }
        }
    }

    fn read_flag(&mut self, ctx: &ExecContext<'_>, key: &str) -> Result<bool, String> {
        let parsed = self.authorize_read_key(ctx, key)?;
        Ok(self.mod_state.flag(&parsed))
    }

    fn write_flag(&mut self, ctx: &ExecContext<'_>, key: &str, value: bool) -> Result<(), String> {
        let caps = self.caps_for(ctx.owner);
        self.commands
            .push(
                ctx.layer,
                ctx.owner,
                &caps,
                PendulumModCommand::SetFlag {
                    key: key.to_owned(),
                    value,
                },
            )
            .map_err(|err| err.to_string())
    }

    fn read_var(&mut self, ctx: &ExecContext<'_>, key: &str) -> Result<i64, String> {
        let parsed = self.authorize_read_key(ctx, key)?;
        Ok(self.mod_state.var(&parsed))
    }

    fn write_var(&mut self, ctx: &ExecContext<'_>, key: &str, value: i64) -> Result<(), String> {
        let caps = self.caps_for(ctx.owner);
        self.commands
            .push(
                ctx.layer,
                ctx.owner,
                &caps,
                PendulumModCommand::SetVar {
                    key: key.to_owned(),
                    value,
                },
            )
            .map_err(|err| err.to_string())
    }
}
