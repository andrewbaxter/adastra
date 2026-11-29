use std::path::Path;

fn main() {
    exterra_adastra::generate(
        Path::new("../providers/google"),
        "google",
        &["google_compute_image", "google_storage_bucket", "google_storage_bucket_object"],
    ).unwrap();
}
