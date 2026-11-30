mod id {
    use adastra::NodeId;

    pub fn address() -> NodeId {
        return NodeId::new("5908263e-11b0-4baf-a089-bfb7c806a1c5");
    }

    pub fn instance() -> NodeId {
        return NodeId::new("c4d378fc-a658-4e41-b9e8-8dd908637628");
    }

    pub fn instance_group() -> NodeId {
        return NodeId::new("9925135c-ab70-459a-9603-fdb63022f403");
    }
}

#[cfg(test)]
mod tests {
    use {
        adastra::{
            ChangePolicy,
            Created,
            Graph,
            InstanceView,
            Json,
            Log,
            OpContext,
            OpError,
            Options,
            Registry,
            ResourceType,
            Schema,
            State,
            Value,
        },
        serde_json::json,
        std::sync::{
            Arc,
            Mutex,
        },
        super::id,
    };

    #[tokio::test]
    async fn a_new_config_replaces_the_vm_before_deleting_the_old_one() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let graph = super::graph("flatcar-a").unwrap();
        let mut registry = Registry::new();
        for def in &graph.nodes {
            if !registry.contains(&def.type_id) {
                registry.register_untyped(def.type_id.clone(), Mock { log: log.clone() }).unwrap();
            }
        }
        let options = Options {
            log: Log::silent(),
            ..Options::default()
        };
        let take = || std::mem::take(&mut *log.lock().unwrap());
        let (state, result) = adastra::apply_with(&graph, State::new(), &registry, &options).await.into_parts();
        result.unwrap();
        take();
        let (state, result) =
            adastra::apply_with(&super::graph("flatcar-b").unwrap(), state, &registry, &options).await.into_parts();
        result.unwrap();
        let replaced = take();
        assert_eq!(replaced.len(), 3, "{replaced:?}");
        assert!(replaced[0].starts_with(&format!("create {}", id::instance())), "{replaced:?}");
        assert_eq!(replaced[1], format!("update {}", id::instance_group()), "{replaced:?}");
        assert!(replaced[2].starts_with(&format!("delete {} {}-", id::instance(), id::instance())), "{replaced:?}");
        let (state, result) = adastra::apply_with(&Graph::new(), state, &registry, &options).await.into_parts();
        result.unwrap();
        assert!(state.nodes.is_empty());
    }

    struct Mock {
        log: Arc<Mutex<Vec<String>>>,
    }

    impl ResourceType for Mock {
        async fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
            let mut log = self.log.lock().unwrap();
            log.push(format!("create {}", ctx.node));
            let id = format!("{}-{}", ctx.node, log.len());
            let mut outputs = inputs.clone();
            outputs["id"] = json!(id);
            outputs["self_link"] = json!(id);
            outputs["address"] = json!(format!("203.0.113.{}", log.len()));
            outputs["dns_resource_record"] = json!([{
                "name": "_acme-challenge.hello.example.com.",
                "type": "CNAME",
                "data": "x.authorize.goog."
            }]);
            return Ok(Created {
                outputs: Value::from(outputs),
                provider_state: Value::Null,
            });
        }

        async fn delete(&self, ctx: &OpContext, instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
            self
                .log
                .lock()
                .unwrap()
                .push(format!("delete {} {}", ctx.node, instance.outputs["id"].as_str().unwrap()));
            return Ok(());
        }

        fn schema(&self) -> Schema {
            return Schema::new(ChangePolicy::Update);
        }

        async fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
            if instance.inputs.get("name") != inputs.get("name") {
                return Err(OpError::RequiresReplace("name".into()));
            }
            self.log.lock().unwrap().push(format!("update {}", ctx.node));
            let mut outputs = instance.outputs.clone();
            for (k, v) in inputs.as_object().unwrap() {
                outputs[k] = v.clone();
            }
            return Ok(Created {
                outputs: Value::from(outputs),
                provider_state: Value::Null,
            });
        }
    }
}

