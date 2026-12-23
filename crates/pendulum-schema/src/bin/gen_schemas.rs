use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("schemas");
    for filename in pendulum_schema::schema_set().write(&out_dir)? {
        println!("wrote {}", out_dir.join(filename).display());
    }
    Ok(())
}
