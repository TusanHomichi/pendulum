use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("schemas");
    std::fs::create_dir_all(&out_dir)?;

    for (filename, content) in pendulum_schema::generated_schemas() {
        let path = out_dir.join(filename);
        std::fs::write(&path, content)?;
        println!("wrote {}", path.display());
    }
    Ok(())
}
