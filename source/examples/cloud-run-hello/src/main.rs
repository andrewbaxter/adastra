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
            return Schema::new(ChangePolicy::Update);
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
        GoogleProviderFields,
        data_google_site_verification_token::DataGoogleSiteVerificationToken,
        google_cloud_run_domain_mapping::{
            GoogleCloudRunDomainMapping,
            GoogleCloudRunDomainMappingInputsMetadataInputFields,
            GoogleCloudRunDomainMappingInputsSpecInputFields,
        },
        google_cloud_run_v2_service::{
            GoogleCloudRunV2Service,
            GoogleCloudRunV2ServiceInputsTemplateInputContainersInputFields,
            GoogleCloudRunV2ServiceInputsTemplateInputFields,
        },
        google_cloud_run_v2_service_iam_member::GoogleCloudRunV2ServiceIamMember,
        google_dns_record_set::GoogleDnsRecordSet,
        google_project_service::GoogleProjectService,
        google_site_verification_web_resource::{
            GoogleSiteVerificationWebResource,
            GoogleSiteVerificationWebResourceInputsSiteInputFields,
        },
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
    let provider = GoogleProviderFields {
        project: PROJECT.into(),
        region: REGION.into(),
        scopes: Field::list(
            [
                "https://www.googleapis.com/auth/cloud-platform",
                "https://www.googleapis.com/auth/userinfo.email",
                "https://www.googleapis.com/auth/siteverification",
            ],
        ).into(),
        ..Default::default()
    };
    let mut graph = Graph::new();
    let mut api = |service: &str| {
        return GoogleProjectService::new(
            NodeId::new("02f4a483-f16a-4218-870d-5a7af9f2078d").child(service),
            format!("{service} API"),
            provider.clone(),
        )
            .project(PROJECT)
            .service(service)
            .disable_on_destroy(false)
            .build(&mut graph);
    };
    let run_api = api("run.googleapis.com");
    let verification_api = api("siteverification.googleapis.com");
    let token =
        DataGoogleSiteVerificationToken::new(
            NodeId::new("ec44bc76-2dd2-478f-a52e-6a7c67741304"),
            "domain verification token",
            provider.clone(),
        )
            .type_("INET_DOMAIN")
            .identifier(VERIFIED_DOMAIN)
            .verification_method("DNS_TXT")
            .with(|d| d.after(EventRef::Node(verification_api.node().clone())))
            .build(&mut graph);
    let token_dns =
        GoogleDnsRecordSet::new(id::verification_dns(), "DNS record proving domain ownership", provider.clone())
            .project(DNS_PROJECT)
            .managed_zone(DNS_ZONE)
            .name(format!("{VERIFIED_DOMAIN}."))
            .type_("TXT")
            .ttl(300.0)
            .rrdatas(Field::list([token.token().required()]))
            .build(&mut graph);
    let verification =
        GoogleSiteVerificationWebResource::new(id::verification(), "verified domain", provider.clone())
            .site(
                Field::list(
                    [GoogleSiteVerificationWebResourceInputsSiteInputFields::new(token.identifier(), token.type_())],
                ),
            )
            .verification_method(token.verification_method())
            .with(|d| {
                return d
                    .after(EventRef::Node(token_dns.node().clone()))
                    .delete_after(EventRef::Delete(token_dns.node().clone()))
                    .delete_after(EventRef::Delete(id::domain()));
            })
            .build(&mut graph);
    let service =
        GoogleCloudRunV2Service::new(id::service(), "Cloud Run hello service", provider.clone())
            .project(run_api.project())
            .location(REGION)
            .name("hello")
            .ingress("INGRESS_TRAFFIC_ALL")
            .deletion_protection(false)
            .template(Field::list([GoogleCloudRunV2ServiceInputsTemplateInputFields {
                containers: Field::list(
                    [
                        GoogleCloudRunV2ServiceInputsTemplateInputContainersInputFields::new(
                            "us-docker.pkg.dev/cloudrun/container/hello",
                        ),
                    ],
                ).into(),
                ..Default::default()
            }]))
            .build(&mut graph);
    GoogleCloudRunV2ServiceIamMember::new(
        NodeId::new("2b5f39e8-436e-4e0b-a838-478d0a610ea3"),
        "public invoker permission",
        provider.clone(),
    )
        .project(service.project())
        .location(service.location())
        .name(service.name())
        .role("roles/run.invoker")
        .member("allUsers")
        .build(&mut graph);
    let domain =
        GoogleCloudRunDomainMapping::new(id::domain(), "Cloud Run domain mapping", provider.clone())
            .project(service.project())
            .location(service.location())
            .name(DOMAIN)
            .metadata(
                Field::list(
                    [GoogleCloudRunDomainMappingInputsMetadataInputFields::new(service.project().required())],
                ),
            )
            .spec(Field::list([GoogleCloudRunDomainMappingInputsSpecInputFields::new(service.name())]))
            .with(|d| d.after(EventRef::Node(verification.node().clone())))
            .build(&mut graph);
    GoogleDnsRecordSet::new(
        NodeId::new("4d589d08-95e3-4402-ae03-2a0ab3f9c8e2"),
        "DNS record for the domain mapping",
        provider,
    )
        .project(DNS_PROJECT)
        .managed_zone(DNS_ZONE)
        .name(format!("{DOMAIN}."))
        .type_("CNAME")
        .ttl(300.0)
        .rrdatas(Field::list([domain.status().get(0).resource_records().get(0).rrdata()]))
        .build(&mut graph);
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
