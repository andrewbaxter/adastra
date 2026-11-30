mod id {
    use adastra::NodeId;

    pub fn domain() -> NodeId {
        return NodeId::new("1cffce0a-06bf-4284-b5ec-e4e6ef7e3631");
    }

    pub fn service() -> NodeId {
        return NodeId::new("0622d42c-1b82-4f12-a126-c89484f0147a");
    }

    pub fn verification() -> NodeId {
        return NodeId::new("6713efa6-e441-4a78-b073-9ecf9b80ef1f");
    }

    pub fn verification_dns() -> NodeId {
        return NodeId::new("82f442c7-1e38-4992-9916-c761fb39c86e");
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

    struct Mock {
        log: Arc<Mutex<Vec<String>>>,
    }

    impl ResourceType for Mock {
        async fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
            self.log.lock().unwrap().push(format!("create {}", ctx.node));
            let mut outputs = inputs.clone();
            outputs["token"] = json!("google-site-verification=x");
            outputs["status"] = json!([{
                "resource_records":[{
                    "rrdata": "ghs.googlehosted.com."
                }]
            }]);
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

        async fn update(
            &self,
            _ctx: &OpContext,
            _instance: &InstanceView,
            _inputs: &Json,
        ) -> Result<Created, OpError> {
            return Err(OpError::RequiresReplace("not expected".into()));
        }
    }

    #[tokio::test]
    async fn verification_record_is_created_before_and_deleted_before_the_verification() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let graph = super::graph();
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
        let at = |log: &[String], entry: &str| log.iter().position(|l| l == entry).unwrap();
        let (state, result) = adastra::apply_with(&graph, State::new(), &registry, &options).await.into_parts();
        result.unwrap();
        let created = take();
        assert!(
            at(&created, &format!("create {}", id::verification_dns())) <
                at(&created, &format!("create {}", id::verification())),
            "{created:?}"
        );
        assert!(
            at(&created, &format!("create {}", id::verification())) < at(&created, &format!("create {}", id::domain())),
            "{created:?}"
        );
        let (state, result) = adastra::apply_with(&Graph::new(), state, &registry, &options).await.into_parts();
        result.unwrap();
        let deleted = take();
        assert!(
            at(&deleted, &format!("delete {}", id::verification_dns())) <
                at(&deleted, &format!("delete {}", id::verification())),
            "{deleted:?}"
        );
        assert!(
            at(&deleted, &format!("delete {}", id::domain())) < at(&deleted, &format!("delete {}", id::verification())),
            "{deleted:?}"
        );
        assert!(state.nodes.is_empty());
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
        BuildDataGoogleSiteVerificationToken,
        BuildGoogleCloudRunDomainMapping,
        BuildGoogleCloudRunDomainMappingInputsMetadata,
        BuildGoogleCloudRunDomainMappingInputsSpec,
        BuildGoogleCloudRunV2Service,
        BuildGoogleCloudRunV2ServiceIamMember,
        BuildGoogleCloudRunV2ServiceInputsTemplate,
        BuildGoogleCloudRunV2ServiceInputsTemplateContainers,
        BuildGoogleDnsRecordSet,
        BuildGoogleProjectService,
        BuildGoogleProvider,
        BuildGoogleSiteVerificationWebResource,
        BuildGoogleSiteVerificationWebResourceInputsSite,
        GoogleProvider,
    },
    exterra_adastra::Host,
    std::path::Path,
};

exterra_adastra::import!(google);

const DNS_PROJECT: &str = "my-project";
const DNS_ZONE: &str = "my-zone";
const DOMAIN: &str = "hello.example.com";
const PROJECT: &str = "my-project";
const REGION: &str = "us-central1";
const VERIFIED_DOMAIN: &str = "example.com";

