use std::process::Command;

#[test]
fn help_lists_dev_hot_reload_and_packs_dir_flags() {
    let output = Command::new(env!("CARGO_BIN_EXE_pendulum"))
        .arg("--help")
        .output()
        .expect("run pendulum --help");
    assert!(
        output.status.success(),
        "pendulum --help failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("--dev"), "missing --dev in help:\n{stdout}");
    assert!(
        stdout.contains("--packs-dir"),
        "missing --packs-dir in help:\n{stdout}"
    );
    assert!(
        stdout.contains("--hide-status-banner"),
        "missing --hide-status-banner in help:\n{stdout}"
    );
    assert!(
        stdout.contains("inspect"),
        "missing inspect subcommand in help:\n{stdout}"
    );

    let validate_help = Command::new(env!("CARGO_BIN_EXE_pendulum"))
        .args(["validate", "--help"])
        .output()
        .expect("run pendulum validate --help");
    assert!(validate_help.status.success());
    let vstdout = String::from_utf8_lossy(&validate_help.stdout);
    assert!(
        vstdout.contains("--json"),
        "missing --json in validate --help:\n{vstdout}"
    );
}