use {
    aargvark::vark,
    adastra::{
        EventRef,
        Field,
        Graph,
        NodeId,
        Options,
        Registry,
        StateStore,
        app::{
            Command,
            run,
        },
        inline,
        store::FileStore,
    },
    crate::google::{
        GoogleProviderFields,
        google_certificate_manager_certificate::{
            GoogleCertificateManagerCertificate,
            GoogleCertificateManagerCertificateInputsManagedInputFields,
        },
        google_certificate_manager_certificate_map::GoogleCertificateManagerCertificateMap,
        google_certificate_manager_certificate_map_entry::GoogleCertificateManagerCertificateMapEntry,
        google_certificate_manager_dns_authorization::GoogleCertificateManagerDnsAuthorization,
        google_compute_backend_service::{
            GoogleComputeBackendService,
            GoogleComputeBackendServiceInputsBackendInputFields,
        },
        google_compute_firewall::{
            GoogleComputeFirewall,
            GoogleComputeFirewallInputsAllowInputFields,
        },
        google_compute_global_address::GoogleComputeGlobalAddress,
        google_compute_global_forwarding_rule::GoogleComputeGlobalForwardingRule,
        google_compute_health_check::{
            GoogleComputeHealthCheck,
            GoogleComputeHealthCheckInputsHttpHealthCheckInputFields,
        },
        google_compute_instance::{
            GoogleComputeInstance,
            GoogleComputeInstanceInputsBootDiskInputFields,
            GoogleComputeInstanceInputsBootDiskInputInitializeParamsInputFields,
            GoogleComputeInstanceInputsNetworkInterfaceInputAccessConfigInputFields,
            GoogleComputeInstanceInputsNetworkInterfaceInputFields,
        },
        google_compute_instance_group::{
            GoogleComputeInstanceGroup,
            GoogleComputeInstanceGroupInputsNamedPortInputFields,
        },
        google_compute_target_https_proxy::GoogleComputeTargetHttpsProxy,
        google_compute_url_map::GoogleComputeUrlMap,
        google_dns_record_set::GoogleDnsRecordSet,
        google_project_service::GoogleProjectService,
    },
    exterra_adastra::Host,
    serde::Serialize,
    sha2::{
        Digest,
        Sha256,
    },
    std::path::Path,
};

exterra_adastra::import!(google);

const DNS_PROJECT: &str = "my-project";
const DNS_ZONE: &str = "my-zone";
const DOMAIN: &str = "hello.example.com";
const PROJECT: &str = "my-project";
const ZONE: &str = "us-central1-a";

