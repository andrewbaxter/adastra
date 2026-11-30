use {
    adastra::*,
    serde_json::json,
    std::{
        collections::BTreeMap,
        sync::{
            Arc,
            Mutex,
        },
    },
};

resource!{
    #[type_id = "example:bucket"]
    #[derive(Clone, Default)]
    struct Buckets {
        fetches: Arc<Mutex<u32>>,
        live: Arc<Mutex<BTreeMap<String, (String, Tags)>>>,
        log: Arc<Mutex<Vec<String>>>,
    }
    #[derive(Debug, PartialEq)] inputs {
        name: String,
        region: String,
        #[serde(default)] #[update] tags: BTreeMap < String,
        String >,
    }
    #[derive(Debug, PartialEq)] outputs {
        name: String,
        arn: String,
        tags: BTreeMap < String,
        String >,
        #[serde(default, skip_serializing_if = "Option::is_none")] #[expiring] token: Option < String >,
    }
    #[derive(Debug, PartialEq, Default)]
    state { generation: u32, }
    delete_params {
        #[serde(default)]
        force: bool,
    }
    async fn create(ctx, inputs) {
        let n = self.live.lock().unwrap().len() + 1;
        let arn = format!("arn:{}:{}:{n}", inputs.region, inputs.name);
        let tags = inputs.tags.clone();
        self.live.lock().unwrap().insert(arn.clone(), (inputs.region.clone(), tags.clone()));
        self.log(format!("create {} {}", ctx.node, arn));
        return Ok(Created::with_state(Outputs {
            name: inputs.name.clone(),
            arn: arn,
            tags: tags,
            token: Some("tok-0".into()),
        }, State { generation: 1 }));
    }
    async fn create_dry(_ctx, inputs) {
        let mut outputs = Value::from(json!({
            "name": inputs.name,
            "tags": inputs.tags,
        }));
        outputs["arn"] = Value::Unknown;
        outputs["token"] = Value::Unknown;
        return Ok(outputs);
    }
    async fn delete(ctx, instance, params) {
        let removed = self.live.lock().unwrap().remove(&instance.outputs.arn).is_some();
        if !removed && !params.force {
            return Err(OpError::failed("bucket already gone; pass force"));
        }
        self.log(format!("delete {} {} force={}", ctx.node, instance.outputs.arn, params.force));
        return Ok(());
    }
    async fn fetch(_ctx, instance) {
        *self.fetches.lock().unwrap() += 1;
        return Ok(Outputs {
            token: Some("tok-fresh".into()),
            ..instance.outputs.clone()
        });
    }
    async fn import(_ctx, id) {
        let arn = id.as_str().ok_or("import id must be an arn string")?;
        let live = self.live.lock().unwrap();
        let (region, tags) = live.get(arn).ok_or("no such bucket")?;
        let name = arn.rsplit(':').nth(1).unwrap_or("").to_string();
        return Ok(Observed::new(Inputs {
            name: name.clone(),
            region: region.clone(),
            tags: tags.clone(),
        }, Outputs {
            name: name,
            arn: arn.to_string(),
            tags: tags.clone(),
            token: None,
        }));
    }
    async fn refresh(ctx, instance) {
        self.log(format!("refresh {}", ctx.node));
        let live = self.live.lock().unwrap();
        let Some((_, tags)) = live.get(&instance.outputs.arn) else {
            return Ok(None);
        };
        let mut obs = instance.observed();
        obs.inputs.tags = tags.clone();
        obs.outputs.tags = tags.clone();
        return Ok(Some(obs));
    }
    async fn update(ctx, instance, inputs) {
        if inputs.tags.contains_key("replace") {
            return Err(OpError::RequiresReplace("the service refuses this tag change".into()));
        }
        let tags = inputs.tags.clone();
        let mut live = self.live.lock().unwrap();
        let entry = live.get_mut(&instance.outputs.arn).ok_or("bucket is gone")?;
        entry.1 = tags.clone();
        self.log(format!("update {} gen{}", ctx.node, instance.provider_state.generation + 1));
        return Ok(Created::with_state(Outputs {
            tags: tags,
            token: Some("tok-1".into()),
            ..instance.outputs.clone()
        }, State { generation: instance.provider_state.generation + 1 }));
    }
}

