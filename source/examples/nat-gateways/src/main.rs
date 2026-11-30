mod id {
    use adastra::NodeId;

    pub fn address() -> NodeId {
        return NodeId::new("f38bdab3-4e90-475a-a38e-a7a260a09789");
    }

    pub fn client() -> NodeId {
        return NodeId::new("0343179f-4be8-4927-8caa-ce7f037251cb");
    }

    pub fn gateway() -> NodeId {
        return NodeId::new("45a97665-a3e8-4a65-bc56-f11c7025ff7d");
    }

    pub fn route() -> NodeId {
        return NodeId::new("8fef3dd2-779e-4267-8880-616bd0ca5bd9");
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
    async fn gateways_are_replaced_one_at_a_time_and_keep_their_addresses() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let graph = super::graph("debian-12");
        let mut registry = Registry::new();
        for def in &graph.nodes {
            if !registry.contains(&def.type_id) {
                registry.register_untyped(def.type_id.clone(), Mock { log: log.clone() }).unwrap();
            }
        }
        let options = Options {
            parallelism: 4,
            protect: (0 .. 3).map(|i| id::address().child(i.to_string())).collect(),
            log: Log::silent(),
            ..Options::default()
        };
        let (state, result) = adastra::apply_with(&graph, State::new(), &registry, &options).await.into_parts();
        result.unwrap();
        let created = std::mem::take(&mut *log.lock().unwrap());
        let client = created.iter().position(|l| *l == format!("create {}", super::id::client())).unwrap();
        let route = format!("create {}/", super::id::route());
        assert!(created.iter().take(client).filter(|l| l.starts_with(&route)).count() == 3, "{created:?}");
        let address_1 = super::id::address().child("1");
        let address = state.current(&address_1).unwrap().outputs["address"].clone();
        let (state, result) =
            adastra::apply_with(&super::graph("debian-13"), state, &registry, &options).await.into_parts();
        result.unwrap();
        assert_eq!(*log.lock().unwrap(), (0 .. 3).flat_map(|i| {
            return [
                format!("delete {}/{i}", super::id::route()),
                format!("delete {}/{i}", super::id::gateway()),
                format!("create {}/{i}", super::id::gateway()),
                format!("create {}/{i}", super::id::route()),
            ];
        }).collect::<Vec<_>>());
        assert_eq!(state.current(&address_1).unwrap().outputs["address"], address);
        let (_, result) = adastra::apply_with(&Graph::new(), state, &registry, &options).await.into_parts();
        assert!(result.is_err());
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
            outputs["project"] = json!("p");
            outputs["self_link"] = json!(id);
            outputs["address"] = json!(format!("203.0.113.{}", log.len()));
            return Ok(Created {
                outputs: Value::from(outputs),
                provider_state: Value::Null,
            });
        }

        async fn delete(&self, ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
            self.log.lock().unwrap().push(format!("delete {}", ctx.node));
            return Ok(());
        }

        fn schema(&self) -> Schema {
            return Schema::new().input(adastra::Pattern::root(), ChangePolicy::Update);
        }

        async fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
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
    aargvark::vark,
    adastra::{
        Edge,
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
        store::FileStore,
    },
    crate::google::{
        BuildGoogleComputeAddress,
        BuildGoogleComputeFirewall,
        BuildGoogleComputeFirewallInputsAllow,
        BuildGoogleComputeInstance,
        BuildGoogleComputeInstanceInputsBootDisk,
        BuildGoogleComputeInstanceInputsBootDiskInitializeParams,
        BuildGoogleComputeInstanceInputsNetworkInterface,
        BuildGoogleComputeInstanceInputsNetworkInterfaceAccessConfig,
        BuildGoogleComputeNetwork,
        BuildGoogleComputeRoute,
        BuildGoogleComputeSubnetwork,
        BuildGoogleProvider,
        GoogleComputeInstanceInputsBootDisk,
        GoogleProvider,
    },
    exterra_adastra::Host,
    std::{
        collections::BTreeSet,
        path::Path,
    },
};

exterra_adastra::import!(google);

const PROJECT: &str = "my-project";
const REGION: &str = "us-central1";
const SUBNET: &str = "10.20.0.0/24";
const ZONES: [&str; 3] = ["us-central1-a", "us-central1-b", "us-central1-c"];

fn boot_disk(image: &str) -> Field<Vec<GoogleComputeInstanceInputsBootDisk>> {
    return Field::list(
        [
            BuildGoogleComputeInstanceInputsBootDisk {}
                .build()
                .set_initialize_params(
                    Field::list(
                        [BuildGoogleComputeInstanceInputsBootDiskInitializeParams {}.build().set_image(image)],
                    ),
                ),
        ],
    );
}

