use {
    adastra::*,
    crate::{
        Host,
        schema::ProviderSource,
    },
    serde_json::json,
    std::path::PathBuf,
};

const NULL_TYPE: &str = "exterra:hashicorp/null:null_resource";

async fn apply(graph: &Graph, state: &mut State, reg: &Registry) -> Result<Report, ApplyError> {
    return adastra::apply(graph, std::mem::take(state), reg).await.store(state);
}

async fn apply_with(graph: &Graph, state: &mut State, reg: &Registry, opts: &Options) -> Result<Report, ApplyError> {
    return adastra::apply_with(graph, std::mem::take(state), reg, opts).await.store(state);
}

async fn binary() -> PathBuf {
    unsafe {
        std::env::set_var("TF_LOG", "off")
    };
    crate::download(&providers(), &["hashicorp/null@3.2.4"]).unwrap();
    return source().find(&providers()).await.unwrap();
}

async fn import(
    graph: &Graph,
    state: &mut State,
    reg: &Registry,
    node: &NodeId,
    id: &Json,
) -> Result<InstanceId, ApplyError> {
    return adastra::import(graph, std::mem::take(state), reg, node, id).await.store(state).map(Option::unwrap);
}

fn null_node(triggers: serde_json::Value) -> NodeDef {
    return NodeDef::new(
        "n",
        NULL_TYPE,
        Expr::map([("provider", Expr::lit(json!({ }))), ("triggers", Expr::lit(triggers))]),
    );
}