fn graph(image: &str) -> Result<Graph, anyhow::Error> {
    let provider = GoogleProviderFields {
        project: PROJECT.into(),
        zone: ZONE.into(),
        ..Default::default()
    };
    let unit_sections: [(&str, &[(&str, &str)]); 3] =
        [
            (
                "Unit",
                &[("Description", "Hello world"), ("After", "docker.service"), ("Requires", "docker.service")],
            ),
            (
                "Service",
                &[
                    ("ExecStartPre", "-/usr/bin/docker rm --force hello"),
                    (
                        "ExecStart",
                        "/usr/bin/docker run --rm --name hello --publish 80:8080 us-docker.pkg.dev/cloudrun/container/hello",
                    ),
                    ("Restart", "always"),
                ],
            ),
            ("Install", &[("WantedBy", "multi-user.target")]),
        ];
    let ignition = serde_json::to_string(&Ignition {
        ignition: IgnitionVersion { version: "3.3.0" },
        systemd: Systemd { units: vec![Unit {
            name: "hello.service",
            enabled: true,
            contents: unit_sections.iter().map(|(section, entries)| {
                let lines: String = entries.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
                return format!("[{section}]\n{lines}");
            }).collect::<Vec<_>>().join("\n"),
        }] },
    })?;
    let machine: String =
        Sha256::digest(format!("{image}\n{ignition}")).iter().take(4).map(|b| format!("{b:02x}")).collect();
    let mut graph = Graph::new();
    let mut api = |service: &str| {
        return GoogleProjectService::new(
            NodeId::new("883dd501-0011-4be1-bde7-994f279832a5").child(service),
            format!("{service} API"),
            provider.clone(),
        )
            .project(PROJECT)
            .service(service)
            .disable_on_destroy(false)
            .build(&mut graph)
            .project();
    };
    let compute = api("compute.googleapis.com");
    let certificates = api("certificatemanager.googleapis.com");
    let address =
        GoogleComputeGlobalAddress::new(id::address(), "load balancer IP address", provider.clone())
            .project(compute.clone())
            .name("hello")
            .build(&mut graph);
    GoogleDnsRecordSet::new(
        NodeId::new("17c2db38-0dc8-4c35-8cd0-e621abee849d"),
        "DNS A record for the domain",
        provider.clone(),
    )
        .project(DNS_PROJECT)
        .managed_zone(DNS_ZONE)
        .name(format!("{DOMAIN}."))
        .type_("A")
        .ttl(300.0)
        .rrdatas(Field::list([address.address().required()]))
        .build(&mut graph);
    let authorization =
        GoogleCertificateManagerDnsAuthorization::new(
            NodeId::new("b0621a5d-2803-4435-99a5-c9183559f031"),
            "certificate DNS authorization",
            provider.clone(),
        )
            .project(certificates.clone())
            .name("hello")
            .domain(DOMAIN)
            .build(&mut graph);
    let challenge = authorization.dns_resource_record().get(0);
    GoogleDnsRecordSet::new(
        NodeId::new("e92626f2-1990-4bbe-bbda-dd923e617c06"),
        "DNS record for the ACME challenge",
        provider.clone(),
    )
        .project(DNS_PROJECT)
        .managed_zone(DNS_ZONE)
        .name(challenge.name())
        .type_(challenge.type_())
        .ttl(300.0)
        .rrdatas(Field::list([challenge.data()]))
        .build(&mut graph);
    let certificate =
        GoogleCertificateManagerCertificate::new(
            NodeId::new("fd9a46b0-fa0e-4918-b429-77865085561e"),
            "managed TLS certificate",
            provider.clone(),
        )
            .project(certificates.clone())
            .name("hello")
            .managed(Field::list([GoogleCertificateManagerCertificateInputsManagedInputFields {
                domains: Field::list([DOMAIN]).into(),
                dns_authorizations: Field::list([authorization.id().required()]).into(),
                ..Default::default()
            }]))
            .build(&mut graph);
    let map =
        GoogleCertificateManagerCertificateMap::new(
            NodeId::new("511cf456-5ea1-4970-88a8-7baa24797cdf"),
            "certificate map",
            provider.clone(),
        )
            .project(certificates.clone())
            .name("hello")
            .build(&mut graph);
    GoogleCertificateManagerCertificateMapEntry::new(
        NodeId::new("208a2c7c-5be5-4176-ac2e-70f2848310d9"),
        "certificate map entry for the domain",
        provider.clone(),
    )
        .project(certificates)
        .name("hello")
        .map(map.name())
        .hostname(DOMAIN)
        .certificates(Field::list([certificate.id().required()]))
        .build(&mut graph);
    let map_uri =
        inline!(
            &mut graph,
            NodeId::new("9e8033d5-e7f5-4688-95a5-2716d45faf96"),
            "certificate map URI for the proxy",
            (map_id = map.id().required()) -> {
                uri: String
            }
            {
                return Ok(Outputs { uri: format!("//certificatemanager.googleapis.com/{map_id}") });
            }
        );
    GoogleComputeFirewall::new(
        NodeId::new("aac97fa2-af65-4fbe-a7e2-584c9e776d77"),
        "firewall allowing load balancer traffic",
        provider.clone(),
    )
        .project(compute.clone())
        .name("hello-allow-load-balancer")
        .network("default")
        .source_ranges(Field::list(["130.211.0.0/22", "35.191.0.0/16"]))
        .target_tags(Field::list(["hello"]))
        .allow(Field::list([GoogleComputeFirewallInputsAllowInputFields {
            protocol: "tcp".into(),
            ports: Field::list(["80"]).into(),
        }]))
        .build(&mut graph);
    let instance =
        GoogleComputeInstance::new(id::instance(), "Flatcar VM running the container", provider.clone())
            .project(compute.clone())
            .zone(ZONE)
            .name(format!("hello-{machine}"))
            .machine_type("e2-small")
            .tags(Field::list(["hello"]))
            .boot_disk(Field::list([GoogleComputeInstanceInputsBootDiskInputFields {
                initialize_params: Field::list([GoogleComputeInstanceInputsBootDiskInputInitializeParamsInputFields {
                    image: image.into(),
                    ..Default::default()
                }]).into(),
                ..Default::default()
            }]))
            .network_interface(Field::list([GoogleComputeInstanceInputsNetworkInterfaceInputFields {
                network: "default".into(),
                access_config: Field::list(
                    [GoogleComputeInstanceInputsNetworkInterfaceInputAccessConfigInputFields::default()],
                ).into(),
                ..Default::default()
            }]))
            .metadata(Field::map([("user-data", ignition.as_str())]))
            .with(|d| d.previous_delete_after(EventRef::Node(id::instance())))
            .build(&mut graph);
    let group =
        GoogleComputeInstanceGroup::new(id::instance_group(), "instance group for the VM", provider.clone())
            .project(compute.clone())
            .zone(ZONE)
            .name("hello")
            .instances(Field::list([instance.self_link().required()]))
            .named_port(Field::list([GoogleComputeInstanceGroupInputsNamedPortInputFields {
                name: "http".into(),
                port: 80.0.into(),
            }]))
            .build(&mut graph);
    let health_check =
        GoogleComputeHealthCheck::new(
            NodeId::new("cf6fd975-1162-41e6-8ace-5a81887aac8f"),
            "HTTP health check",
            provider.clone(),
        )
            .project(compute.clone())
            .name("hello")
            .http_health_check(Field::list([GoogleComputeHealthCheckInputsHttpHealthCheckInputFields {
                port: 80.0.into(),
                ..Default::default()
            }]))
            .build(&mut graph);
    let backend =
        GoogleComputeBackendService::new(
            NodeId::new("9e9e74ae-8aa7-4df5-b09d-5d4efb185e0a"),
            "load balancer backend service",
            provider.clone(),
        )
            .project(compute.clone())
            .name("hello")
            .load_balancing_scheme("EXTERNAL_MANAGED")
            .protocol("HTTP")
            .port_name("http")
            .connection_draining_timeout_sec(10.0)
            .health_checks(Field::list([health_check.id().required()]))
            .backend(
                Field::list(
                    [GoogleComputeBackendServiceInputsBackendInputFields::new(group.self_link().required())],
                ),
            )
            .build(&mut graph);
    let url_map =
        GoogleComputeUrlMap::new(
            NodeId::new("6d09faab-9dd0-4154-9ac3-081b6b5a09fe"),
            "load balancer URL map",
            provider.clone(),
        )
            .project(compute.clone())
            .name("hello")
            .default_service(backend.id())
            .build(&mut graph);
    let proxy =
        GoogleComputeTargetHttpsProxy::new(
            NodeId::new("f80a7e3b-866b-477c-b7de-6af11bc54d9e"),
            "HTTPS target proxy",
            provider.clone(),
        )
            .project(compute.clone())
            .name("hello")
            .url_map(url_map.id().required())
            .certificate_map(map_uri.uri())
            .build(&mut graph);
    GoogleComputeGlobalForwardingRule::new(
        NodeId::new("a7d4b734-6300-4bce-bcaf-67c11a401fec"),
        "HTTPS forwarding rule",
        provider,
    )
        .project(compute)
        .name("hello")
        .load_balancing_scheme("EXTERNAL_MANAGED")
        .ip_address(address.address())
        .port_range("443")
        .target(proxy.id().required())
        .build(&mut graph);
    return Ok(graph);
}

#[derive(Serialize)]
struct Ignition {
    ignition: IgnitionVersion,
    systemd: Systemd,
}

#[derive(Serialize)]
struct IgnitionVersion {
    version: &'static str,
}

#[tokio::main]
async fn main() -> Result<(), anyhow::Error> {
    let command = vark::<Command>();
    let graph = graph("projects/kinvolk-public/global/images/family/flatcar-stable")?;
    let mut registry = Registry::new();
    google::register(
        &Host::new(None)?,
        &mut registry,
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../providers/google")),
    ).await?;
    let store = FileStore::new("state.json");
    run(command, &graph, &registry, &store, &Options::default()).await?;
    if let Some(a) = store.load().await?.0.current(&id::address()) {
        println!("Load balancer address: {}", a.outputs["address"]);
    }
    return Ok(());
}

#[derive(Serialize)]
struct Systemd {
    units: Vec<Unit>,
}

#[derive(Serialize)]
struct Unit {
    contents: String,
    enabled: bool,
    name: &'static str,
}
