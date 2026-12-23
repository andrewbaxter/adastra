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
            include: Some(&["project", "zone"]),
            ..Default::default()
        },
        resources: &[Resource {
            id: "google_certificate_manager_certificate",
            include: Some(&["id", "managed.dns_authorizations", "managed.domains", "project"]),
            ..Default::default()
        }, Resource {
            id: "google_certificate_manager_certificate_map",
            include: Some(&["id", "project"]),
            ..Default::default()
        }, Resource {
            id: "google_certificate_manager_certificate_map_entry",
            include: Some(&["hostname", "project"]),
            ..Default::default()
        }, Resource {
            id: "google_certificate_manager_dns_authorization",
            include: Some(
                &["dns_resource_record.data", "dns_resource_record.name", "dns_resource_record.type", "id", "project"],
            ),
            ..Default::default()
        }, Resource {
            id: "google_compute_backend_service",
            include: Some(
                &[
                    "backend.group",
                    "connection_draining_timeout_sec",
                    "health_checks",
                    "id",
                    "load_balancing_scheme",
                    "port_name",
                    "project",
                    "protocol",
                ],
            ),
            ..Default::default()
        }, Resource {
            id: "google_compute_firewall",
            include: Some(&["allow.ports", "project", "source_ranges", "target_tags"]),
            ..Default::default()
        }, Resource {
            id: "google_compute_global_address",
            include: Some(&["address", "project"]),
            ..Default::default()
        }, Resource {
            id: "google_compute_global_forwarding_rule",
            include: Some(&["ip_address", "load_balancing_scheme", "port_range", "project", "target"]),
            ..Default::default()
        }, Resource {
            id: "google_compute_health_check",
            include: Some(&["http_health_check.port", "id", "project"]),
            ..Default::default()
        }, Resource {
            id: "google_compute_instance",
            include: Some(
                &[
                    "boot_disk.initialize_params.image",
                    "metadata",
                    "network_interface.access_config",
                    "network_interface.network",
                    "project",
                    "self_link",
                    "tags",
                    "zone",
                ],
            ),
            ..Default::default()
        }, Resource {
            id: "google_compute_instance_group",
            include: Some(&["instances", "named_port.name", "project", "self_link", "zone"]),
            ..Default::default()
        }, Resource {
            id: "google_compute_target_https_proxy",
            include: Some(&["certificate_map", "id", "project"]),
            ..Default::default()
        }, Resource {
            id: "google_compute_url_map",
            include: Some(&["default_service", "id", "project"]),
            ..Default::default()
        }, Resource {
            id: "google_dns_record_set",
            include: Some(&["project", "rrdatas", "ttl"]),
            ..Default::default()
        }, Resource {
            id: "google_project_service",
            include: Some(&["disable_on_destroy", "project"]),
            ..Default::default()
        }],
    }).unwrap();
}
