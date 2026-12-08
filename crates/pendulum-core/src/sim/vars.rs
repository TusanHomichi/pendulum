use std::collections::BTreeMap;

use super::WorldSim;

/// Parses a `rom_7fXXXX_bN` flag name into `(offset_in_7f, bit_index)`.
pub(crate) fn parse_rom_flag_name(name: &str) -> Option<(u16, u8)> {
    let rest = name.strip_prefix("rom_7f")?;
    let (hex_off, bit_str) = rest.split_once("_b")?;
    if hex_off.len() != 4 || bit_str.len() != 1 {
        return None;
    }
    let off = u16::from_str_radix(hex_off, 16).ok()?;
    let bit = bit_str.parse::<u8>().ok()?;
    (bit < 8).then_some((off, bit))
}

/// Parses a `rom_7fXXXX` variable name into `offset_in_7f`.
pub(crate) fn parse_rom_var_name(name: &str) -> Option<u16> {
    let hex_off = name.strip_prefix("rom_7f")?;
    if hex_off.len() != 4 || !hex_off.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(hex_off, 16).ok()
}

impl WorldSim {
    /// Returns the current unsigned 16-bit value of event variable `name` (defaults to `0`).
    pub fn var(&self, name: &str) -> u16 {
        self.vars.get(name).copied().unwrap_or(0)
    }

    /// Returns all currently non-zero event variables.
    pub fn vars(&self) -> &BTreeMap<String, u16> {
        &self.vars
    }

    /// Sets boolean flag `name`, keeping synchronized `rom_7fXXXX` byte bits consistent.
    pub fn set_flag_value(&mut self, name: &str, value: bool) {
        self.flags.insert(name.to_string(), value);
        if let Some((off, bit)) = parse_rom_flag_name(name) {
            let var_key = format!("rom_7f{off:04x}");
            let cur = self.vars.get(&var_key).copied().unwrap_or(0);
            let mask = 1u16 << bit;
            let next = if value { cur | mask } else { cur & !mask };
            if next == 0 {
                self.vars.remove(&var_key);
            } else {
                self.vars.insert(var_key, next);
            }
        }
    }

    /// Sets unsigned 16-bit event variable `name`, syncing low-byte bits into `rom_7fXXXX_bN` flags.
    pub fn set_var_value(&mut self, name: &str, value: u16) {
        if value == 0 {
            self.vars.remove(name);
        } else {
            self.vars.insert(name.to_string(), value);
        }
        if let Some(off) = parse_rom_var_name(name) {
            for bit in 0u8..8 {
                let flag_key = format!("rom_7f{off:04x}_b{bit}");
                let is_set = (value & (1u16 << bit)) != 0;
                if is_set {
                    self.flags.insert(flag_key, true);
                } else if self.flags.contains_key(&flag_key) {
                    self.flags.insert(flag_key, false);
                }
            }
        }
    }

    /// Reconciles `rom_7fXXXX_bN` boolean flags with `rom_7fXXXX` byte variables after loading state.
    pub(super) fn reconcile_rom_flags_and_vars(&mut self) {
        let rom_flags: Vec<(u16, u8, bool)> = self
            .flags
            .iter()
            .filter_map(|(k, &v)| parse_rom_flag_name(k).map(|(off, bit)| (off, bit, v)))
            .collect();
        for (off, bit, val) in rom_flags {
            if !val {
                continue;
            }
            let var_key = format!("rom_7f{off:04x}");
            let entry = self.vars.entry(var_key).or_insert(0);
            *entry |= 1u16 << bit;
        }

        let rom_vars: Vec<(u16, u16)> = self
            .vars
            .iter()
            .filter_map(|(k, &v)| parse_rom_var_name(k).map(|off| (off, v)))
            .collect();
        for (off, val) in rom_vars {
            for bit in 0u8..8 {
                if (val & (1u16 << bit)) != 0 {
                    self.flags.insert(format!("rom_7f{off:04x}_b{bit}"), true);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::script::ScriptProgram;
    use crate::sim::InputFrame;
    use crate::vfs::ContentStack;

    use super::*;

    #[test]
    fn script_vars_sync_with_rom_flags_and_round_trip_saves() {
        let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox");
        let mut db = ContentStack::mount([&pack])
            .expect("mount sandbox")
            .load_database()
            .expect("load sandbox");

        let script = ScriptProgram::parse(
            r#"
            handler init("clockwork_square") {
                if var("rom_7f0000", "<", 3) {
                    set_var("rom_7f0000", 3)
                    add_var("rom_7f02_0a", 5)
                    sub_var("rom_7f02_0a", 2)
                    copy_var("rom_7f02_0b", "rom_7f02_0a")
                    set_bits("rom_7f0140", 6)
                    clear_bits("rom_7f0140", 2)
                }
                if var_cmp("rom_7f02_0a", "==", "rom_7f02_0b") {
                    set_flag("rom_7f0140_b0", true)
                }
            }
            "#,
        )
        .expect("parse var script");
        db.scripts.insert("clockwork_square".to_string(), script);
        db.maps
            .get_mut("clockwork_square")
            .expect("entry map")
            .script = Some("clockwork_square".to_string());

        let mut sim = WorldSim::new(db).expect("boot sim");
        assert_eq!(sim.var("rom_7f0000"), 3);
        assert!(sim.flag("rom_7f0000_b0"));
        assert!(sim.flag("rom_7f0000_b1"));
        assert!(!sim.flag("rom_7f0000_b2"));
        assert_eq!(sim.var("rom_7f02_0a"), 3);
        assert_eq!(sim.var("rom_7f02_0b"), 3);
        // set_bits(6) -> 0b110, clear_bits(2) -> 0b100, set_flag(b0, true) -> 0b101 (5).
        assert_eq!(sim.var("rom_7f0140"), 5);
        assert!(sim.flag("rom_7f0140_b0"));
        assert!(!sim.flag("rom_7f0140_b1"));
        assert!(sim.flag("rom_7f0140_b2"));

        // Save round-trip preserves vars and synced flags.
        let save = sim.to_save_data();
        assert_eq!(save.vars.get("rom_7f0000"), Some(&3));
        assert_eq!(save.vars.get("rom_7f0140"), Some(&5));

        sim.set_var_value("rom_7f0000", 0);
        assert!(!sim.flag("rom_7f0000_b0"));
        assert_eq!(sim.var("rom_7f0000"), 0);

        sim.restore_save(&save).expect("restore save");
        sim.tick(InputFrame::default());
        assert_eq!(sim.var("rom_7f0000"), 3);
        assert!(sim.flag("rom_7f0000_b0"));
        assert_eq!(sim.var("rom_7f0140"), 5);
    }
}
