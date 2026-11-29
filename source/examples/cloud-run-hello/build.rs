use std::path::PathBuf;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let source = adastra_exterra::ProviderSource::new("hashicorp/google", "8.12.0").unwrap();
    let types =
        [
            "data.google_site_verification_token",
            "google_cloud_run_domain_mapping",
            "google_cloud_run_v2_service",
            "google_cloud_run_v2_service_iam_member",
            "google_dns_record_set",
            "google_project_service",
            "google_site_verification_web_resource",
        ];
    let rt = tokio::runtime::Runtime::new().unwrap();
    let descs = rt.block_on(adastra_exterra::fetch::describe(&source, &types, &serde_json::json!({ }))).unwrap();
    let code = adastra_exterra::codegen::generate_all(&descs).unwrap();
    std::fs::write(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("google.rs"), code).unwrap();
}