#[tokio::test]
async fn null_resource_lifecycle_through_exterra() {
    let bin = binary().await;
    let host = Host::new(None).unwrap();
    let mut descs = Vec::new();
    for t in ["null_resource", "data.null_data_source"] {
        descs.push(host.describe(&source(), &bin, t).await.unwrap());
    }
    assert!(descs[1].is_data_source());
    let ds_code = crate::codegen::emit(&descs[1], None).unwrap();
    assert!(ds_code.contains("pub struct DataNullDataSource"));
    let code = crate::codegen::emit(&descs[0], None).unwrap();
    assert!(code.contains("pub fn triggers(self"));
    let mut reg = Registry::new();
    let ids = host.register_all(&mut reg, &bin, descs).unwrap();
    assert_eq!(ids, vec![TypeId::from(NULL_TYPE), TypeId::from("exterra:hashicorp/null:data.null_data_source")]);
    let mut state = State::new();
    let g1 = Graph::new().root_node(null_node(json!({
        "a": "1"
    })));
    let report = apply(&g1, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 1,
        ..Default::default()
    });
    let first = state.current(&"n".into()).unwrap().clone();
    let first_id = first.outputs["id"].as_str().unwrap().to_string();
    assert!(!first_id.is_empty());
    assert_eq!(first.outputs["triggers"], json!({
        "a": "1"
    }));
    assert!(matches!(first.provider_state["schema_version"], Value::Number(_)));
    assert_eq!(apply(&g1, &mut state, &reg).await.unwrap(), Report::default());
    assert!(diff(&g1, &state, &reg).await.unwrap().is_empty());
    let r = refresh(&mut state, &reg).await.unwrap();
    assert_eq!(r, RefreshReport {
        refreshed: 1,
        ..Default::default()
    });
    assert_eq!(state.current(&"n".into()).unwrap().outputs["id"], json!(first_id));
    let g2 = Graph::new().root_node(null_node(json!({
        "a": "2"
    })));
    let lines: Vec<String> =
        diff(&g2, &state, &reg).await.unwrap().actions.iter().map(|a| a.to_string()).collect();
    assert!(lines[0].starts_with("replace n#1"), "{lines:?}");
    assert!(lines[0].contains("changed: triggers/a"), "{lines:?}");
    assert_eq!(lines.len(), 2, "{lines:?}");
    let forced = diff_with(&g1, &state, &reg, &Options::default().replace("n")).await.unwrap();
    assert!(forced.actions[0].to_string().ends_with("(forced)"), "{forced}");
    let events = Collect::default();
    let report = apply_with(&g2, &mut state, &reg, &Options::default().log(events.log())).await.unwrap();
    assert_eq!(report, Report {
        created: 1,
        deleted: 1,
        ..Default::default()
    });
    assert!(
        events
            .events()
            .iter()
            .any(|e| matches!(e, Event::Planned { plan, .. } if plan.starts_with("replace (provider")))
    );
    let second = state.current(&"n".into()).unwrap();
    assert_ne!(second.outputs["id"], json!(first_id));
    assert!(state.node(&"n".into()).unwrap().previous.is_empty());
    let mut other = State::new();
    let res = import(&g2, &mut other, &reg, &"n".into(), &json!({
        "id": second.outputs["id"],
        "provider": {
        }
    })).await;
    assert!(matches!(res, Err(ApplyError::Op { action: Op::Import, .. })), "{res:?}");
    let public = sanitize(&state, &reg).unwrap();
    assert!(public.is_sanitized());
    let report = apply(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        deleted: 1,
        forgotten: 1,
        ..Default::default()
    });
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn operations_on_one_provider_run_concurrently() {
    let bin = binary().await;
    let host = Host::new(None).unwrap();
    let mut reg = Registry::new();
    host
        .register_all(&mut reg, &bin, vec![host.describe(&source(), &bin, "null_resource").await.unwrap()])
        .unwrap();
    let mut g = Graph::new();
    for i in 0 .. 8 {
        g =
            g.root_node(
                NodeDef::new(
                    format!("n{i}"),
                    NULL_TYPE,
                    Expr::map([("provider", Expr::lit(json!({ }))), ("triggers", Expr::lit(json!({
                        "i": i.to_string()
                    })))]),
                ),
            );
    }
    let mut state = State::new();
    let opts = Options::default().parallelism(8);
    let report = apply_with(&g, &mut state, &reg, &opts).await.unwrap();
    assert_eq!(report, Report {
        created: 8,
        ..Default::default()
    });
    let ids: std::collections::BTreeSet<String> =
        state.instances().map(|(_, i)| i.outputs["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids.len(), 8, "every create got its own id");
    let report = apply_with(&Graph::new(), &mut state, &reg, &opts).await.unwrap();
    assert_eq!(report.deleted, 8);
}

fn providers() -> PathBuf {
    return PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../target/test-providers"));
}

async fn refresh(state: &mut State, reg: &Registry) -> Result<RefreshReport, ApplyError> {
    return adastra::refresh(std::mem::take(state), reg).await.store(state);
}

fn source() -> ProviderSource {
    return ProviderSource::new("hashicorp/null", "3.2.4").unwrap();
}

#[tokio::test]
async fn terraform_state_is_adopted_without_changes() {
    let bin = binary().await;
    let host = Host::new(None).unwrap();
    let mut reg = Registry::new();
    host
        .register_all(&mut reg, &bin, vec![host.describe(&source(), &bin, "null_resource").await.unwrap()])
        .unwrap();
    let child =
        NodeDef::new(
            "child",
            NULL_TYPE,
            Expr::map(
                [
                    ("provider", Expr::lit(json!({ }))),
                    ("triggers", Expr::map([("parent", Expr::strong("base", "id"))])),
                ],
            ),
        );
    let base =
        NodeDef::new(
            "base",
            NULL_TYPE,
            Expr::map(
                [("provider", Expr::lit(json!({ }))), ("triggers", Expr::map([("a", Expr::lit("1"))]))],
            ),
        );
    let graph = Graph::new().root_node(base).root_node(child);
    let resource = |name: &str, id: &str, triggers: Json| json!({
        "mode": "managed",
        "type": "null_resource",
        "name": name,
        "provider": "provider[\"registry.terraform.io/hashicorp/null\"]",
        "instances":[{
            "schema_version": 0,
            "attributes": {
                "id": id,
                "triggers": triggers
            }
        }]
    });
    let tfstate = json!({
        "version": 4,
        "resources":[resource("child", "200", json!({
            "parent": "100"
        })), resource("base", "100", json!({
            "a": "1"
        }))]
    });
    let addresses = [("base", "null_resource.base"), ("child", "null_resource.child")];
    let opts = Options {
        log: Log::silent(),
        ..Options::default()
    };
    let mut state = State::new();
    let adopted =
        crate::adopt(&graph, std::mem::take(&mut state), &reg, &tfstate, &addresses, &opts)
            .await
            .store(&mut state)
            .unwrap();
    assert_eq!(adopted, vec![NodeId::from("base"), NodeId::from("child")]);
    let base = state.current(&"base".into()).unwrap();
    assert_eq!(base.outputs["id"], json!("100"));
    let held = &state.current(&"child".into()).unwrap().refs;
    assert_eq!(held, &vec![HeldRef {
        node: "base".into(),
        instance: Some(base.id),
        strong: true,
    }]);
    let plan = adastra::diff(&graph, &state, &reg).await.unwrap();
    assert!(plan.is_empty(), "{plan}");
    let again =
        crate::adopt(&graph, std::mem::take(&mut state), &reg, &tfstate, &addresses, &opts)
            .await
            .store(&mut state)
            .unwrap();
    assert!(again.is_empty());
    let err =
        crate::adopt(&graph, State::new(), &reg, &tfstate, &addresses[..1], &opts).await.into_parts().1.unwrap_err();
    assert!(err.to_string().contains("null_resource.child"), "{err}");
}

#[tokio::test]
async fn verified_registration_checks_the_binary_schema() {
    let bin = binary().await;
    let host = Host::new(None).unwrap();
    let d = host.describe(&source(), &bin, "null_resource").await.unwrap();
    let mut reg = Registry::new();
    let ids =
        host
            .register_generated(&mut reg, &providers(), "hashicorp/null@3.2.4", &[("null_resource", &d.hash())])
            .await
            .unwrap();
    assert_eq!(ids, vec![TypeId::from(NULL_TYPE)]);
    let mut other = Registry::new();
    let err =
        host
            .register_generated(&mut other, &providers(), "hashicorp/null@3.2.4", &[("null_resource", "0000")])
            .await
            .unwrap_err();
    assert!(err.to_string().contains("different shape"), "{err}");
    let missing =
        host
            .register_generated(&mut other, &providers(), "hashicorp/null@0.0.1", &[("null_resource", "0000")])
            .await
            .unwrap_err();
    assert!(missing.to_string().contains("adastra-exterra-download --dir"), "{missing}");
    assert!(!other.contains(&TypeId::from(NULL_TYPE)));
}
