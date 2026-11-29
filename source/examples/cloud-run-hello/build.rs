use std::path::Path;

fn main() {
    let providers = Path::new("../providers");
    adastra_exterra::download(providers, &["hashicorp/google@8.12.0"]).unwrap();
    adastra_exterra::generate(
        providers,
        "hashicorp/google@8.12.0",
        &[
            "data.google_site_verification_token",
            "google_cloud_run_domain_mapping",
            "google_cloud_run_v2_service",
            "google_cloud_run_v2_service_iam_member",
            "google_dns_record_set",
            "google_project_service",
            "google_site_verification_web_resource",
        ],
    ).unwrap();
}
