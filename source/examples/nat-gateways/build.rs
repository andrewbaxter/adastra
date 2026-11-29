use std::path::PathBuf;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let source = adastra_exterra::ProviderSource::new("hashicorp/google", "8.12.0").unwrap();
    let types =
        [
            "google_compute_address",
            "google_compute_firewall",
            "google_compute_instance",
            "google_compute_network",
            "google_compute_route",
            "google_compute_subnetwork",
        ];
    let rt = tokio::runtime::Runtime::new().unwrap();
    let descs = rt.block_on(adastra_exterra::fetch::describe(&source, &types, &serde_json::json!({ }))).unwrap();
    let code = adastra_exterra::codegen::generate_all(&descs).unwrap();
    std::fs::write(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("google.rs"), code).unwrap();
}
