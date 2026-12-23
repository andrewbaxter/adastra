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
            id: "google_compute_address",
            include: Some(&["address", "project", "region"]),
            ..Default::default()
        }, Resource {
            id: "google_compute_firewall",
            include: Some(&["allow.protocol", "project", "source_ranges", "target_tags"]),
            ..Default::default()
        }, Resource {
            id: "google_compute_instance",
            include: Some(
                &[
                    "boot_disk.initialize_params.image",
                    "can_ip_forward",
                    "metadata_startup_script",
                    "network_interface.access_config.nat_ip",
                    "network_interface.subnetwork",
                    "project",
                    "self_link",
                    "tags",
                    "zone",
                ],
            ),
            ..Default::default()
        }, Resource {
            id: "google_compute_network",
            include: Some(&["auto_create_subnetworks", "project", "self_link"]),
            ..Default::default()
        }, Resource {
            id: "google_compute_route",
            include: Some(&["next_hop_instance", "priority", "project", "tags"]),
            ..Default::default()
        }, Resource {
            id: "google_compute_subnetwork",
            include: Some(&["ip_cidr_range", "project", "region", "self_link"]),
            ..Default::default()
        }],
    }).unwrap();
}
