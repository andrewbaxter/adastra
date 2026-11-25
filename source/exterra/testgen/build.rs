use std::path::PathBuf;

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let mut descs = Vec::new();
    for name in ["null_resource", "fake_db"] {
        let path = format!("../fixtures/{name}.json");
        println!("cargo::rerun-if-changed={path}");
        let text = std::fs::read_to_string(&path).unwrap();
        descs.push(serde_json::from_str::<adastra_exterra::ResourceDescription>(&text).unwrap());
    }
    let code = adastra_exterra::codegen::generate_all(&descs, "test");
    std::fs::write(out.join("generated.rs"), code).unwrap();
}
