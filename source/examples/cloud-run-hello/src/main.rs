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

    struct Mock {
        log: Arc<Mutex<Vec<String>>>,
    }

    impl ResourceType for Mock {
        fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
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

        fn delete(&self, ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
            self.log.lock().unwrap().push(format!("delete {}", ctx.node));
            return Ok(());
        }

        fn schema(&self) -> Schema {
            return Schema::new(ChangePolicy::Update);
        }

        fn update(&self, _ctx: &OpContext, _instance: &InstanceView, _inputs: &Json) -> Result<Created, OpError> {
            return Err(OpError::RequiresReplace("not expected".into()));
        }
    }

    #[test]
    fn verification_record_is_created_before_and_deleted_before_the_verification() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let graph = super::graph();
        let mut registry = Registry::new();
        for def in &graph.nodes {
            if !registry.contains(&def.type_id) {
                registry.register(def.type_id.clone(), Box::new(Mock { log: log.clone() })).unwrap();
            }
        }
        let options = Options {
            log: Log::silent(),
            ..Options::default()
        };
        let take = || std::mem::take(&mut *log.lock().unwrap());
        let at = |log: &[String], entry: &str| log.iter().position(|l| l == entry).unwrap();
        let (state, result) = adastra::apply_with(&graph, State::new(), &registry, &options).into_parts();
        result.unwrap();
        let created = take();
        assert!(at(&created, "create verification_dns") < at(&created, "create verification"), "{created:?}");
        assert!(at(&created, "create verification") < at(&created, "create domain"), "{created:?}");
        let (state, result) = adastra::apply_with(&Graph::new(), state, &registry, &options).into_parts();
        result.unwrap();
        let deleted = take();
        assert!(at(&deleted, "delete verification_dns") < at(&deleted, "delete verification"), "{deleted:?}");
        assert!(at(&deleted, "delete domain") < at(&deleted, "delete verification"), "{deleted:?}");
        assert!(state.nodes.is_empty());
    }
}

use {
    adastra::{
        EventRef,
        Field,
        Graph,
        Refs,
        Registry,
        State,
    },
    adastra_exterra::Host,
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
    std::path::Path,
};

const DNS_PROJECT: &str = "my-project";
const DNS_ZONE: &str = "my-zone";
const DOMAIN: &str = "hello.example.com";
const PROJECT: &str = "my-project";
const REGION: &str = "us-central1";
const STATE: &str = "state.json";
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
            format!("{}_api", service.split('.').next().unwrap_or(service)).as_str(),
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
        DataGoogleSiteVerificationToken::new("verification_token", provider.clone())
            .type_("INET_DOMAIN")
            .identifier(VERIFIED_DOMAIN)
            .verification_method("DNS_TXT")
            .with(|d| d.after(EventRef::Node(verification_api.node().clone())))
            .build(&mut graph);
    let token_dns =
        GoogleDnsRecordSet::new("verification_dns", provider.clone())
            .project(DNS_PROJECT)
            .managed_zone(DNS_ZONE)
            .name(format!("{VERIFIED_DOMAIN}."))
            .type_("TXT")
            .ttl(300.0)
            .rrdatas(Field::list([token.token().required()]))
            .build(&mut graph);
    let verification =
        GoogleSiteVerificationWebResource::new("verification", provider.clone())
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
                    .delete_after(EventRef::Delete("domain".into()));
            })
            .build(&mut graph);
    let service =
        GoogleCloudRunV2Service::new("service", provider.clone())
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
    GoogleCloudRunV2ServiceIamMember::new("public", provider.clone())
        .project(service.project())
        .location(service.location())
        .name(service.name())
        .role("roles/run.invoker")
        .member("allUsers")
        .build(&mut graph);
    let domain =
        GoogleCloudRunDomainMapping::new("domain", provider.clone())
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
    GoogleDnsRecordSet::new("dns", provider)
        .project(DNS_PROJECT)
        .managed_zone(DNS_ZONE)
        .name(format!("{DOMAIN}."))
        .type_("CNAME")
        .ttl(300.0)
        .rrdatas(Field::list([domain.status().get(0).resource_records().get(0).rrdata()]))
        .build(&mut graph);
    return graph;
}

fn main() -> Result<(), anyhow::Error> {
    let command = std::env::args().nth(1).unwrap_or_default();
    let graph = graph();
    let mut registry = Registry::new();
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
        _ => anyhow::bail!("usage: cloud-run-hello plan|refresh|apply|destroy"),
    };
    let outcome = adastra::apply(&graph, state, &registry);
    std::fs::write(STATE, serde_json::to_string_pretty(&outcome.state.to_json())?)?;
    let (state, result) = outcome.into_parts();
    println!("{:?}", result?);
    if let Some(s) = state.current(&"service".into()) {
        println!("Service URL: {}", s.outputs["uri"]);
    }
    return Ok(());
}
