#![cfg(feature = "app")]

use {
    adastra::{
        app::{
            Command,
            Error,
            Format,
            RenderDiffArgs,
            run,
        },
        store::FileStore,
        *,
    },
    serde_json::json,
    std::{
        collections::BTreeSet,
        path::PathBuf,
        sync::{
            Arc,
            Mutex,
        },
    },
};

#[tokio::test]
async fn a_held_lock_stops_other_runs_until_unlocked() {
    let mut registry = Registry::new();
    registry.register_untyped(TypeId::new("live"), Live(Default::default())).unwrap();
    let graph =
        Graph
        ::new().root_node(
            NodeDef::new(NodeId::new("a"), "a", TypeId::new("live"), Expr::map([("size", Expr::lit(1))])),
        );
    let path = scratch("lock");
    let store = FileStore::new(&path);
    let options = Options::default().log(Log::silent());
    store.lock("someone else").await.unwrap();
    let err = run(Command::Apply(Default::default()), &graph, &registry, &store, &options).await.unwrap_err();
    assert!(matches!(err, Error:: Store(StoreError:: Locked(ref h)) if h.contains("someone else")), "{err}");
    assert!(!path.exists(), "nothing ran");
    run(Command::Unlock, &graph, &registry, &store, &options).await.unwrap();
    run(Command::Apply(Default::default()), &graph, &registry, &store, &options).await.unwrap();
    store.lock("next").await.unwrap();
}
struct Broken;

impl ResourceType for Broken {
    async fn create(&self, _ctx: &OpContext, _inputs: &Json) -> Result<Created, OpError> {
        return Err(OpError::Failed("quota exceeded\nsecond line".into()));
    }

    async fn delete(&self, _ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
        return Ok(());
    }

    fn schema(&self) -> Schema {
        return Schema::new().input(Pattern::root(), ChangePolicy::Update);
    }

    async fn update(&self, _ctx: &OpContext, _instance: &InstanceView, _inputs: &Json) -> Result<Created, OpError> {
        return Err(OpError::Failed("quota exceeded".into()));
    }
}

#[tokio::test]
async fn commands_apply_refresh_and_destroy_through_the_store() {
    let live = Arc::new(Mutex::new(BTreeSet::new()));
    let mut registry = Registry::new();
    registry.register_untyped(TypeId::new("live"), Live(live.clone())).unwrap();
    let graph =
        Graph::new()
            .root_node(
                NodeDef::new(NodeId::new("a"), "a", TypeId::new("live"), Expr::map([("size", Expr::lit(1))])),
            )
            .root_node(
                NodeDef::new(NodeId::new("b"), "b", TypeId::new("live"), Expr::map([("size", Expr::lit(2))])),
            );
    let path = scratch("commands");
    let store = FileStore::new(&path);
    let options = Options::default().log(Log::silent());
    run(Command::Diff(Default::default()), &graph, &registry, &store, &options).await.unwrap();
    let plan = scratch("plan.json");
    std::fs::write(
        &plan,
        serde_json::to_string(&diff(&graph, &State::default(), &registry).await.unwrap()).unwrap(),
    ).unwrap();
    for format in [None, Some(Format::Ansi), Some(Format::Plain), Some(Format::Markdown), Some(Format::Json)] {
        run(Command::RenderDiff(RenderDiffArgs {
            plan: plan.clone(),
            format: format,
        }), &graph, &registry, &store, &options).await.unwrap();
    }
    std::fs::write(&plan, "{").unwrap();
    assert!(matches!(run(Command::RenderDiff(RenderDiffArgs {
        plan: plan.clone(),
        format: None,
    }), &graph, &registry, &store, &options).await, Err(Error::Plan(_))));
    assert!(!path.exists(), "diff does not save");
    assert!(live.lock().unwrap().is_empty());
    run(Command::Apply(Default::default()), &graph, &registry, &store, &options).await.unwrap();
    assert_eq!(*live.lock().unwrap(), BTreeSet::from(["a".to_string(), "b".to_string()]));
    let (state, _) = store.load().await.unwrap();
    assert_eq!(state.current(&NodeId::new("b")).unwrap().outputs["size"], json!(2));
    live.lock().unwrap().remove("a");
    run(Command::Refresh(Default::default()), &graph, &registry, &store, &options).await.unwrap();
    let (state, _) = store.load().await.unwrap();
    assert!(state.current(&NodeId::new("a")).is_none(), "refresh forgets what vanished");
    run(Command::Destroy(Default::default()), &graph, &registry, &store, &options).await.unwrap();
    assert!(live.lock().unwrap().is_empty());
    let (state, _) = store.load().await.unwrap();
    assert!(state.nodes.is_empty());
}

