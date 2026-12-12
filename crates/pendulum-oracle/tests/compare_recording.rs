#[test]
fn raw_memory_checks_empty_slots_and_clear_story_bits_but_json_can_be_partial() {
    use pendulum_oracle::checkpoint::compare_cartridge;
    use pendulum_oracle::{
        CheckpointDivergence as Diff, WRAM_DUMP_SIZE, compare_checkpoints, parse_wram_checkpoint,
    };
    let mut ram = vec![0; WRAM_DUMP_SIZE];
    ram[0x2980..0x2983].fill(0xff);
    let reference = parse_wram_checkpoint("sample", &ram).unwrap();
    let mut native = reference.clone();
    native.flags.insert("other".into(), true);
    assert!(compare_cartridge(reference.clone(), &native, Default::default()).is_clean());
    native.vars.insert("rom_7f01FF".into(), 128);
    native.flags.insert("rom_7f01FF_b7".into(), true);
    native.party.push("pc_0".into());
    native
        .characters
        .insert("custom".into(), Default::default());
    assert!(compare_checkpoints(&reference, &native, Default::default()).is_clean());
    let report = compare_cartridge(reference, &native, Default::default());
    assert!(matches!(
        &report.divergences[..],
        [
            Diff::StoryFlag {
                expected: false,
                actual: true,
                ..
            },
            Diff::StoryVar {
                expected: 0,
                actual: 128,
                ..
            },
            Diff::Party { .. },
            Diff::UnexpectedCharacter { .. }
        ]
    ));
}

#[test]
fn a_requested_recording_cannot_be_missing_or_have_an_implicit_source() {
    for mode in [
        vec![],
        vec!["--from-entry"],
        vec!["--states", "states"],
        vec!["--states", "states", "--from-entry"],
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_pendulum-oracle"))
            .args(["compare-recording", "--dir", "missing", "--tape", "missing"])
            .args(&mode)
            .arg("packs/sandbox")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).contains("cannot verify recording"),
            matches!(mode.len(), 1 | 2)
        );
    }
}

#[test]
#[ignore = "requires a private recording, native snapshots and a local pack"]
fn local_recording_matches_native_snapshots() {
    let path = |name| {
        std::path::PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("set {name}")))
    };
    let report = pendulum_oracle::capture::comparison::compare(
        &path("SNES_TAPE"),
        &path("PENDULUM_RECORDING"),
        pendulum_oracle::capture::comparison::Source::States(&path("PENDULUM_STATES")),
        &[path("PENDULUM_PACK")],
    )
    .unwrap();
    assert!(report.is_clean(), "{}", report.summary());
}

#[test]
fn one_changed_reference_byte_is_a_single_exact_stat_difference() {
    use pendulum_oracle::checkpoint::compare_cartridge;
    use pendulum_oracle::{CheckpointDivergence, WRAM_DUMP_SIZE, parse_wram_checkpoint};
    let mut ram = vec![0; WRAM_DUMP_SIZE];
    ram[0x2600 + 18] = 1;
    let native = parse_wram_checkpoint("before", &ram).unwrap();
    ram[0x2600 + 11] ^= 1;
    let altered = parse_wram_checkpoint("after", &ram).unwrap();
    let report = compare_cartridge(altered, &native, Default::default());
    assert!(matches!(
        &report.divergences[..],
        [CheckpointDivergence::CharacterField {
            field: "power",
            expected: 1,
            actual: Some(0),
            ..
        }]
    ));
}

#[test]
fn upper_case_addresses_compare_and_out_of_bank_values_fail() {
    use pendulum_oracle::checkpoint::compare_cartridge;
    use pendulum_oracle::{CheckpointDivergence, WRAM_DUMP_SIZE, parse_wram_checkpoint};
    let mut ram = vec![0; WRAM_DUMP_SIZE];
    ram[0x100ab] = 4;
    let reference = parse_wram_checkpoint("sample", &ram).unwrap();
    let mut native = reference.clone();
    native.vars.clear();
    native.flags.clear();
    native.vars.insert("rom_7f00AB".into(), 4);
    native.flags.insert("rom_7f00AB_b2".into(), true);
    assert!(compare_cartridge(reference.clone(), &native, Default::default()).is_clean());
    native.vars.insert("rom_7f0200".into(), 1);
    let report = compare_cartridge(reference, &native, Default::default());
    assert_eq!(report.divergences, [CheckpointDivergence::UnprojectedStory]);
}
