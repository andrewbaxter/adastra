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
    };

    #[test]
    fn gateways_are_replaced_one_at_a_time_and_keep_their_addresses() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let graph = super::graph("debian-12");
        let mut registry = Registry::new();
        for def in &graph.nodes {
            if !registry.contains(&def.type_id) {
                registry.register(def.type_id.clone(), Box::new(Mock { log: log.clone() })).unwrap();
            }
        }
        let options = Options {
            parallelism: 4,
            protect: (0 .. 3).map(|i| format!("address_{i}").as_str().into()).collect(),
            log: Log::silent(),
            ..Options::default()
        };
        let (state, result) = adastra::apply_with(&graph, State::new(), &registry, &options).into_parts();
        result.unwrap();
        let created = std::mem::take(&mut *log.lock().unwrap());
        let client = created.iter().position(|l| l == "create client").unwrap();
        assert!(created.iter().take(client).filter(|l| l.starts_with("create route_")).count() == 3, "{created:?}");
        let address = state.current(&"address_1".into()).unwrap().outputs["address"].clone();
        let (state, result) =
            adastra::apply_with(&super::graph("debian-13"), state, &registry, &options).into_parts();
        result.unwrap();
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                "delete route_0",
                "delete gateway_0",
                "create gateway_0",
                "create route_0",
                "delete route_1",
                "delete gateway_1",
                "create gateway_1",
                "create route_1",
                "delete route_2",
                "delete gateway_2",
                "create gateway_2",
                "create route_2",
            ]
        );
        assert_eq!(state.current(&"address_1".into()).unwrap().outputs["address"], address);
        let (_, result) = adastra::apply_with(&Graph::new(), state, &registry, &options).into_parts();
        assert!(result.is_err());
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
            outputs["project"] = json!("p");
            outputs["self_link"] = json!(id);
            outputs["address"] = json!(format!("203.0.113.{}", log.len()));
            return Ok(Created {
                outputs: Value::from(outputs),
                provider_state: Value::Null,
            });
        }

        fn delete(&self, ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
            self.log.lock().unwrap().push(format!("delete {}", ctx.node));
            return Ok(());
        }

        fn schema(&self) -> Schema {
            return Schema::new(ChangePolicy::Update);
        }

        fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
            for key in ["name", "boot_disk", "next_hop_instance"] {
                if instance.inputs.get(key) != inputs.get(key) {
                    return Err(OpError::RequiresReplace(key.into()));
                }
            }
            self.log.lock().unwrap().push(format!("update {}", ctx.node));
            return Ok(Created {
                outputs: Value::from(instance.outputs.clone()),
                provider_state: Value::Null,
            });
        }
    }
}

use {
    adastra::{
        EventRef,
        Field,
        Graph,
        NodeId,
        Options,
        Refs,
        Registry,
        State,
    },
    adastra_exterra::Host,
    crate::google::{
        GoogleProviderFields,
        google_compute_address::GoogleComputeAddress,
        google_compute_firewall::{
            GoogleComputeFirewall,
            GoogleComputeFirewallInputsAllowInputFields,
        },
        google_compute_instance::{
            GoogleComputeInstance,
            GoogleComputeInstanceInputsBootDiskInputFields,
            GoogleComputeInstanceInputsBootDiskInputInitializeParamsInputFields,
            GoogleComputeInstanceInputsNetworkInterfaceInputAccessConfigInputFields,
            GoogleComputeInstanceInputsNetworkInterfaceInputFields,
        },
        google_compute_network::GoogleComputeNetwork,
        google_compute_route::GoogleComputeRoute,
        google_compute_subnetwork::GoogleComputeSubnetwork,
    },
    std::{
        collections::BTreeSet,
        path::Path,
    },
};

const PROJECT: &str = "my-project";
const REGION: &str = "us-central1";
const STATE: &str = "state.json";
const SUBNET: &str = "10.20.0.0/24";
const ZONES: [&str; 3] = ["us-central1-a", "us-central1-b", "us-central1-c"];

fn boot_disk(image: &str) -> Field<Vec<google::google_compute_instance::GoogleComputeInstanceInputsBootDiskInput>> {
    return Field::list([GoogleComputeInstanceInputsBootDiskInputFields {
        initialize_params: Field::list([GoogleComputeInstanceInputsBootDiskInputInitializeParamsInputFields {
            image: image.into(),
            ..Default::default()
        }]).into(),
        ..Default::default()
    }]);
}

