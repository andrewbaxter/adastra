use std::path::Path;

fn main() {
    let providers = Path::new("../providers");
    adastra_exterra::download(providers, &["hashicorp/google@8.12.0"]).unwrap();
    adastra_exterra::generate(
        providers,
        "hashicorp/google@8.12.0",
        &[
            "google_compute_address",
            "google_compute_firewall",
            "google_compute_instance",
            "google_compute_network",
            "google_compute_route",
            "google_compute_subnetwork",
        ],
    ).unwrap();
}
