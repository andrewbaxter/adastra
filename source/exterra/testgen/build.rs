use std::path::{
    Path,
    PathBuf,
};

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    println!("cargo::rerun-if-changed=../fixtures");
    println!("cargo::rerun-if-changed=terraform.tf.json");
    let descs: Vec<adastra_exterra::ResourceDescription> = ["fake_db_instance", "null_resource"].map(|name| {
        let text = std::fs::read_to_string(Path::new("../fixtures").join(format!("{name}.json"))).unwrap();
        return serde_json::from_str(&text).unwrap();
    }).to_vec();
    let code = adastra_exterra::codegen::generate_all(&descs).unwrap();
    std::fs::write(out.join("generated.rs"), &code).unwrap();
    std::fs::write(out.join("fake.rs"), code).unwrap();
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string("terraform.tf.json").unwrap()).unwrap();
    let schemas = [adastra_exterra::migrate::Schemas {
        module: "fake".to_string(),
        descs: descs,
    }];
    let migrated = adastra_exterra::migrate::generate(&schemas, Some(&config), None).unwrap();
    std::fs::write(out.join("migrated.rs"), migrated.code).unwrap();
}