fn graph() -> Graph {
    let provider: Field<GoogleProvider> =
        BuildGoogleProvider {}
            .build()
            .set_project(PROJECT)
            .set_region(REGION)
            .set_scopes(
                Field::list(
                    [
                        "https://www.googleapis.com/auth/cloud-platform",
                        "https://www.googleapis.com/auth/userinfo.email",
                        "https://www.googleapis.com/auth/siteverification",
                    ],
                ),
            )
            .into();
    let mut graph = Graph::new();
    let mut api = |service: &str| {
        return BuildGoogleProjectService {
            id: NodeId::new("02f4a483-f16a-4218-870d-5a7af9f2078d").child(service),
            descriptor: format!("{service} API"),
            provider: provider.clone(),
            service: service.into(),
        }.build().set_project(PROJECT).set_disable_on_destroy(false).add(&mut graph);
    };
    let run_api = api("run.googleapis.com");
    let verification_api = api("siteverification.googleapis.com");
    let token_id = NodeId::new("ec44bc76-2dd2-478f-a52e-6a7c67741304");
    let token =
        BuildDataGoogleSiteVerificationToken {
            id: token_id.clone(),
            descriptor: "domain verification token".into(),
            provider: provider.clone(),
            identifier: VERIFIED_DOMAIN.into(),
            type_: "INET_DOMAIN".into(),
            verification_method: "DNS_TXT".into(),
        }
            .build()
            .edge(Edge::new(EventRef::Node(token_id), EventRef::Node(verification_api.base().node.clone())))
            .add(&mut graph);
    let token_dns =
        BuildGoogleDnsRecordSet {
            id: id::verification_dns(),
            descriptor: "DNS record proving domain ownership".into(),
            provider: provider.clone(),
            managed_zone: DNS_ZONE.into(),
            name: format!("{VERIFIED_DOMAIN}.").into(),
            type_: "TXT".into(),
        }
            .build()
            .set_project(DNS_PROJECT)
            .set_ttl(300.0)
            .set_rrdatas(Field::list([token.token().required()]))
            .add(&mut graph);
    let verification =
        BuildGoogleSiteVerificationWebResource {
            id: id::verification(),
            descriptor: "verified domain".into(),
            provider: provider.clone(),
            site: Field::list([BuildGoogleSiteVerificationWebResourceInputsSite {
                identifier: token.identifier(),
                type_: token.type_(),
            }.build()]),
            verification_method: token.verification_method(),
        }
            .build()
            .edge(Edge::new(EventRef::Node(id::verification()), EventRef::Node(token_dns.base().node.clone())))
            .edge(Edge::new(EventRef::Delete(id::verification()), EventRef::Delete(token_dns.base().node.clone())))
            .edge(Edge::new(EventRef::Delete(id::verification()), EventRef::Delete(id::domain())))
            .add(&mut graph);
    let service =
        BuildGoogleCloudRunV2Service {
            id: id::service(),
            descriptor: "Cloud Run hello service".into(),
            provider: provider.clone(),
            location: REGION.into(),
            name: "hello".into(),
            template: Field::list(
                [
                    BuildGoogleCloudRunV2ServiceInputsTemplate {}
                        .build()
                        .set_containers(
                            Field::list(
                                [
                                    BuildGoogleCloudRunV2ServiceInputsTemplateContainers {
                                        image: "us-docker.pkg.dev/cloudrun/container/hello".into(),
                                    }.build(),
                                ],
                            ),
                        ),
                ],
            ),
        }
            .build()
            .set_project(run_api.project())
            .set_ingress("INGRESS_TRAFFIC_ALL")
            .set_deletion_protection(false)
            .add(&mut graph);
    BuildGoogleCloudRunV2ServiceIamMember {
        id: NodeId::new("2b5f39e8-436e-4e0b-a838-478d0a610ea3"),
        descriptor: "public invoker permission".into(),
        provider: provider.clone(),
        member: "allUsers".into(),
        name: service.name(),
        role: "roles/run.invoker".into(),
    }.build().set_project(service.project()).set_location(service.location()).add(&mut graph);
    let domain =
        BuildGoogleCloudRunDomainMapping {
            id: id::domain(),
            descriptor: "Cloud Run domain mapping".into(),
            provider: provider.clone(),
            location: service.location(),
            name: DOMAIN.into(),
            spec: Field::list([BuildGoogleCloudRunDomainMappingInputsSpec { route_name: service.name() }.build()]),
        }
            .build()
            .set_project(service.project())
            .set_metadata(
                Field::list(
                    [
                        BuildGoogleCloudRunDomainMappingInputsMetadata {
                            namespace: service.project().required(),
                        }.build(),
                    ],
                ),
            )
            .edge(Edge::new(EventRef::Node(id::domain()), EventRef::Node(verification.base().node.clone())))
            .add(&mut graph);
    BuildGoogleDnsRecordSet {
        id: NodeId::new("4d589d08-95e3-4402-ae03-2a0ab3f9c8e2"),
        descriptor: "DNS record for the domain mapping".into(),
        provider: provider,
        managed_zone: DNS_ZONE.into(),
        name: format!("{DOMAIN}.").into(),
        type_: "CNAME".into(),
    }
        .build()
        .set_project(DNS_PROJECT)
        .set_ttl(300.0)
        .set_rrdatas(Field::list([domain.status().get(0).resource_records().get(0).rrdata()]))
        .add(&mut graph);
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
    let store = FileStore::new("state.json");
    run(command, &graph(), &registry, &store, &Options::default()).await?;
    if let Some(s) = store.load().await?.0.current(&id::service()) {
        println!("Service URL: {}", s.outputs["uri"]);
    }
    return Ok(());
}
