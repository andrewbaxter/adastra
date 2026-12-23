use {
    exterra_adastra::{
        generate,
        generate::{
            Generate,
            Provider,
            Resource,
        },
    },
    std::path::Path,
};

fn main() {
    generate(Generate {
        binary: Path::new("../providers/google"),
        id: "google",
        provider: Provider {
            include: Some(&["project", "region"]),
            ..Default::default()
        },
        resources: &[Resource {
            id: "google_compute_image",
            include: Some(&["family", "project", "raw_disk.source"]),
            ..Default::default()
        }, Resource {
            id: "google_storage_bucket",
            include: Some(&["force_destroy", "project", "uniform_bucket_level_access"]),
            ..Default::default()
        }, Resource {
            id: "google_storage_bucket_object",
            include: Some(&["source"]),
            ..Default::default()
        }],
    }).unwrap();
}
