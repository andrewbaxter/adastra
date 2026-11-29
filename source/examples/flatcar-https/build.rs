use std::path::PathBuf;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let source = adastra_exterra::ProviderSource::new("hashicorp/google", "8.12.0").unwrap();
    let types =
        [
            "google_certificate_manager_certificate",
            "google_certificate_manager_certificate_map",
            "google_certificate_manager_certificate_map_entry",
            "google_certificate_manager_dns_authorization",
            "google_compute_backend_service",
            "google_compute_firewall",
            "google_compute_global_address",
            "google_compute_global_forwarding_rule",
            "google_compute_health_check",
            "google_compute_instance",
            "google_compute_instance_group",
            "google_compute_target_https_proxy",
            "google_compute_url_map",
            "google_dns_record_set",
            "google_project_service",
        ];
    let rt = tokio::runtime::Runtime::new().unwrap();
    let descs = rt.block_on(adastra_exterra::fetch::describe(&source, &types, &serde_json::json!({ }))).unwrap();
    let code = adastra_exterra::codegen::generate_all(&descs).unwrap();
    std::fs::write(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("google.rs"), code).unwrap();
}
