use std::fs;
use std::path::PathBuf;

use pendulum_audio::sandbox_synth::generate_sandbox_audio_files;

fn main() {
    let base_dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packs/sandbox/assets/audio");

    let files = generate_sandbox_audio_files();
    for (rel_path, bytes) in &files {
        let out_path = base_dir.join(rel_path);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).expect("create sandbox audio subdirectory");
        }
        fs::write(&out_path, bytes).expect("write generated sandbox audio file");
    }

    println!(
        "Generated {} original MIT audio files in {}",
        files.len(),
        base_dir.display()
    );
}
