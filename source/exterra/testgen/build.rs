use std::path::{
    Path,
    PathBuf,
};

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    println!("cargo::rerun-if-changed=../fixtures");
    let descs = adastra_exterra::read_descriptions(Path::new("../fixtures")).unwrap();
    let code = adastra_exterra::codegen::generate_all(&descs).unwrap();
    std::fs::write(out.join("generated.rs"), code).unwrap();
}
