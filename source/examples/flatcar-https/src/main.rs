mod google {
    include!(concat!(env!("OUT_DIR"), "/google.rs"));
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
        super::CertificateMapUri,
    };

    #[test]
    fn a_new_config_replaces_the_vm_before_deleting_the_old_one() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let graph = super::graph("flatcar-a").unwrap();
        let mut registry = Registry::new().with_pure(CertificateMapUri).unwrap();
        for def in &graph.nodes {
            if def.type_id.0.starts_with("exterra:") && !registry.contains(&def.type_id) {
                registry.register(def.type_id.clone(), Box::new(Mock { log: log.clone() })).unwrap();
            }
        }
        let options = Options {
            log: Log::silent(),
            ..Options::default()
        };
        let take = || std::mem::take(&mut *log.lock().unwrap());
        let (state, result) = adastra::apply_with(&graph, State::new(), &registry, &options).into_parts();
        result.unwrap();
        take();
        let (state, result) =
            adastra::apply_with(&super::graph("flatcar-b").unwrap(), state, &registry, &options).into_parts();
        result.unwrap();
        let replaced = take();
        assert_eq!(replaced.len(), 3, "{replaced:?}");
        assert!(replaced[0].starts_with("create instance"), "{replaced:?}");
        assert_eq!(replaced[1], "update instance_group", "{replaced:?}");
        assert!(replaced[2].starts_with("delete instance instance-"), "{replaced:?}");
        let (state, result) = adastra::apply_with(&Graph::new(), state, &registry, &options).into_parts();
        result.unwrap();
        assert!(state.nodes.is_empty());
    }

    struct Mock {
        log: Arc<Mutex<Vec<String>>>,
    }

    impl ResourceType for Mock {
        fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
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

        fn delete(&self, ctx: &OpContext, instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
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

        fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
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
    adastra::{
        Field,
        Graph,
        OpContext,
        OpError,
        Pure,
        Registry,
        State,
        inputs,
        outputs,
    },
    adastra_exterra::Host,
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
    serde::Serialize,
    sha2::{
        Digest,
        Sha256,
    },
    std::path::Path,
};

inputs!{
    #[derive(Clone, Debug)] struct CertificateMapUriInputs => CertificateMapUriFields {
        map_id: String,
    }
}

outputs!{
    #[derive(Clone, Debug)] struct CertificateMapUriOutputs => CertificateMapUriRefs {
        uri: String,
    }
}

const DNS_PROJECT: &str = "my-project";
const DNS_ZONE: &str = "my-zone";
const DOMAIN: &str = "hello.example.com";
const PROJECT: &str = "my-project";
const STATE: &str = "state.json";
const ZONE: &str = "us-central1-a";

struct CertificateMapUri;

impl Pure for CertificateMapUri {
    const TYPE_ID: &'static str = "example:certificate_map_uri";
    type Inputs = CertificateMapUriInputs;
    type Outputs = CertificateMapUriOutputs;

