use std::path::Path;

fn main() {
    let providers = Path::new("../providers");
    adastra_exterra::download(providers, &["hashicorp/google@8.12.0"]).unwrap();
    adastra_exterra::generate(
        providers,
        "hashicorp/google@8.12.0",
        &[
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
        ],
    ).unwrap();
}
