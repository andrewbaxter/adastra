use std::path::{
    Path,
    PathBuf,
};

fn main() {
    println!("cargo::rerun-if-changed=schemas");
    let descs = adastra_exterra::read_descriptions(Path::new("schemas")).unwrap();
    let code = adastra_exterra::codegen::generate_all(&descs).unwrap();
    std::fs::write(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("google.rs"), code).unwrap();
}
