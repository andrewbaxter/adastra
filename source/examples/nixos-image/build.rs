use std::path::Path;

fn main() {
    let providers = Path::new("../providers");
    adastra_exterra::download(providers, &["hashicorp/google@8.12.0"]).unwrap();
    adastra_exterra::generate(
        providers,
        "hashicorp/google@8.12.0",
        &["google_compute_image", "google_storage_bucket", "google_storage_bucket_object"],
    ).unwrap();
}