fn graph(image: &str) -> Graph {
    let provider: Field<GoogleProvider> =
        BuildGoogleProvider {}.build().set_project(PROJECT).set_region(REGION).into();
    let mut graph = Graph::new();
    let network = BuildGoogleComputeNetwork {
        id: NodeId::new("cb84c232-d30d-48b2-a2e5-b401f6c07264"),
        descriptor: "VPC network".into(),
        provider: provider.clone(),
        name: "nat".into(),
    }.build().set_project(PROJECT).set_auto_create_subnetworks(false).add(&mut graph);
    let subnet = BuildGoogleComputeSubnetwork {
        id: NodeId::new("b9c44439-31dd-4d39-a767-72c54a53bfb8"),
        descriptor: "private subnet".into(),
        provider: provider.clone(),
        name: "nat".into(),
        network: network.self_link().required(),
    }.build().set_project(network.project()).set_region(REGION).set_ip_cidr_range(SUBNET).add(&mut graph);
    BuildGoogleComputeFirewall {
        id: NodeId::new("eeea8793-2caf-4653-9cdd-0db74b342f78"),
        descriptor: "firewall allowing internal and SSH traffic".into(),
        provider: provider.clone(),
        name: "nat-allow-subnet".into(),
        network: network.self_link().required(),
    }
        .build()
        .set_project(network.project())
        .set_source_ranges(Field::list([SUBNET]))
        .set_target_tags(Field::list(["nat-gateway"]))
        .set_allow(Field::list([BuildGoogleComputeFirewallInputsAllow { protocol: "all".into() }.build()]))
        .add(&mut graph);
    let mut previous_route: Option<NodeId> = None;
    for (i, zone) in ZONES.iter().enumerate() {
        let address = BuildGoogleComputeAddress {
            id: id::address().child(i.to_string()),
            descriptor: format!("external address for gateway {i}"),
            provider: provider.clone(),
            name: format!("nat-{i}").into(),
        }.build().set_project(network.project()).set_region(REGION).add(&mut graph);
        let gateway_id = id::gateway().child(i.to_string());
        let gateway =
            BuildGoogleComputeInstance {
                id: gateway_id.clone(),
                descriptor: format!("NAT gateway VM {i}"),
                provider: provider.clone(),
                boot_disk: boot_disk(image),
                machine_type: "e2-small".into(),
                name: format!("nat-{i}").into(),
                network_interface: Field::list(
                    [
                        BuildGoogleComputeInstanceInputsNetworkInterface {}
                            .build()
                            .set_subnetwork(subnet.self_link())
                            .set_access_config(
                                Field::list(
                                    [
                                        BuildGoogleComputeInstanceInputsNetworkInterfaceAccessConfig {}
                                            .build()
                                            .set_nat_ip(address.address()),
                                    ],
                                ),
                            ),
                    ],
                ),
            }
                .build()
                .set_project(network.project())
                .set_zone(*zone)
                .set_can_ip_forward(true)
                .set_tags(Field::list(["nat-gateway"]))
                .set_metadata_startup_script(
                    r#"#!/bin/sh
set -e
sysctl -w net.ipv4.ip_forward=1
command -v iptables || { apt-get update && apt-get install -y iptables; }
dev=$(ip -o -4 route show to default | awk '{print $5}')
iptables -t nat -C POSTROUTING -o "$dev" -j MASQUERADE 2>/dev/null || iptables -t nat -A POSTROUTING -o "$dev" -j MASQUERADE
"#,
                )
                .edge(Edge::new(EventRef::Node(gateway_id.clone()), EventRef::PreviousDelete(gateway_id)))
                .add(&mut graph);
        let route_id = id::route().child(i.to_string());
        let mut route =
            BuildGoogleComputeRoute {
                id: route_id.clone(),
                descriptor: format!("default route through gateway {i}"),
                provider: provider.clone(),
                dest_range: "0.0.0.0/0".into(),
                name: format!("nat-{i}").into(),
                network: network.self_link().required(),
            }
                .build()
                .set_project(network.project())
                .set_priority(800.0)
                .set_tags(Field::list(["nat-client"]))
                .set_next_hop_instance(gateway.self_link().replace());
        if let Some(p) = &previous_route {
            route = route.edge(Edge::new(EventRef::PreviousDelete(route_id), EventRef::Node(p.clone())));
        }
        let route = route.add(&mut graph);
        previous_route = Some(route.base().node.clone());
    }
    let mut client =
        BuildGoogleComputeInstance {
            id: id::client(),
            descriptor: "client VM routed through the gateways".into(),
            provider: provider,
            boot_disk: boot_disk("debian-cloud/debian-12"),
            machine_type: "e2-micro".into(),
            name: "nat-client".into(),
            network_interface: Field::list(
                [BuildGoogleComputeInstanceInputsNetworkInterface {}.build().set_subnetwork(subnet.self_link())],
            ),
        }
            .build()
            .set_project(network.project())
            .set_zone(ZONES[0])
            .set_tags(Field::list(["nat-client"]))
            .set_metadata_startup_script(r#"#!/bin/sh
echo "egress address: $(curl --silent --retry 10 --retry-all-errors https://api.ipify.org)"
"#);
    for i in 0 .. ZONES.len() {
        client =
            client.edge(
                Edge::new(EventRef::Node(id::client()), EventRef::Node(id::route().child(i.to_string()))),
            );
    }
    client.add(&mut graph);
    return graph;
}

#[tokio::main]
async fn main() -> Result<(), anyhow::Error> {
    let command = vark::<Command>();
    let mut registry = Registry::new();
    google::register(
        &Host::new(None)?,
        &mut registry,
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../providers/google")),
    ).await?;
    let addresses: BTreeSet<NodeId> = (0 .. ZONES.len()).map(|i| id::address().child(i.to_string())).collect();
    let mut options = Options {
        parallelism: 4,
        ..Options::default()
    };
    if command == Command::Apply {
        options.protect = addresses.clone();
    }
    let store = FileStore::new("state.json");
    run(command, &graph("debian-cloud/debian-12"), &registry, &store, &options).await?;
    let (state, _) = store.load().await?;
    for id in &addresses {
        if let Some(a) = state.current(id) {
            println!("{id}: {}", a.outputs["address"]);
        }
    }
    return Ok(());
}
