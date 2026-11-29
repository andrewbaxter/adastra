use std::path::Path;
use adastra::{
    Field,
    Graph,
    Registry,
    State,
};
use adastra_exterra::Host;
use crate::google::GoogleProviderFields;
use crate::google::google_cloud_run_domain_mapping::{
    GoogleCloudRunDomainMapping,
    GoogleCloudRunDomainMappingInputsMetadataInputFields,
    GoogleCloudRunDomainMappingInputsSpecInputFields,
};
use crate::google::google_cloud_run_v2_service::{
    GoogleCloudRunV2Service,
    GoogleCloudRunV2ServiceInputsTemplateInputContainersInputFields,
    GoogleCloudRunV2ServiceInputsTemplateInputFields,
};
use crate::google::google_cloud_run_v2_service_iam_member::GoogleCloudRunV2ServiceIamMember;
use crate::google::google_dns_record_set::GoogleDnsRecordSet;
use crate::google::google_project_service::GoogleProjectService;

mod google {
    include!(concat!(env!("OUT_DIR"), "/google.rs"));
}

const PROJECT: &str = "my-project";
const REGION: &str = "us-central1";
const DOMAIN: &str = "hello.example.com";
const STATE: &str = "state.json";

fn main() -> Result<(), anyhow::Error> {
    let provider = GoogleProviderFields {
        project: PROJECT.into(),
        region: REGION.into(),
        ..Default::default()
    };
    let mut graph = Graph::new();
    let api =
        GoogleProjectService::new("run_api", provider.clone())
            .project(PROJECT)
            .service("run.googleapis.com")
            .disable_on_destroy(false)
            .build(&mut graph);
    let service =
        GoogleCloudRunV2Service::new("service", provider.clone())
            .project(api.project())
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
            .build(&mut graph);
    GoogleDnsRecordSet::new("dns", provider)
        .project(PROJECT)
        .managed_zone("my-zone")
        .name(format!("{DOMAIN}."))
        .type_("CNAME")
        .ttl(300.0)
        .rrdatas(Field::list([domain.status().get(0).resource_records().get(0).rrdata()]))
        .build(&mut graph);
    let mut registry = Registry::new();
    google::register(&Host::new(None)?, &mut registry)?;
    let state = if Path::new(STATE).exists() {
        State::from_json(serde_json::from_str(&std::fs::read_to_string(STATE)?)?)?
    } else {
        State::new()
    };
    let outcome = adastra::apply(&graph, state, &registry);
    std::fs::write(STATE, serde_json::to_string_pretty(&outcome.state.to_json())?)?;
    let (state, result) = outcome.into_parts();
    println!("{:?}", result?);
    if let Some(s) = state.current(&"service".into()) {
        println!("Service URL: {}", s.outputs["uri"]);
    }
    if let Some(d) = state.current(&"domain".into()) {
        for r in d.outputs["status"][0]["resource_records"].as_array().into_iter().flatten() {
            println!("{} {} {}", r["name"], r["type"], r["rrdata"]);
        }
    }
    return Ok(());
}
