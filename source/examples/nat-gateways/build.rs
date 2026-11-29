use std::path::Path;

fn main() {
    exterra_adastra::generate(
        Path::new("../providers/google"),
        "google",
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
