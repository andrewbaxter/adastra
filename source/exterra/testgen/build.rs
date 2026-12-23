use std::path::{
    Path,
    PathBuf,
};

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    println!("cargo::rerun-if-changed=../fixtures");
    println!("cargo::rerun-if-changed=terraform.tf.json");
    let descs: Vec<exterra_adastra::fixtures::ResourceDescription> =
        ["fake_db_instance", "null_resource"].map(|name| {
            let text = std::fs::read_to_string(Path::new("../fixtures").join(format!("{name}.json"))).unwrap();
            return serde_json::from_str(&text).unwrap();
        }).to_vec();
    let code = exterra_adastra::fixtures::generate_all(&descs.iter().map(|d| exterra_adastra::fixtures::Described {
        desc: d.clone(),
        fields: Default::default(),
    }).collect::<Vec<_>>(), Default::default()).unwrap();
    std::fs::create_dir_all(out.join("exterra_adastra")).unwrap();
    std::fs::write(out.join("exterra_adastra/fake.rs"), code).unwrap();
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string("terraform.tf.json").unwrap()).unwrap();
    let schemas = [exterra_adastra::fixtures::Schemas {
        module: "fake".to_string(),
        descs: descs,
    }];
    let migrated = exterra_adastra::fixtures::generate_migration(&schemas, Some(&config), None).unwrap();
    std::fs::write(out.join("migrated.rs"), migrated.code).unwrap();
}