fn graph(image: &str) -> Graph {
    let provider = GoogleProviderFields {
        project: PROJECT.into(),
        region: REGION.into(),
        ..Default::default()
    };
    let mut graph = Graph::new();
    let network =
        GoogleComputeNetwork::new("network", provider.clone())
            .project(PROJECT)
            .name("nat")
            .auto_create_subnetworks(false)
            .build(&mut graph);
    let subnet =
        GoogleComputeSubnetwork::new("subnet", provider.clone())
            .project(network.project())
            .region(REGION)
            .name("nat")
            .network(network.self_link().required())
            .ip_cidr_range(SUBNET)
            .build(&mut graph);
    GoogleComputeFirewall::new("firewall", provider.clone())
        .project(network.project())
        .name("nat-allow-subnet")
        .network(network.self_link().required())
        .source_ranges(Field::list([SUBNET]))
        .target_tags(Field::list(["nat-gateway"]))
        .allow(Field::list([GoogleComputeFirewallInputsAllowInputFields::new("all")]))
        .build(&mut graph);
    let mut previous_route: Option<NodeId> = None;
    for (i, zone) in ZONES.iter().enumerate() {
        let address =
            GoogleComputeAddress::new(format!("address_{i}").as_str(), provider.clone())
                .project(network.project())
                .region(REGION)
                .name(format!("nat-{i}"))
                .build(&mut graph);
        let gateway =
            GoogleComputeInstance::new(format!("gateway_{i}").as_str(), provider.clone())
                .project(network.project())
                .zone(*zone)
                .name(format!("nat-{i}"))
                .machine_type("e2-small")
                .can_ip_forward(true)
                .tags(Field::list(["nat-gateway"]))
                .boot_disk(boot_disk(image))
                .network_interface(Field::list([GoogleComputeInstanceInputsNetworkInterfaceInputFields {
                    subnetwork: subnet.self_link(),
                    access_config: Field::list(
                        [GoogleComputeInstanceInputsNetworkInterfaceInputAccessConfigInputFields {
                            nat_ip: address.address(),
                            ..Default::default()
                        }],
                    ).into(),
                    ..Default::default()
                }]))
                .metadata_startup_script(
                    r#"#!/bin/sh
set -e
sysctl -w net.ipv4.ip_forward=1
command -v iptables || { apt-get update && apt-get install -y iptables; }
dev=$(ip -o -4 route show to default | awk '{print $5}')
iptables -t nat -C POSTROUTING -o "$dev" -j MASQUERADE 2>/dev/null || iptables -t nat -A POSTROUTING -o "$dev" -j MASQUERADE
"#,
                )
                .with(|d| d.delete_before_create())
                .build(&mut graph);
        let route =
            GoogleComputeRoute::new(format!("route_{i}").as_str(), provider.clone())
                .project(network.project())
                .name(format!("nat-{i}"))
                .network(network.self_link().required())
                .dest_range("0.0.0.0/0")
                .priority(800.0)
                .tags(Field::list(["nat-client"]))
                .next_hop_instance(gateway.self_link().replace())
                .with(|d| {
                    return match &previous_route {
                        Some(p) => d.previous_delete_after(EventRef::Node(p.clone())),
                        None => d,
                    };
                })
                .build(&mut graph);
        previous_route = Some(route.node().clone());
    }
    GoogleComputeInstance::new("client", provider)
        .project(network.project())
        .zone(ZONES[0])
        .name("nat-client")
        .machine_type("e2-micro")
        .tags(Field::list(["nat-client"]))
        .boot_disk(boot_disk("debian-cloud/debian-12"))
        .network_interface(Field::list([GoogleComputeInstanceInputsNetworkInterfaceInputFields {
            subnetwork: subnet.self_link(),
            ..Default::default()
        }]))
        .metadata_startup_script(r#"#!/bin/sh
echo "egress address: $(curl --silent --retry 10 --retry-all-errors https://api.ipify.org)"
"#)
        .with(|d| {
            return (0 ..
                ZONES.len()).fold(d, |d, i| d.after(EventRef::Node(format!("route_{i}").as_str().into())));
        })
        .build(&mut graph);
    return graph;
}

fn main() -> Result<(), anyhow::Error> {
    let command = std::env::args().nth(1).unwrap_or_default();
    let graph = graph("debian-cloud/debian-12");
    let mut registry = Registry::new();
    google::register(&Host::new(None)?, &mut registry)?;
    let state = if Path::new(STATE).exists() {
        State::from_json(serde_json::from_str(&std::fs::read_to_string(STATE)?)?)?
    } else {
        State::new()
    };
    let addresses: BTreeSet<NodeId> = (0 .. ZONES.len()).map(|i| format!("address_{i}").as_str().into()).collect();
    let (graph, options) = match command.as_str() {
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
        "apply" => (graph, Options {
            parallelism: 4,
            protect: addresses.clone(),
            ..Options::default()
        }),
        "destroy" => (Graph::new(), Options {
            parallelism: 4,
            ..Options::default()
        }),
        _ => anyhow::bail!("usage: nat-gateways plan|refresh|apply|destroy"),
    };
    let outcome = adastra::apply_with(&graph, state, &registry, &options);
    std::fs::write(STATE, serde_json::to_string_pretty(&outcome.state.to_json())?)?;
    let (state, result) = outcome.into_parts();
    println!("{:?}", result?);
    for id in &addresses {
        if let Some(a) = state.current(id) {
            println!("{id}: {}", a.outputs["address"]);
        }
    }
    return Ok(());
}
