use {
    adastra::*,
    crate::Host,
    serde_json::json,
    std::path::PathBuf,
};

const NULL_TYPE: &str = "exterra:null:null_resource";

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
    return providers().join("null");
}

fn created_inputs<'a>(plan: &'a DiffReport, id: &str) -> &'a Value {
    return plan.actions.iter().find_map(|a| match a {
        Action::Create(create) if create.node == NodeId::new(id) => Some(&create.inputs),
        _ => None,
    }).unwrap_or_else(|| panic!("no create for {id} in {plan:?}"));
}

#[test]
fn downloads_are_checked_against_the_lock() {
    let dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../target/test-providers-tampered"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut lock: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixture("adastra-lock.json")).unwrap()).unwrap();
    lock["providers"].as_object_mut().unwrap().retain(|k, _| k == "null");
    for sum in lock["providers"]["null"]["sha256"].as_object_mut().unwrap().values_mut() {
        *sum = json!("0".repeat(64));
    }
    let tampered = dir.join("lock.json");
    std::fs::write(&tampered, lock.to_string()).unwrap();
    let err = crate::download(crate::download::Download {
        lock: &tampered,
        download_to: &dir,
        ..Default::default()
    }).unwrap_err().to_string();
    assert!(err.contains("checksum mismatch"), "{err}");
    assert!(!dir.join("null").exists());
    std::fs::write(&tampered, json!({
        "providers": {
            "null": {
                "source": "example/null@1.0.0",
                "sha256": {
                }
            }
        }
    }).to_string()).unwrap();
    let err = crate::download(crate::download::Download {
        lock: &tampered,
        download_to: &dir,
        add: Some("hashicorp/null@3.2.4"),
        ..Default::default()
    }).unwrap_err().to_string();
    assert!(err.contains("already has a provider named null from example/null@1.0.0"), "{err}");
}

#[test]
fn downloads_are_checked_against_the_signers() {
    let dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../target/test-providers-unsigned"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut lock: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixture("adastra-lock.json")).unwrap()).unwrap();
    lock["providers"].as_object_mut().unwrap().retain(|k, _| k == "null");
    let lock_path = dir.join("adastra-lock.json");
    std::fs::write(&lock_path, lock.to_string()).unwrap();
    let mut signers: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixture("adastra-signers.json")).unwrap()).unwrap();
    for signer in signers["signers"].as_array_mut().unwrap() {
        signer["providers"] = json!(["registry.terraform.io/hashicorp/local"]);
        let (key, _) =
            <pgp::composed::SignedPublicKey as pgp::composed::Deserializable>::from_string(
                signer["public_key"].as_str().unwrap(),
            ).unwrap();
        let rearmored = key.to_armored_string(pgp::composed::ArmorOptions::default()).unwrap();
        assert_ne!(signer["public_key"].as_str().unwrap(), rearmored, "a different export of the same key");
        signer["public_key"] = json!(rearmored);
    }
    let signers_path = dir.join("adastra-signers.json");
    std::fs::write(&signers_path, signers.to_string()).unwrap();
    let download = crate::download::Download {
        lock: &lock_path,
        download_to: &dir,
        signers: Some(&signers_path),
        ..Default::default()
    };
    let err = crate::download(download).unwrap_err().to_string();
    assert!(
        err.contains("isn't signed by a key the signers file allows for registry.terraform.io/hashicorp/null"),
        "{err}"
    );
    assert!(!dir.join("null").exists());
    crate::download(crate::download::Download {
        add_signer: true,
        ..download
    }).unwrap();
    assert!(dir.join("null").exists());
    let signers: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&signers_path).unwrap()).unwrap();
    let entries = signers["signers"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "the registry's export matched the stored key: {signers}");
    let key = &entries[0];
    assert_eq!(
        key["providers"],
        json!(["registry.terraform.io/hashicorp/local", "registry.terraform.io/hashicorp/null"])
    );
    assert_eq!(key["source"], json!("HashiCorp"));
    crate::download(download).unwrap();
}

#[test]
fn downloads_need_a_full_provider_reference() {
    let err = crate::download(crate::download::Download {
        lock: &PathBuf::from("/nonexistent/lock.json"),
        download_to: &PathBuf::from("/nonexistent"),
        add: Some("hashicorp/null"),
        ..Default::default()
    }).unwrap_err();
    assert!(err.to_string().contains("is not `[registry/]namespace/name@version`"), "{err}");
}