resource!{
    #[type_id = "example:config"]
    struct Config;
    inputs {
        region: Option < String >,
    }
    outputs {
        region: Option < String >,
    }
    async fn create(_ctx, inputs) {
        return Ok(Created::new(Outputs { region: inputs.region.clone() }));
    }
    async fn create_dry(_ctx, inputs) {
        return Ok(Value::from(json!({
            "region": inputs.region
        })));
    }
    async fn delete(_ctx, _instance, _params) {
        return Ok(());
    }
    async fn update(_ctx, _instance, inputs) {
        return Ok(Created::new(Outputs { region: inputs.region.clone() }));
    }
    async fn update_dry(_ctx, _instance, inputs) {
        return Ok(Value::from(json!({
            "region": inputs.region
        })));
    }
}

resource!{
    #[type_id = "example:object"]
    #[derive(Clone, Default)]
    struct Objects {
        log: Arc<Mutex<Vec<String>>>,
    }
    inputs {
        bucket: String,
        token: String,
        body: String,
    }
    outputs { key: String, }
    async fn create(ctx, inputs) {
        self.log.lock().unwrap().push(format!("create {} in {} with {}", ctx.node, inputs.bucket, inputs.token));
        return Ok(Created::new(Outputs { key: format!("{}/{}", inputs.bucket, ctx.node) }));
    }
    async fn delete(ctx, instance, _params) {
        self.log.lock().unwrap().push(format!("delete {} {}", ctx.node, instance.outputs.key));
        return Ok(());
    }
    async fn update(_ctx, _instance, _inputs) {
        unreachable!("objects always replace")
    }
}

async fn apply(graph: &Graph, state: &mut State, reg: &Registry) -> Result<Report, ApplyError> {
    return adastra::apply(graph, std::mem::take(state), reg).await.store(state);
}

fn bucket(name: &str, tags: &[(&str, &str)]) -> BucketsNode {
    return Buckets::node(NodeId::new(name), name)
        .name(name)
        .region(Field::strong(NodeId::new("cfg"), "region"))
        .tags(Field::map(tags.iter().map(|(k, v)| (*k, *v))));
}

#[test]
fn build_adds_a_root_and_returns_typed_references() {
    let mut g = Graph::new();
    let logs = bucket("logs", &[("team", "a")]).build(&mut g);
    assert_eq!(g.root, vec![NodeId::new("logs")]);
    assert_eq!(g.nodes, vec![NodeDef::from(bucket("logs", &[("team", "a")]))]);
    assert_eq!(logs.arn().expr, Expr::strong(NodeId::new("logs"), "arn"));
    assert_eq!(logs.tags().get("team").expr, Expr::strong(NodeId::new("logs"), Path::from("tags").key("team")));
    let token: Field<Option<String>> = logs.token();
    assert_eq!(
        token.expr,
        Expr::strong(NodeId::new("logs"), "token"),
        "an Option output keeps the option in its type"
    );
    let mut weak_generation = Expr::generation(NodeId::new("logs"));
    weak_generation.weaken();
    assert_eq!(logs.clone().weak().generation().expr, weak_generation);
    assert_eq!(logs.all().expr, Expr::strong(NodeId::new("logs"), Path::root()));
    assert_eq!(*logs.node(), NodeId::new("logs"));
}

fn config(id: &str) -> ConfigNode {
    return Config::node(NodeId::new(id), id).region("eu");
}

