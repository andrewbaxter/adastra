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
        let mut registry = Registry::new();
        registry.register(super::CertificateMapUriRegistration).unwrap();
        let graph = super::graph("flatcar-a").unwrap();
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
            return Schema::new().input(adastra::Pattern::root(), ChangePolicy::Update);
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
        Refs,
        Registry,
        StateStore,
        app::{
            Command,
            run,
        },
        resource,
        store::FileStore,
    },
    crate::google::{
        BuildGoogleCertificateManagerCertificate,
        BuildGoogleCertificateManagerCertificateInputsManaged,
        BuildGoogleCertificateManagerCertificateMap,
        BuildGoogleCertificateManagerCertificateMapEntry,
        BuildGoogleCertificateManagerDnsAuthorization,
        BuildGoogleComputeBackendService,
        BuildGoogleComputeBackendServiceInputsBackend,
        BuildGoogleComputeFirewall,
        BuildGoogleComputeFirewallInputsAllow,
        BuildGoogleComputeGlobalAddress,
        BuildGoogleComputeGlobalForwardingRule,
        BuildGoogleComputeHealthCheck,
        BuildGoogleComputeHealthCheckInputsHttpHealthCheck,
        BuildGoogleComputeInstance,
        BuildGoogleComputeInstanceGroup,
        BuildGoogleComputeInstanceGroupInputsNamedPort,
        BuildGoogleComputeInstanceInputsBootDisk,
        BuildGoogleComputeInstanceInputsBootDiskInitializeParams,
        BuildGoogleComputeInstanceInputsNetworkInterface,
        BuildGoogleComputeInstanceInputsNetworkInterfaceAccessConfig,
        BuildGoogleComputeTargetHttpsProxy,
        BuildGoogleComputeUrlMap,
        BuildGoogleDnsRecordSet,
        BuildGoogleProjectService,
        BuildGoogleProvider,
        GoogleProvider,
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

resource!{
    #[type_id = "example:certificate_map_uri"] #[stateless] pub CertificateMapUri;
    inputs { map_id: String, }
    outputs { uri: String, }
    async fn create(_ctx, inputs) {
        return Ok(
            adastra::TypedCreated::new(
                CertificateMapUriOutputFields {
                    uri: format!("//certificatemanager.googleapis.com/{}", inputs.map_id).into(),
                }
            )
        );
    }
}

fn graph(image: &str) -> Result<Graph, anyhow::Error> {
    const DNS_PROJECT: &str = "my-project";
    const DNS_ZONE: &str = "my-zone";
    const DOMAIN: &str = "hello.example.com";
    const PROJECT: &str = "my-project";
    const ZONE: &str = "us-central1-a";

    #[derive(Serialize)]
    struct Ignition {
        ignition: IgnitionVersion,
        systemd: Systemd,
    }

    #[derive(Serialize)]
    struct IgnitionVersion {
        version: &'static str,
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

    let provider: Field<GoogleProvider> = BuildGoogleProvider {}.build().set_project(PROJECT).set_zone(ZONE).into();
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
        return BuildGoogleProjectService {
            id: NodeId::new("883dd501-0011-4be1-bde7-994f279832a5").child(service),
            descriptor: format!("{service} API"),
            provider: provider.clone(),
            service: service.into(),
        }.build().set_project(PROJECT).set_disable_on_destroy(false).add(&mut graph).project();
    };
    let compute = api("compute.googleapis.com");
    let certificates = api("certificatemanager.googleapis.com");
    let address = BuildGoogleComputeGlobalAddress {
        id: id::address(),
        descriptor: "load balancer IP address".into(),
        provider: provider.clone(),
        name: "hello".into(),
    }.build().set_project(compute.clone()).add(&mut graph);
    BuildGoogleDnsRecordSet {
        id: NodeId::new("17c2db38-0dc8-4c35-8cd0-e621abee849d"),
        descriptor: "DNS A record for the domain".into(),
        provider: provider.clone(),
        managed_zone: DNS_ZONE.into(),
        name: format!("{DOMAIN}.").into(),
        type_: "A".into(),
    }
        .build()
        .set_project(DNS_PROJECT)
        .set_ttl(300.0)
        .set_rrdatas(Field::list([address.address().required()]))
        .add(&mut graph);
    let authorization = BuildGoogleCertificateManagerDnsAuthorization {
        id: NodeId::new("b0621a5d-2803-4435-99a5-c9183559f031"),
        descriptor: "certificate DNS authorization".into(),
        provider: provider.clone(),
        domain: DOMAIN.into(),
        name: "hello".into(),
    }.build().set_project(certificates.clone()).add(&mut graph);
    let challenge = authorization.dns_resource_record().get(0);
    BuildGoogleDnsRecordSet {
        id: NodeId::new("e92626f2-1990-4bbe-bbda-dd923e617c06"),
        descriptor: "DNS record for the ACME challenge".into(),
        provider: provider.clone(),
        managed_zone: DNS_ZONE.into(),
        name: challenge.name(),
        type_: challenge.type_(),
    }
        .build()
        .set_project(DNS_PROJECT)
        .set_ttl(300.0)
        .set_rrdatas(Field::list([challenge.data()]))
        .add(&mut graph);
    let certificate =
        BuildGoogleCertificateManagerCertificate {
            id: NodeId::new("fd9a46b0-fa0e-4918-b429-77865085561e"),
            descriptor: "managed TLS certificate".into(),
            provider: provider.clone(),
            name: "hello".into(),
        }
            .build()
            .set_project(certificates.clone())
            .set_managed(
                Field::list(
                    [
                        BuildGoogleCertificateManagerCertificateInputsManaged {}
                            .build()
                            .set_domains(Field::list([DOMAIN]))
                            .set_dns_authorizations(Field::list([authorization.id().required()])),
                    ],
                ),
            )
            .add(&mut graph);
    let map = BuildGoogleCertificateManagerCertificateMap {
        id: NodeId::new("511cf456-5ea1-4970-88a8-7baa24797cdf"),
        descriptor: "certificate map".into(),
        provider: provider.clone(),
        name: "hello".into(),
    }.build().set_project(certificates.clone()).add(&mut graph);
    BuildGoogleCertificateManagerCertificateMapEntry {
        id: NodeId::new("208a2c7c-5be5-4176-ac2e-70f2848310d9"),
        descriptor: "certificate map entry for the domain".into(),
        provider: provider.clone(),
        certificates: Field::list([certificate.id().required()]),
        map: map.name(),
        name: "hello".into(),
    }.build().set_project(certificates).set_hostname(DOMAIN).add(&mut graph);
    let map_uri_id = NodeId::new("9e8033d5-e7f5-4688-95a5-2716d45faf96");
    graph.add(BuildCertificateMapUri {
        id: map_uri_id.clone(),
        descriptor: "certificate map URI for the proxy".into(),
        map_id: map.id().required(),
    }.build());
    let map_uri = CertificateMapUriRef::of(map_uri_id);
    BuildGoogleComputeFirewall {
        id: NodeId::new("aac97fa2-af65-4fbe-a7e2-584c9e776d77"),
        descriptor: "firewall allowing load balancer traffic".into(),
        provider: provider.clone(),
        name: "hello-allow-load-balancer".into(),
        network: "default".into(),
    }
        .build()
        .set_project(compute.clone())
        .set_source_ranges(Field::list(["130.211.0.0/22", "35.191.0.0/16"]))
        .set_target_tags(Field::list(["hello"]))
        .set_allow(
            Field::list(
                [
                    BuildGoogleComputeFirewallInputsAllow { protocol: "tcp".into() }
                        .build()
                        .set_ports(Field::list(["80"])),
                ],
            ),
        )
        .add(&mut graph);
    let instance =
        BuildGoogleComputeInstance {
            id: id::instance(),
            descriptor: "Flatcar VM running the container".into(),
            provider: provider.clone(),
            boot_disk: Field::list(
                [
                    BuildGoogleComputeInstanceInputsBootDisk {}
                        .build()
                        .set_initialize_params(
                            Field::list(
                                [
                                    BuildGoogleComputeInstanceInputsBootDiskInitializeParams {}
                                        .build()
                                        .set_image(image),
                                ],
                            ),
                        ),
                ],
            ),
            machine_type: "e2-small".into(),
            name: format!("hello-{machine}").into(),
            network_interface: Field::list(
                [
                    BuildGoogleComputeInstanceInputsNetworkInterface {}
                        .build()
                        .set_network("default")
                        .set_access_config(
                            Field::list([BuildGoogleComputeInstanceInputsNetworkInterfaceAccessConfig {}.build()]),
                        ),
                ],
            ),
        }
            .build()
            .set_project(compute.clone())
            .set_zone(ZONE)
            .set_tags(Field::list(["hello"]))
            .set_metadata(Field::map([("user-data", ignition.as_str())]))
            .previous_delete_after(EventRef::Node(id::instance()))
            .add(&mut graph);
    let group = BuildGoogleComputeInstanceGroup {
        id: id::instance_group(),
        descriptor: "instance group for the VM".into(),
        provider: provider.clone(),
        name: "hello".into(),
    }
        .build()
        .set_project(compute.clone())
        .set_zone(ZONE)
        .set_instances(Field::list([instance.self_link().required()]))
        .set_named_port(Field::list([BuildGoogleComputeInstanceGroupInputsNamedPort {
            name: "http".into(),
            port: 80.0.into(),
        }.build()]))
        .add(&mut graph);
    let health_check =
        BuildGoogleComputeHealthCheck {
            id: NodeId::new("cf6fd975-1162-41e6-8ace-5a81887aac8f"),
            descriptor: "HTTP health check".into(),
            provider: provider.clone(),
            name: "hello".into(),
        }
            .build()
            .set_project(compute.clone())
            .set_http_health_check(
                Field::list([BuildGoogleComputeHealthCheckInputsHttpHealthCheck {}.build().set_port(80.0)]),
            )
            .add(&mut graph);
    let backend =
        BuildGoogleComputeBackendService {
            id: NodeId::new("9e9e74ae-8aa7-4df5-b09d-5d4efb185e0a"),
            descriptor: "load balancer backend service".into(),
            provider: provider.clone(),
            name: "hello".into(),
        }
            .build()
            .set_project(compute.clone())
            .set_load_balancing_scheme("EXTERNAL_MANAGED")
            .set_protocol("HTTP")
            .set_port_name("http")
            .set_connection_draining_timeout_sec(10.0)
            .set_health_checks(Field::list([health_check.id().required()]))
            .set_backend(
                Field::list(
                    [BuildGoogleComputeBackendServiceInputsBackend { group: group.self_link().required() }.build()],
                ),
            )
            .add(&mut graph);
    let url_map = BuildGoogleComputeUrlMap {
        id: NodeId::new("6d09faab-9dd0-4154-9ac3-081b6b5a09fe"),
        descriptor: "load balancer URL map".into(),
        provider: provider.clone(),
        name: "hello".into(),
    }.build().set_project(compute.clone()).set_default_service(backend.id()).add(&mut graph);
    let proxy = BuildGoogleComputeTargetHttpsProxy {
        id: NodeId::new("f80a7e3b-866b-477c-b7de-6af11bc54d9e"),
        descriptor: "HTTPS target proxy".into(),
        provider: provider.clone(),
        name: "hello".into(),
        url_map: url_map.id().required(),
    }.build().set_project(compute.clone()).set_certificate_map(map_uri.uri()).add(&mut graph);
    BuildGoogleComputeGlobalForwardingRule {
        id: NodeId::new("a7d4b734-6300-4bce-bcaf-67c11a401fec"),
        descriptor: "HTTPS forwarding rule".into(),
        provider: provider,
        name: "hello".into(),
    }
        .build()
        .set_project(compute)
        .set_load_balancing_scheme("EXTERNAL_MANAGED")
        .set_ip_address(address.address())
        .set_port_range("443")
        .set_target(proxy.id().required())
        .add(&mut graph);
    return Ok(graph);
}

#[tokio::main]
async fn main() -> Result<(), anyhow::Error> {
    let command = vark::<Command>();
    let graph = graph("projects/kinvolk-public/global/images/family/flatcar-stable")?;
    let mut registry = Registry::new();
    registry.register(CertificateMapUriRegistration)?;
    google::register(
        &Host::new(None)?,
        &mut registry,
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../providers/google")),
    ).await?;
    let store = FileStore::new("state.json");
    run(command, &graph, &registry, &store, &Options::default()).await?;
    if let Some(a) = store.load().await?.0.current(&id::address()) {
        println!("Load balancer address: {}", a.outputs["address"].as_str().unwrap_or("(unknown)"));
    }
    return Ok(());
}