    fn compute(
        &self,
        _ctx: &OpContext,
        inputs: CertificateMapUriInputs,
    ) -> Result<CertificateMapUriOutputs, OpError> {
        return Ok(
            CertificateMapUriOutputs { uri: format!("//certificatemanager.googleapis.com/{}", inputs.map_id) },
        );
    }
}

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
            format!("{}_api", service.split('.').next().unwrap_or(service)).as_str(),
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
        GoogleComputeGlobalAddress::new("address", provider.clone())
            .project(compute.clone())
            .name("hello")
            .build(&mut graph);
    GoogleDnsRecordSet::new("domain_dns", provider.clone())
        .project(DNS_PROJECT)
        .managed_zone(DNS_ZONE)
        .name(format!("{DOMAIN}."))
        .type_("A")
        .ttl(300.0)
        .rrdatas(Field::list([address.address().required()]))
        .build(&mut graph);
    let authorization =
        GoogleCertificateManagerDnsAuthorization::new("authorization", provider.clone())
            .project(certificates.clone())
            .name("hello")
            .domain(DOMAIN)
            .build(&mut graph);
    let challenge = authorization.dns_resource_record().get(0);
    GoogleDnsRecordSet::new("challenge_dns", provider.clone())
        .project(DNS_PROJECT)
        .managed_zone(DNS_ZONE)
        .name(challenge.name())
        .type_(challenge.type_())
        .ttl(300.0)
        .rrdatas(Field::list([challenge.data()]))
        .build(&mut graph);
    let certificate =
        GoogleCertificateManagerCertificate::new("certificate", provider.clone())
            .project(certificates.clone())
            .name("hello")
            .managed(Field::list([GoogleCertificateManagerCertificateInputsManagedInputFields {
                domains: Field::list([DOMAIN]).into(),
                dns_authorizations: Field::list([authorization.id().required()]).into(),
                ..Default::default()
            }]))
            .build(&mut graph);
    let map =
        GoogleCertificateManagerCertificateMap::new("certificate_map", provider.clone())
            .project(certificates.clone())
            .name("hello")
            .build(&mut graph);
    GoogleCertificateManagerCertificateMapEntry::new("certificate_map_entry", provider.clone())
        .project(certificates)
        .name("hello")
        .map(map.name())
        .hostname(DOMAIN)
        .certificates(Field::list([certificate.id().required()]))
        .build(&mut graph);
    let map_uri =
        CertificateMapUri::build(
            &mut graph,
            "certificate_map_uri",
            CertificateMapUriFields { map_id: map.id().required() },
        );
    GoogleComputeFirewall::new("firewall", provider.clone())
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
        GoogleComputeInstance::new("instance", provider.clone())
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
            .with(|d| d.create_before_delete())
            .build(&mut graph);
    let group =
        GoogleComputeInstanceGroup::new("instance_group", provider.clone())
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
        GoogleComputeHealthCheck::new("health_check", provider.clone())
            .project(compute.clone())
            .name("hello")
            .http_health_check(Field::list([GoogleComputeHealthCheckInputsHttpHealthCheckInputFields {
                port: 80.0.into(),
                ..Default::default()
            }]))
            .build(&mut graph);
    let backend =
        GoogleComputeBackendService::new("backend", provider.clone())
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
        GoogleComputeUrlMap::new("url_map", provider.clone())
            .project(compute.clone())
            .name("hello")
            .default_service(backend.id())
            .build(&mut graph);
    let proxy =
        GoogleComputeTargetHttpsProxy::new("https_proxy", provider.clone())
            .project(compute.clone())
            .name("hello")
            .url_map(url_map.id().required())
            .certificate_map(map_uri.uri())
            .build(&mut graph);
    GoogleComputeGlobalForwardingRule::new("forwarding_rule", provider)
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

fn main() -> Result<(), anyhow::Error> {
    let command = std::env::args().nth(1).unwrap_or_default();
    let graph = graph("projects/kinvolk-public/global/images/family/flatcar-stable")?;
    let mut registry = Registry::new().with_pure(CertificateMapUri)?;
    google::register(&Host::new(None)?, &mut registry)?;
    let state = if Path::new(STATE).exists() {
        State::from_json(serde_json::from_str(&std::fs::read_to_string(STATE)?)?)?
    } else {
        State::new()
    };
    let graph = match command.as_str() {
        "plan" => {
            println!("{}", adastra::plan(&graph, &state, &registry)?);
            return Ok(());
        },
        "refresh" => {
            let outcome = adastra::refresh(state, &registry);
            std::fs::write(STATE, serde_json::to_string_pretty(&outcome.state.to_json())?)?;
            println!("{:?}", outcome.into_parts().1?);
            return Ok(());
        },
        "apply" => graph,
        "destroy" => Graph::new(),
        _ => anyhow::bail!("usage: flatcar-https plan|refresh|apply|destroy"),
    };
    let outcome = adastra::apply(&graph, state, &registry);
    std::fs::write(STATE, serde_json::to_string_pretty(&outcome.state.to_json())?)?;
    let (state, result) = outcome.into_parts();
    println!("{:?}", result?);
    if let Some(a) = state.current(&"address".into()) {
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