#[tokio::test]
async fn create_update_replace_and_delete_through_typed_calls() {
    let (reg, buckets, objects) = registry();
    let mut state = State::new();
    let report = apply(&graph(&[]), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        created: 3,
        ..Default::default()
    });
    assert_eq!(buckets.log.lock().unwrap().clone(), vec!["create logs arn:eu:logs:1"]);
    assert_eq!(objects.log.lock().unwrap().clone(), vec!["create readme in arn:eu:logs:1 with tok-0"]);
    let inst = state.current(&NodeId::new("logs")).unwrap();
    assert_eq!(inst.outputs, json!({
        "name": "logs",
        "arn": "arn:eu:logs:1",
        "tags": {
        }
    }), "token is expiring");
    assert_eq!(inst.provider_state, json!({
        "generation": 1
    }));
    assert_eq!(state.current(&NodeId::new("readme")).unwrap().provider_state, json!({ }));
    assert!(
        state.current(&NodeId::new("readme")).unwrap().inputs["token"].expired().is_some(),
        "expiring input stored as a hash"
    );
    let mut state = reload(&state);
    let report = apply(&graph(&[("env", "prod")]), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        updated: 1,
        ..Default::default()
    });
    assert_eq!(buckets.log.lock().unwrap().last().unwrap(), "update logs gen2");
    assert_eq!(state.current(&NodeId::new("logs")).unwrap().provider_state, json!({
        "generation": 2
    }));
    let before = buckets.log.lock().unwrap().len();
    assert!(diff(&graph(&[("env", "prod")]), &state, &reg).await.unwrap().is_empty());
    assert_eq!(buckets.log.lock().unwrap().len(), before);
    let g = Graph {
        nodes: graph(&[("env", "prod")]).nodes.into_iter().map(|mut n| {
            if let (true, Expr::Map(m)) = (n.id.to_string() == "readme", &mut n.inputs) {
                m.insert("body".into(), Expr::lit("changed"));
            }
            return n;
        }).collect(),
        ..graph(&[])
    };
    apply(&g, &mut state, &reg).await.unwrap();
    assert_eq!(*buckets.fetches.lock().unwrap(), 1);
    let olog = objects.log.lock().unwrap().clone();
    assert!(olog.contains(&"create readme in arn:eu:logs:1 with tok-fresh".to_string()), "{olog:?}");
    let empty = Graph::new();
    let report = apply(&empty, &mut state, &reg).await.unwrap();
    assert_eq!(report.deleted, 3);
    let log = buckets.log.lock().unwrap().clone();
    assert_eq!(log.last().unwrap(), "delete logs arn:eu:logs:1 force=false");
    assert!(state.node(&NodeId::new("logs")).is_none());
}