#[tokio::test]
async fn failed_operations_are_summarized_once_the_run_ends() {
    let mut registry = Registry::new();
    registry.register_untyped(TypeId::new("broken"), Broken).unwrap();
    let graph =
        Graph::new()
            .root_node(
                NodeDef::new(NodeId::new("a"), "a", TypeId::new("broken"), Expr::map([("size", Expr::lit(1))])),
            )
            .root_node(
                NodeDef::new(NodeId::new("b"), "b", TypeId::new("broken"), Expr::map([("size", Expr::lit(2))])),
            );
    let store = FileStore::new(scratch("failed"));
    let options = Options::default().log(Log::silent());
    let err = run(Command::Apply(Default::default()), &graph, &registry, &store, &options).await.unwrap_err();
    let Error::Failed(failures) = &err else {
        panic!("{err:?}");
    };
    assert!((1 ..= 2).contains(&failures.count), "{}", failures.count);
    assert_eq!(err.to_string(), format!("operations failed: {}", failures.count));
    store.lock("next").await.unwrap();
}

#[tokio::test]
async fn finished_operations_are_saved_while_the_run_goes_on() {
    let path = scratch("progress");
    let mut registry = Registry::new();
    registry.register_untyped(TypeId::new("live"), Live(Default::default())).unwrap();
    registry.register_untyped(TypeId::new("waits"), Waits(path.clone())).unwrap();
    let graph =
        Graph::new()
            .node(NodeDef::new(NodeId::new("a"), "a", TypeId::new("live"), Expr::map([("size", Expr::lit(1))])))
            .root_node(
                NodeDef::new(
                    NodeId::new("b"),
                    "b",
                    TypeId::new("waits"),
                    Expr::map([("after", Expr::strong(NodeId::new("a"), "size"))]),
                ),
            );
    let store = FileStore::new(&path);
    run(Command::Apply(Default::default()), &graph, &registry, &store, &Options::default().log(Log::silent()))
        .await
        .unwrap();
    let (state, _) = store.load().await.unwrap();
    assert!(state.current(&NodeId::new("b")).is_some());
}

struct Live(Arc<Mutex<BTreeSet<String>>>);

impl ResourceType for Live {
    async fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        if !ctx.dry {
            self.0.lock().unwrap().insert(ctx.node.to_string());
        }
        return Ok(Created {
            hold: None,
            outputs: Value::from(inputs.clone()),
            provider_state: Value::Null,
        });
    }

    async fn delete(&self, ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
        self.0.lock().unwrap().remove(&ctx.node.to_string());
        return Ok(());
    }

    async fn refresh(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Option<Observed>, OpError> {
        if !self.0.lock().unwrap().contains(&ctx.node.to_string()) {
            return Ok(None);
        }
        return Ok(Some(Observed {
            inputs: instance.inputs.clone(),
            outputs: instance.outputs.clone(),
            provider_state: instance.provider_state.clone(),
        }));
    }

    fn schema(&self) -> Schema {
        return Schema::new().input(Pattern::root(), ChangePolicy::Update);
    }

    async fn update(&self, _ctx: &OpContext, _instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        return Ok(Created {
            hold: None,
            outputs: Value::from(inputs.clone()),
            provider_state: Value::Null,
        });
    }
}

#[tokio::test]
async fn saving_over_a_newer_state_is_a_conflict() {
    let store = FileStore::new(scratch("conflict"));
    let (state, first) = store.load().await.unwrap();
    assert_eq!(first, Revision(None));
    let second = store.save(&state, &first).await.unwrap();
    assert!(matches!(store.save(&state, &first).await, Err(StoreError::Conflict)));
    store.save(&state, &second).await.unwrap();
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("adastra-app-test-{}-{name}", std::process::id()));
    _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    return dir.join("state.json");
}

struct Waits(PathBuf);

impl ResourceType for Waits {
    async fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        if !ctx.dry {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                if let Ok((state, _)) = FileStore::new(&self.0).load().await &&
                    state.current(&NodeId::new("a")).is_some() {
                    break;
                }
                if std::time::Instant::now() > until {
                    return Err(OpError::Failed("a was never saved while the run went on".into()));
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
        return Ok(Created {
            hold: None,
            outputs: Value::from(inputs.clone()),
            provider_state: Value::Null,
        });
    }

    async fn delete(&self, _ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
        return Ok(());
    }

    fn schema(&self) -> Schema {
        return Schema::new().input(Pattern::root(), ChangePolicy::Update);
    }

    async fn update(&self, _ctx: &OpContext, _instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        return Ok(Created {
            hold: None,
            outputs: Value::from(inputs.clone()),
            provider_state: Value::Null,
        });
    }
}
