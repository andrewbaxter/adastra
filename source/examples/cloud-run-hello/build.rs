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
            include: Some(&["project", "region", "scopes"]),
            ..Default::default()
        },
        resources: &[Resource {
            id: "data.google_site_verification_token",
            include: Some(&["token"]),
            ..Default::default()
        }, Resource {
            id: "google_cloud_run_domain_mapping",
            include: Some(&["metadata.namespace", "project", "status.resource_records.rrdata"]),
            ..Default::default()
        }, Resource {
            id: "google_cloud_run_v2_service",
            include: Some(&["deletion_protection", "ingress", "project", "template.containers.name"]),
            ..Default::default()
        }, Resource {
            id: "google_cloud_run_v2_service_iam_member",
            include: Some(&["location", "project"]),
            ..Default::default()
        }, Resource {
            id: "google_dns_record_set",
            include: Some(&["project", "rrdatas", "ttl"]),
            ..Default::default()
        }, Resource {
            id: "google_project_service",
            include: Some(&["disable_on_destroy", "project"]),
            ..Default::default()
        }, Resource {
            id: "google_site_verification_web_resource",
            include: Some(&[]),
            ..Default::default()
        }],
    }).unwrap();
}