#[tokio::test]
async fn delete_parameters_are_typed() {
    let (reg, buckets, _) = registry();
    let mut state = State::new();
    let mk = |force: bool| {
        return Graph::new().node(config("cfg")).root_node(bucket("logs", &[]).delete_force(force));
    };
    apply(&mk(true), &mut state, &reg).await.unwrap();
    buckets.live.lock().unwrap().clear();
    apply(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(buckets.log.lock().unwrap().last().unwrap(), "delete logs arn:eu:logs:1 force=true");
    let mut state = State::new();
    apply(&mk(false), &mut state, &reg).await.unwrap();
    buckets.live.lock().unwrap().clear();
    let err = apply(&Graph::new(), &mut state, &reg).await.unwrap_err();
    assert!(matches!(err, ApplyError::Op {
        action: Op::Delete,
        source: OpError::Failed(_),
        ..
    }), "{err}");
    assert!(state.current(&NodeId::new("logs")).is_some());
}

fn graph(tags: &[(&str, &str)]) -> Graph {
    return Graph::new()
        .node(
            NodeDef::new(
                NodeId::new("cfg"),
                "cfg",
                TypeId::new("example:config"),
                Expr::map([("region", Expr::lit("eu"))]),
            ),
        )
        .node(bucket("logs", tags))
        .root_node(
            Objects::node(NodeId::new("readme"), "readme")
                .bucket(BucketsRefs::of(NodeId::new("logs")).arn())
                .token(BucketsRefs::of(NodeId::new("logs")).token().required().inert())
                .body("hello"),
        );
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

#[tokio::test]
async fn inputs_that_do_not_fit_the_type_fail_the_operation() {
    let (reg, _, _) = registry();
    let mut state = State::new();
    let g =
        Graph
        ::new().root_node(
            NodeDef::new(
                NodeId::new("logs"),
                "logs",
                TypeId::new("example:bucket"),
                Expr::map([("name", Expr::lit(7))]),
            ),
        );
    let err = apply(&g, &mut state, &reg).await.unwrap_err();
    match err {
        ApplyError::Op { action: Op::Create, source: OpError::Failed(msg), .. } => {
            assert!(msg.starts_with("example:bucket: inputs do not match the type"), "{msg}");
        },
        other => panic!("{other}"),
    }
    assert!(state.node(&NodeId::new("logs")).is_none());
}

#[tokio::test]
async fn provider_veto_escalates_to_replacement() {
    let (reg, buckets, _) = registry();
    let mut state = State::new();
    let mk = |tags: &[(&str, &str)]| {
        return Graph::new().node(config("cfg")).root_node(bucket("logs", tags));
    };
    apply(&mk(&[]), &mut state, &reg).await.unwrap();
    let report = apply(&mk(&[("replace", "yes")]), &mut state, &reg).await.unwrap();
    assert_eq!((report.created, report.deleted), (1, 1), "{report:?}");
    let log = buckets.log.lock().unwrap().clone();
    assert_eq!(
        log,
        vec!["create logs arn:eu:logs:1", "create logs arn:eu:logs:2", "delete logs arn:eu:logs:1 force=false"]
    );
    assert_eq!(state.current(&NodeId::new("logs")).unwrap().outputs["arn"], json!("arn:eu:logs:2"));
}

async fn refresh(state: &mut State, reg: &Registry) -> Result<RefreshReport, ApplyError> {
    return adastra::refresh(std::mem::take(state), reg).await.store(state);
}

#[tokio::test]
async fn refresh_and_import_go_through_typed_observed() {
    let (reg, buckets, _) = registry();
    let mut state = State::new();
    let g = Graph::new().node(config("cfg")).root_node(bucket("logs", &[("env", "dev")]));
    apply(&g, &mut state, &reg).await.unwrap();
    buckets.live.lock().unwrap().get_mut("arn:eu:logs:1").unwrap().1.insert("env".into(), "prod".into());
    let report = refresh(&mut state, &reg).await.unwrap();
    assert_eq!(report.refreshed, 2);
    assert_eq!(report.drifted, 1);
    assert_eq!(state.current(&NodeId::new("logs")).unwrap().inputs["tags"], json!({
        "env": "prod"
    }));
    let actions = diff(&g, &state, &reg).await.unwrap();
    assert_eq!(actions.actions.len(), 1, "{actions:?}");
    assert!(actions.actions[0].to_string().contains("update"), "{actions:?}");
    buckets.live.lock().unwrap().clear();
    let report = refresh(&mut state, &reg).await.unwrap();
    assert_eq!(report.vanished, 1);
    assert!(state.current(&NodeId::new("logs")).is_none());
    buckets.live.lock().unwrap().insert("arn:eu:logs:9".into(), ("eu".into(), BTreeMap::new()));
    import(&g, &mut state, &reg, &NodeId::new("logs"), &json!("arn:eu:logs:9")).await.unwrap();
    let inst = state.current(&NodeId::new("logs")).unwrap();
    assert_eq!(inst.outputs["arn"], json!("arn:eu:logs:9"));
    assert_eq!(inst.inputs["region"], json!("eu"));
    assert_eq!(inst.provider_state, json!({
        "generation": 0
    }));
    assert_eq!(inst.refs.len(), 1, "import records the cfg reference");
    let g2 = Graph::new().root_node(Config::node(NodeId::new("c2"), "c2"));
    let unsupported = import(&g2, &mut state, &reg, &NodeId::new("c2"), &json!("x")).await;
    assert!(matches!(unsupported, Err(ApplyError::Op { source: OpError::Unsupported(_), .. })));
}

fn registry() -> (Registry, Buckets, Objects) {
    let buckets = Buckets::default();
    let objects = Objects::default();
    let mut reg = Registry::new();
    reg.register(Config).unwrap();
    reg.register(buckets.clone()).unwrap();
    reg.register(objects.clone()).unwrap();
    return (reg, buckets, objects);
}

fn reload(state: &State) -> State {
    let text = serde_json::to_string_pretty(&state.to_json()).unwrap();
    return State::from_json(serde_json::from_str(&text).unwrap()).unwrap();
}

#[record]
#[derive(Clone, Debug)]
struct Secret {
    #[sensitive]
    value: String,
}

type Tags = BTreeMap<String, String>;

#[test]
fn tuples_carry_element_schemas_and_empty_accepts_only_no_fields() {
    let mut schema = Schema::new(ChangePolicy::Replace);
    <(i64, Secret) as Shape>::input_schema(&Pattern::from("pair"), &mut schema);
    assert!(schema.input_sensitive(&Path::from("pair").index(1).key("value"), &[]));
    assert!(!schema.input_sensitive(&Path::from("pair").index(0), &[]));
    assert!(serde_json::from_value::<Empty>(json!({ })).is_ok());
    assert!(serde_json::from_value::<Empty>(json!({
        "force": true
    })).is_err());
    assert!(serde_json::from_value::<Empty>(json!(null)).is_err());
}

#[test]
fn typed_node_inputs_resolve_references() {
    let def = NodeDef::from(bucket("logs", &[("env", "prod")]));
    assert_eq!(def.type_id, TypeId::new("example:bucket"));
    assert_eq!(
        def.inputs,
        Expr::map(
            [
                ("name", Expr::lit("logs")),
                ("region", Expr::strong(NodeId::new("cfg"), "region")),
                ("tags", Expr::map([("env", Expr::lit("prod"))])),
            ]
        )
    );
}

impl Buckets {
    fn log(&self, s: String) {
        self.log.lock().unwrap().push(s);
    }
}