fn file_node(id: &str, dir: &std::path::Path, content: Expr) -> NodeDef {
    return NodeDef::new(
        NodeId::new(id),
        id,
        TypeId::new("exterra:local:local_file"),
        Expr::map(
            [("filename", Expr::lit(dir.join(format!("{id}.txt")).to_str().unwrap())), ("content", content)],
        ),
    ).provider_config(Expr::lit(json!({ })));
}

fn fixture(name: &str) -> PathBuf {
    return PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures")).join(name);
}

#[tokio::test]
async fn host_log_handlers_receive_classified_provider_output() {
    let bin = binary().await;
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<crate::ProviderLog>::new()));
    let host = Host::new_with_log(None, {
        let seen = seen.clone();
        let stderr = crate::log_stderr(crate::LogLevel::Error);
        move |l: &crate::ProviderLog| {
            seen.lock().unwrap().push(l.clone());
            stderr(l);
        }
    }).unwrap();
    host.describe("null", &bin, "null_resource").await.unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while seen.lock().unwrap().is_empty() && std::time::Instant::now() < until {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let seen = seen.lock().unwrap();
    assert!(seen.iter().any(|l| l.engine == "null" && l.level == crate::LogLevel::Info), "{seen:?}");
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

async fn local_binary() -> PathBuf {
    unsafe {
        std::env::set_var("TF_LOG", "off")
    };
    return providers().join("local");
}

fn null_node(triggers: serde_json::Value) -> NodeDef {
    return NodeDef::new(
        NodeId::new("n"),
        "n",
        TypeId::new(NULL_TYPE),
        Expr::map([("triggers", Expr::lit(triggers))]),
    ).provider_config(Expr::lit(json!({ })));
}

#[tokio::test]
async fn null_resource_lifecycle_through_exterra() {
    let bin = binary().await;
    let host = Host::new(None).unwrap();
    let mut descs = Vec::new();
    for t in ["null_resource", "data.null_data_source"] {
        descs.push(host.describe("null", &bin, t).await.unwrap());
    }
    assert!(descs[1].is_data_source());
    let ds_code = crate::codegen::render_all(crate::codegen::emit(&descs[1], None).unwrap()).unwrap();
    assert!(ds_code.contains("pub struct DataNullDataSource"));
    let code = crate::codegen::render_all(crate::codegen::emit(&descs[0], None).unwrap()).unwrap();
    assert!(code.contains("pub fn set_triggers("), "{code}");
    let mut reg = Registry::new();
    let ids = host.register_all(&mut reg, &bin, descs).unwrap();
    assert_eq!(ids, vec![TypeId::new(NULL_TYPE), TypeId::new("exterra:null:data.null_data_source")]);
    let mut state = State::new();
    let g1 = Graph::new().root_node(null_node(json!({
        "a": "1"
    })));
    let report = apply(&g1, &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 1,
        ..Default::default()
    });
    let first = state.current(&NodeId::new("n")).unwrap().clone();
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
    assert_eq!(state.current(&NodeId::new("n")).unwrap().outputs["id"], json!(first_id));
    let g2 = Graph::new().root_node(null_node(json!({
        "a": "2"
    })));
    let planned = diff(&g2, &state, &reg).await.unwrap();
    assert!(
        matches!(&planned.actions[0], Action:: Create(CreateAction {
            node,
            replaces: Some(InstanceId(1)),
            changes,
            ..
        }) if node == & NodeId:: new("n") && changes.iter().any(|c| c.path.to_string().starts_with("triggers/a"))),
        "{planned:?}"
    );
    assert_eq!(planned.actions.len(), 2, "{planned:?}");
    let forced = diff_with(&g1, &state, &reg, &Options::default().replace(NodeId::new("n"))).await.unwrap();
    assert!(matches!(forced.actions[0], Action::Create(CreateAction { forced: true, .. })), "{forced:?}");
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
            .any(
                |e| matches!(
                    e,
                    Event:: Planned(
                        PlannedEvent { plan: Intent::Replace(ReplaceIntent { reason: Some(r), .. }), .. }
                    ) if r.starts_with("provider")
                )
            )
    );
    let second = state.current(&NodeId::new("n")).unwrap();
    assert_ne!(second.outputs["id"], json!(first_id));
    assert!(state.node(&NodeId::new("n")).unwrap().previous.is_empty());
    let mut other = State::new();
    let res = import(&g2, &mut other, &reg, &NodeId::new("n"), &json!({
        "id": second.outputs["id"]
    })).await;
    assert!(matches!(res, Err(ApplyError::Op(OpFailure { action: Op::Import, .. }))), "{res:?}");
    let public = sanitize(&state, &reg).unwrap();
    assert!(public.is_sanitized());
    let report = apply(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        deleted: 1,
        forgotten: 0,
        ..Default::default()
    });
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn operations_on_one_provider_run_concurrently() {
    let bin = binary().await;
    let host = Host::new(None).unwrap();
    let mut reg = Registry::new();
    host.register_all(&mut reg, &bin, vec![host.describe("null", &bin, "null_resource").await.unwrap()]).unwrap();
    let mut g = Graph::new();
    for i in 0 .. 8 {
        g =
            g.root_node(
                NodeDef::new(
                    NodeId::new(format!("n{i}")),
                    format!("n{i}"),
                    TypeId::new(NULL_TYPE),
                    Expr::map([("triggers", Expr::lit(json!({
                        "i": i.to_string()
                    })))]),
                ).provider_config(Expr::lit(json!({ }))),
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

#[tokio::test]
async fn planning_asks_the_provider_and_passes_unknowns_through() {
    let bin = local_binary().await;
    let host = Host::new(None).unwrap();
    let desc = host.describe("local", &bin, "local_file").await.unwrap();
    let mut reg = Registry::new();
    host.register_all(&mut reg, &bin, vec![desc]).unwrap();
    let dir =
        PathBuf::from(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../target/test-local-files"),
        ).join(std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_nanos().to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let dir = scopeguard(dir);
    let graph =
        Graph::new()
            .root_node(file_node("a", dir.path(), Expr::lit("hello")))
            .root_node(file_node("b", dir.path(), Expr::strong(NodeId::new("a"), "file_permission")))
            .root_node(file_node("c", dir.path(), Expr::strong(NodeId::new("a"), "id")));
    let plan = diff(&graph, &State::new(), &reg).await.unwrap();
    assert_eq!(plan.actions.len(), 3, "{plan:?}");
    assert_eq!(created_inputs(&plan, "b")["content"], Value::from("0777"));
    assert_eq!(created_inputs(&plan, "c")["content"], Value::Unknown);
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none(), "planning must not create files");
    let mut state = State::new();
    apply(&graph, &mut state, &reg).await.unwrap();
    assert_eq!(std::fs::read_to_string(dir.path().join("b.txt")).unwrap(), "0777");
    assert!(diff(&graph, &state, &reg).await.unwrap().is_empty());
    let changed =
        Graph::new()
            .root_node(file_node("a", dir.path(), Expr::lit("changed")))
            .root_node(file_node("b", dir.path(), Expr::strong(NodeId::new("a"), "file_permission")))
            .root_node(file_node("c", dir.path(), Expr::strong(NodeId::new("a"), "id")));
    let plan = diff(&changed, &state, &reg).await.unwrap();
    assert!(plan.actions.iter().any(|a| matches!(a, Action:: Create(CreateAction {
        node,
        replaces: Some(_),
        ..
    }) if * node == NodeId:: new("a"))), "{plan:?}");
    assert_eq!(created_inputs(&plan, "a")["content"], Value::from("changed"));
    assert_eq!(std::fs::read_to_string(dir.path().join("a.txt")).unwrap(), "hello");
    let public = sanitize(&state, &reg).unwrap();
    let plan = diff(&changed, &public, &reg).await.unwrap();
    assert!(
        plan.actions.iter().any(|a| matches!(a, Action:: Update(update) if update.node == NodeId:: new("a"))),
        "{plan:?}"
    );
    assert_eq!(plan.actions.len(), 3, "{plan:?}");
    assert!(plan.actions.iter().all(|a| match a {
        Action::Update(update) if update.node != NodeId::new("a") => update.inputs["content"].is_unknown(),
        _ => true,
    }), "without the provider, computed outputs of a changing node are unknown to its readers: {plan:?}");
    let hidden =
        Graph::new()
            .root_node(
                file_node(
                    "a",
                    dir.path(),
                    Expr::lit("hello"),
                ).provider_config(Expr::map([("secret", Expr::redacted())])),
            )
            .root_node(file_node("b", dir.path(), Expr::strong(NodeId::new("a"), "file_permission")))
            .root_node(file_node("c", dir.path(), Expr::strong(NodeId::new("a"), "id")))
            .root_node(file_node("d", dir.path(), Expr::redacted()));
    let plan = diff(&hidden, &public, &reg).await.unwrap();
    assert!(
        matches!(created_inputs(&plan, "d")["content"], Value::Redacted(None)) && plan.actions.len() == 1,
        "{plan:?}"
    );
    let plan = diff(&hidden, &State::new(), &reg).await.unwrap();
    assert_eq!(plan.actions.len(), 4, "{plan:?}");
    assert_eq!(created_inputs(&plan, "b")["content"], Value::Unknown);
    assert!(std::fs::read_dir(dir.path()).unwrap().count() == 3, "planning must not create files");
}

fn providers() -> PathBuf {
    static DOWNLOADED: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    return DOWNLOADED.get_or_init(|| {
        let dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../target/test-providers"));
        crate::download(crate::download::Download {
            lock: &fixture("adastra-lock.json"),
            download_to: &dir,
            signers: Some(&fixture("adastra-signers.json")),
            ..Default::default()
        }).unwrap();
        return dir;
    }).clone();
}

async fn refresh(state: &mut State, reg: &Registry) -> Result<RefreshReport, ApplyError> {
    return adastra::refresh(std::mem::take(state), reg).await.store(state);
}

fn scopeguard(dir: PathBuf) -> TempDir {
    return TempDir(dir);
}

struct TempDir(PathBuf);

impl TempDir {
    fn path(&self) -> &std::path::Path {
        return &self.0;
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn terraform_state_is_adopted_without_changes() {
    let bin = binary().await;
    let host = Host::new(None).unwrap();
    let mut reg = Registry::new();
    host.register_all(&mut reg, &bin, vec![host.describe("null", &bin, "null_resource").await.unwrap()]).unwrap();
    let child =
        NodeDef::new(
            NodeId::new("child"),
            "child",
            TypeId::new(NULL_TYPE),
            Expr::map([("triggers", Expr::map([("parent", Expr::strong(NodeId::new("base"), "id"))]))]),
        ).provider_config(Expr::lit(json!({ })));
    let base =
        NodeDef::new(
            NodeId::new("base"),
            "base",
            TypeId::new(NULL_TYPE),
            Expr::map([("triggers", Expr::map([("a", Expr::lit("1"))]))]),
        ).provider_config(Expr::lit(json!({ })));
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
    let addresses = [(NodeId::new("base"), "null_resource.base"), (NodeId::new("child"), "null_resource.child")];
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
    assert_eq!(adopted, vec![NodeId::new("base"), NodeId::new("child")]);
    let base = state.current(&NodeId::new("base")).unwrap();
    assert_eq!(base.outputs["id"], json!("100"));
    let held = &state.current(&NodeId::new("child")).unwrap().refs;
    assert_eq!(held, &vec![InstanceRef {
        node: NodeId::new("base"),
        instance: Some(base.id),
        strong: true,
    }]);
    let plan = adastra::diff(&graph, &state, &reg).await.unwrap();
    assert!(plan.is_empty(), "{plan:?}");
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
    let d = host.describe("null", &bin, "null_resource").await.unwrap();
    let mut reg = Registry::new();
    let ids = host.register_generated(&mut reg, &bin, "null", &[("null_resource", &d.hash())]).await.unwrap();
    assert_eq!(ids, vec![TypeId::new(NULL_TYPE)]);
    let mut other = Registry::new();
    let err = host.register_generated(&mut other, &bin, "null", &[("null_resource", "0000")]).await.unwrap_err();
    assert!(err.to_string().contains("different shape"), "{err}");
    assert!(!other.contains(&TypeId::new(NULL_TYPE)));
}

#[tokio::test]
async fn without_a_type_list_every_resource_and_data_source_is_generated() {
    let bin = binary().await;
    let host = Host::new(None).unwrap();
    assert_eq!(host.list(&bin).await.unwrap(), vec!["null_resource", "data.null_data_source"]);
    let descs = crate::fetch::describe(&bin, "null", None).await.unwrap();
    let ids: Vec<&str> = descs.iter().map(|d| d.resource_type.as_str()).collect();
    assert_eq!(ids, vec!["null_resource", "data.null_data_source"]);
    let descs: Vec<crate::codegen::Described> = descs.into_iter().map(|d| crate::codegen::Described {
        desc: d,
        fields: Default::default(),
    }).collect();
    let code = crate::codegen::generate_all(&descs, Default::default()).unwrap();
    assert!(code.contains("pub struct BuildNullResource {"), "{code}");
    assert!(code.contains("pub struct BuildDataNullDataSource {"), "{code}");
}
