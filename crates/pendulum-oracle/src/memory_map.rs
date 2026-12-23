use pendulum_core::InputFrame;

use crate::bus::{JOY_A, JOY_B, JOY_DOWN, JOY_LEFT, JOY_RIGHT, JOY_UP, SnesBus};

/// Maps one core named story flag to its SNES address and bit index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagBinding {
    pub core_flag: String,
    pub snes_addr: u32,
    pub bit: u8,
}

impl FlagBinding {
    /// Creates a binding targeting a specific 24-bit SNES address and bit (`0..=7`).
    pub fn new(core_flag: impl Into<String>, snes_addr: u32, bit: u8) -> Self {
        Self {
            core_flag: core_flag.into(),
            snes_addr,
            bit,
        }
    }

    /// Parses an importer-style flag name (`rom_7fXXXX_bN`) into a [`FlagBinding`].
    pub fn from_rom_flag(core_flag: impl Into<String>, rom_flag: &str) -> Option<Self> {
        let (off, bit) = SnesBus::parse_rom_flag_name(rom_flag)?;
        Some(Self {
            core_flag: core_flag.into(),
            snes_addr: crate::bus::STORY_FLAGS_BASE + u32::from(off),
            bit,
        })
    }
}

/// Address mapping for comparing `WorldSim` player coordinates and flags against an oracle ROM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OracleMemoryMap {
    pub player_x_addr: u32,
    pub player_y_addr: u32,
    pub coord_subpx_scale: i32,
    pub flags: Vec<FlagBinding>,
}

/// WRAM mailbox layout used by headless battle-math oracle verification programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BattleMathMemoryMap {
    pub attacker_power_addr: u32,
    pub target_defense_addr: u32,
    pub element_code_addr: u32,
    pub affinity_code_addr: u32,
    pub target_protect_addr: u32,
    pub target_barrier_addr: u32,
    pub core_protected_addr: u32,
    pub trigger_flag_addr: u32,
    pub out_outcome_kind_addr: u32,
    /// 4-byte little-endian unsigned (`u32`) damage/heal output address.
    pub out_amount_addr: u32,
}

/// Encodes one deterministic core [`InputFrame`] into SNES `$4218/$4219` joypad bits.
pub fn input_frame_to_snes_joypad(input: InputFrame) -> u16 {
    let mut pad = 0u16;
    if input.move_x < 0 {
        pad |= JOY_LEFT;
    } else if input.move_x > 0 {
        pad |= JOY_RIGHT;
    }
    if input.move_y < 0 {
        pad |= JOY_UP;
    } else if input.move_y > 0 {
        pad |= JOY_DOWN;
    }
    if input.confirm_pressed {
        pad |= JOY_A;
    }
    if input.cancel_pressed {
        pad |= JOY_B;
    }
    pad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rom_flag_bindings_and_encodes_joypad_inputs() {
        let binding = FlagBinding::from_rom_flag("opened_gate", "rom_7f0010_b3").expect("parse");
        assert_eq!(binding.core_flag, "opened_gate");
        assert_eq!(binding.snes_addr, 0x7F_0010);
        assert_eq!(binding.bit, 3);
        assert!(FlagBinding::from_rom_flag("bad", "flag_foo").is_none());

        let joy = input_frame_to_snes_joypad(InputFrame {
            move_x: 1,
            move_y: -1,
            confirm_pressed: true,
            cancel_pressed: false,
            ..InputFrame::default()
        });
        assert_eq!(joy, JOY_RIGHT | JOY_UP | JOY_A);
    }
}
