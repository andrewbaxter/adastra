use std::path::{
    Path,
    PathBuf,
};
use adastra_exterra::ProviderSource;

fn main() {
    println!("cargo::rerun-if-changed=schemas");
    let source = ProviderSource::new("hashicorp/google", "8.12.0").unwrap();
    let config = serde_json::json!({ });
    let descs =
        adastra_exterra::fetch::describe(
            &source,
            &[
                "google_project_service",
                "google_cloud_run_v2_service",
                "google_cloud_run_v2_service_iam_member",
                "google_cloud_run_domain_mapping",
                "google_dns_record_set",
            ],
            &config,
            Some(Path::new("schemas")),
        ).unwrap();
    let code = adastra_exterra::codegen::generate_all(&descs, "google", &source, &config).unwrap();
    std::fs::write(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("google.rs"), code).unwrap();
}
