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
    #[type_id = "example:bucket"] pub Bucket;
    #[derive(Clone, Default)] registration {
        pub live: Arc < Mutex < BTreeMap < String,
        (String, Tags) >>>,
        pub log: Arc < Mutex < Vec < String >>>,
    }
    #[derive(Debug, PartialEq)] inputs {
        #[replace] name: String,
        #[replace] region: String,
        #[serde(default)] #[update] tags: BTreeMap < String,
        String >,
    }
    #[derive(Debug, PartialEq)] outputs {
        name: String,
        arn: String,
        tags: BTreeMap < String,
        String >,
        token: Ephemeral < String >,
    }
    #[derive(Debug, PartialEq, Default)]
    state { generation: u32, }
    delete_params {
        #[serde(default)]
        force: bool,
    }
    async fn create(ctx, inputs) {
        let arn = ctx.unless_dry(async {
            let n = self.live.lock().unwrap().len() + 1;
            let arn = format!("arn:{}:{}:{n}", inputs.region, inputs.name);
            self.live.lock().unwrap().insert(arn.clone(), (inputs.region.clone(), inputs.tags.clone()));
            self.log(format!("create {} {}", ctx.node, arn));
            return Ok(arn);
        }).await?;
        return Ok(TypedCreated::with_state(BucketOutputFields {
            name: inputs.name.clone().into(),
            arn: arn,
            tags: Field::lit(&inputs.tags),
            token: ctx.unless_dry(async {
                return Ok("tok-0".to_string());
            }).await?,
        }, BucketState { generation: 1 }));
    }
    async fn delete(ctx, instance, params) {
        let removed = self.live.lock().unwrap().remove(&instance.outputs.arn).is_some();
        if !removed && !params.force {
            return Err(OpError::failed("bucket already gone; pass force"));
        }
        self.log(format!("delete {} {} force={}", ctx.node, instance.outputs.arn, params.force));
        return Ok(());
    }
    async fn import(_ctx, id) {
        let arn = id.as_str().ok_or("import id must be an arn string")?;
        let live = self.live.lock().unwrap();
        let (region, tags) = live.get(arn).ok_or("no such bucket")?;
        let name = arn.rsplit(':').nth(1).unwrap_or("").to_string();
        return Ok(TypedObserved::new(BucketInputs {
            name: name.clone(),
            region: region.clone(),
            tags: tags.clone(),
        }, BucketOutputs {
            name: name,
            arn: arn.to_string(),
            tags: tags.clone(),
            token: Ephemeral::Nonfirst,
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
        let generation = instance.provider_state.generation + 1;
        ctx.unless_dry(async {
            let mut live = self.live.lock().unwrap();
            let entry = live.get_mut(&instance.outputs.arn).ok_or("bucket is gone")?;
            entry.1 = inputs.tags.clone();
            self.log(format!("update {} gen{generation}", ctx.node));
            return Ok(());
        }).await?;
        return Ok(TypedCreated::with_state(BucketOutputFields {
            name: instance.outputs.name.clone().into(),
            arn: instance.outputs.arn.clone().into(),
            tags: Field::lit(&inputs.tags),
            token: ctx.unless_dry(async {
                return Ok("tok-1".to_string());
            }).await?,
        }, BucketState { generation: generation }));
    }
}

resource!{
    #[type_id = "example:config"] pub Config;
    inputs {
        #[replace] region: Option < String >,
    }
    outputs {
        region: Option < String >,
    }
    async fn create(_ctx, inputs) {
        return Ok(TypedCreated::new(ConfigOutputFields { region: Field::lit(&inputs.region) }));
    }
    async fn delete(_ctx, _instance, _params) {
        return Ok(());
    }
    async fn import(_ctx, _id) {
        return Err(OpError::Unsupported("example:config does not support import".into()));
    }
    async fn refresh(_ctx, instance) {
        return Ok(Some(instance.observed()));
    }
    async fn update(_ctx, _instance, inputs) {
        return Ok(TypedCreated::new(ConfigOutputFields { region: Field::lit(&inputs.region) }));
    }
}

resource!{
    #[type_id = "example:labels"] pub Labels;
    #[derive(Clone, Default)] registration {
        pub seen: Arc < Mutex < Vec < Json >>>,
    }
    inputs {
        #[update]
        name: String,
    }
    outputs {
        pub labels: BTreeMap < String,
        String >,
    }
    async fn create(ctx, inputs) {
        self.seen.lock().unwrap().push(ctx.provider_config.to_json().unwrap_or(Json::Null));
        let later = ctx.unless_dry(async {
            return Ok(format!("{}-later", inputs.name));
        }).await?;
        return Ok(
            TypedCreated::new(
                LabelsOutputFields { labels: Field::map([("known", Field::lit(&inputs.name)), ("later", later)]), }
            )
        );
    }
    async fn delete(ctx, _instance, _params) {
        self.seen.lock().unwrap().push(ctx.provider_config.to_json().unwrap_or(Json::Null));
        return Ok(());
    }
    async fn import(_ctx, _id) {
        return Err(OpError::Unsupported("example:labels does not support import".into()));
    }
    async fn refresh(_ctx, instance) {
        return Ok(Some(instance.observed()));
    }
    async fn update(ctx, instance, _inputs) {
        self.seen.lock().unwrap().push(ctx.provider_config.to_json().unwrap_or(Json::Null));
        return Ok(TypedCreated::new(LabelsOutputFields { labels: Field::lit(&instance.outputs.labels) }));
    }
}

resource!{
    #[type_id = "example:object"] pub Object;
    #[derive(Clone, Default)] registration {
        pub log: Arc < Mutex < Vec < String >>>,
    }
    inputs {
        #[replace] bucket: String,
        #[replace] token: Ephemeral < String >,
        #[replace] body: String,
    }
    outputs { key: String, }
    async fn create(ctx, inputs) {
        let key = ctx.unless_dry(async {
            let Ephemeral::First(token) = &inputs.token else {
                return Err(OpError::failed("a new object needs the token"));
            };
            self.log.lock().unwrap().push(format!("create {} in {} with {token}", ctx.node, inputs.bucket));
            return Ok(format!("{}/{}", inputs.bucket, ctx.node));
        }).await?;
        return Ok(TypedCreated::new(ObjectOutputFields { key: key }));
    }
    async fn delete(ctx, instance, _params) {
        self.log.lock().unwrap().push(format!("delete {} {}", ctx.node, instance.outputs.key));
        return Ok(());
    }
    async fn import(_ctx, _id) {
        return Err(OpError::Unsupported("example:object does not support import".into()));
    }
    async fn refresh(_ctx, instance) {
        return Ok(Some(instance.observed()));
    }
    async fn update(_ctx, _instance, _inputs) {
        unreachable!("objects always replace")
    }
}

async fn apply(graph: &Graph, state: &mut State, reg: &Registry) -> Result<Report, ApplyError> {
    return adastra::apply(graph, std::mem::take(state), reg).await.store(state);
}

fn bucket(name: &str, tags: &[(&str, &str)], force: bool) -> Bucket {
    return BuildBucket {
        id: NodeId::new(name),
        descriptor: name.into(),
        name: name.into(),
        region: Field::strong(NodeId::new("cfg"), "region"),
        tags: Field::map(tags.iter().map(|(k, v)| (*k, *v))),
        force: force.into(),
    }.build();
}

#[test]
fn build_adds_a_root_and_returns_typed_references() {
    let mut g = Graph::new();
    let logs = bucket("logs", &[("team", "a")], false).add(&mut g);
    assert_eq!(g.root, vec![NodeId::new("logs")]);
    assert_eq!(g.nodes, vec![NodeDef::from(bucket("logs", &[("team", "a")], false))]);
    assert_eq!(logs.arn().expr, Expr::strong(NodeId::new("logs"), "arn"));
    assert_eq!(logs.tags().get("team").expr, Expr::strong(NodeId::new("logs"), Path::from("tags").key("team")));
    let token: Field<Ephemeral<String>> = logs.token();
    assert_eq!(token.expr, Expr::strong(NodeId::new("logs"), "token"));
    let region: Field<Option<String>> = ConfigRef::of(NodeId::new("cfg")).region();
    assert_eq!(
        region.expr,
        Expr::strong(NodeId::new("cfg"), "region"),
        "an Option output is referenced as a whole, keeping the option in its type"
    );
    let mut weak_arn = Expr::strong(NodeId::new("logs"), "arn");
    weak_arn.weaken();
    assert_eq!(logs.arn().weak().expr, weak_arn);
    let whole: Field<BucketOutputs> = logs.clone().into();
    assert_eq!(whole.expr, Expr::strong(NodeId::new("logs"), Path::root()));
    assert_eq!(logs.base().node, NodeId::new("logs"));
}

fn config(id: &str) -> Config {
    return BuildConfig {
        id: NodeId::new(id),
        descriptor: id.into(),
    }.build().set_region("eu");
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
    }), "token is ephemeral");
    assert_eq!(inst.provider_state, json!({
        "generation": 1
    }));
    assert_eq!(state.current(&NodeId::new("readme")).unwrap().provider_state, json!({ }));
    assert!(
        state.current(&NodeId::new("readme")).unwrap().inputs["token"].ephemeral().is_some(),
        "ephemeral input stored as a hash"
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
    assert!(
        buckets.log.lock().unwrap().contains(&"update logs gen3".to_string()),
        "the bucket acts again to produce its token"
    );
    let olog = objects.log.lock().unwrap().clone();
    assert!(olog.contains(&"create readme in arn:eu:logs:1 with tok-1".to_string()), "{olog:?}");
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
        return Graph::new().node(config("cfg")).root_node(bucket("logs", &[], force));
    };
    apply(&mk(true), &mut state, &reg).await.unwrap();
    buckets.live.lock().unwrap().clear();
    apply(&Graph::new(), &mut state, &reg).await.unwrap();
    assert_eq!(buckets.log.lock().unwrap().last().unwrap(), "delete logs arn:eu:logs:1 force=true");
    let mut state = State::new();
    apply(&mk(false), &mut state, &reg).await.unwrap();
    buckets.live.lock().unwrap().clear();
    let err = apply(&Graph::new(), &mut state, &reg).await.unwrap_err();
    assert!(matches!(err, ApplyError::Op(OpFailure {
        action: Op::Delete,
        source: OpError::Failed(_),
        ..
    })), "{err}");
    assert!(state.current(&NodeId::new("logs")).is_some());
}

#[tokio::test]
async fn dry_outputs_keep_unknowns_below_the_top_level() {
    let labels = LabelsRegistration::default();
    let mut reg = Registry::new();
    reg.register(labels.clone()).unwrap();
    reg.register(ObjectRegistration::default()).unwrap();
    let mut g = Graph::new();
    let refs = BuildLabels {
        id: NodeId::new("labels"),
        descriptor: "labels".into(),
        name: "x".into(),
    }.build().add(&mut g);
    let label = |k: &str| refs.labels().get(k);
    BuildObject {
        id: NodeId::new("obj"),
        descriptor: "obj".into(),
        bucket: label("known"),
        token: "t".into(),
        body: label("later"),
    }.build().add(&mut g);
    let report = diff(&g, &State::new(), &reg).await.unwrap();
    let inputs = report.actions.iter().find_map(|a| match a {
        Action::Create(create) if create.node == NodeId::new("obj") => Some(create.inputs.clone()),
        _ => None,
    }).unwrap();
    assert_eq!(inputs["bucket"], Value::from(json!("x")), "a known sibling stays known");
    assert!(inputs["body"].is_unknown(), "{inputs:?}");
}

#[record]
#[derive(Clone, Debug)]
struct Grant {
    scope: String,
    token: Ephemeral<String>,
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
        .node(bucket("logs", tags, false))
        .root_node(BuildObject {
            id: NodeId::new("readme"),
            descriptor: "readme".into(),
            bucket: BucketRef::of(NodeId::new("logs")).arn(),
            token: BucketRef::of(NodeId::new("logs")).token().inert(),
            body: "hello".into(),
        }.build());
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
        ApplyError::Op(OpFailure { action: Op::Create, source: OpError::Failed(msg), .. }) => {
            assert!(msg.starts_with("example:bucket: inputs do not match the type"), "{msg}");
        },
        other => panic!("{other}"),
    }
    assert!(state.node(&NodeId::new("logs")).is_none());
}

#[tokio::test]
async fn provider_configuration_resolves_references_and_is_not_diffed() {
    let labels = LabelsRegistration::default();
    let mut reg = Registry::new();
    reg.register(ConfigRegistration).unwrap();
    reg.register(labels.clone()).unwrap();
    let mk = |extra: &str| {
        return Graph::new().node(config("cfg")).root_node(
            BuildLabels {
                id: NodeId::new("l"),
                descriptor: "l".into(),
                name: "x".into(),
            }
                .build()
                .provider_config(
                    Expr::map(
                        [("region", Expr::strong(NodeId::new("cfg"), "region")), ("extra", Expr::lit(extra))],
                    ),
                ),
        );
    };
    let mut state = State::new();
    apply(&mk("a"), &mut state, &reg).await.unwrap();
    assert_eq!(labels.seen.lock().unwrap().clone(), vec![json!({
        "region": "eu",
        "extra": "a"
    })]);
    let report = apply(&mk("b"), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report::default(), "a provider configuration change is not an input change");
    apply(&Graph::new().node(config("cfg")), &mut state, &reg).await.unwrap();
    assert_eq!(labels.seen.lock().unwrap().last().unwrap(), &json!({
        "region": "eu",
        "extra": "b"
    }), "delete resolves the stored definition's configuration");
}

#[tokio::test]
async fn provider_veto_escalates_to_replacement() {
    let (reg, buckets, _) = registry();
    let mut state = State::new();
    let mk = |tags: &[(&str, &str)]| {
        return Graph::new().node(config("cfg")).root_node(bucket("logs", tags, false));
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

#[test]
fn records_carry_ephemerality_in_their_types() {
    let mut schema = Schema::new();
    <Grant as Shape>::input_schema(&Pattern::from("grant"), &mut schema);
    <Grant as Shape>::output_schema(&Pattern::from("grant"), &mut schema);
    let token = Pattern::from("grant").join(PatSeg::Key("token".into()));
    assert!(schema.inputs.iter().any(|(p, a)| *p == token && a.ephemeral), "{:?}", schema.inputs);
    assert!(schema.outputs.iter().any(|(p, a)| *p == token && a.ephemeral), "{:?}", schema.outputs);
    assert_eq!(serde_json::from_value::<Grant>(json!({
        "scope": "s"
    })).unwrap().token, Ephemeral::Nonfirst, "a value that is not stored no longer exists");
    let created: Field<Grant> = GrantCreated {
        scope: "s".into(),
        token: "t".into(),
    }.into();
    assert_eq!(created.expr, Expr::lit(json!({
        "scope": "s",
        "token": "t"
    })), "implementations return the plain value");
    assert!(<Grant as Shape>::EPHEMERAL && <Option<Vec<Ephemeral<i64>>> as Shape>::EPHEMERAL);
    assert!(!<Secret as Shape>::EPHEMERAL && !<(i64, Secret) as Shape>::EPHEMERAL);
    assert_eq!(Set(vec!["a", "b"]), Set(vec!["b", "a"]), "sets compare regardless of order");
    assert_ne!(Set(vec!["a", "b"]), Set(vec!["a", "a", "b"]));
    let mut schema = Schema::new();
    <Set<String> as Shape>::input_schema(&Pattern::from("tags"), &mut schema);
    assert!(schema.inputs.iter().any(|(p, a)| *p == Pattern::from("tags") && a.unordered), "{:?}", schema.inputs);
    assert_eq!(Field::<String>::set(["a", "b"]).expr, Expr::list(vec![Expr::lit("a"), Expr::lit("b")]));
    let grant = GrantRef::of(NodeId::new("g"));
    let token: Field<Ephemeral<String>> = grant.token();
    assert_eq!(token.to_non_ephemeral().expr, Expr::strong(NodeId::new("g"), "token"));
}

async fn refresh(state: &mut State, reg: &Registry) -> Result<RefreshReport, ApplyError> {
    return adastra::refresh(std::mem::take(state), reg).await.store(state);
}

#[tokio::test]
async fn refresh_and_import_go_through_typed_observed() {
    let (reg, buckets, _) = registry();
    let mut state = State::new();
    let g = Graph::new().node(config("cfg")).root_node(bucket("logs", &[("env", "dev")], false));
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
    assert!(matches!(actions.actions[0], Action::Update(_)), "{actions:?}");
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
    let g2 = Graph::new().root_node(BuildConfig {
        id: NodeId::new("c2"),
        descriptor: "c2".into(),
    }.build());
    let unsupported = import(&g2, &mut state, &reg, &NodeId::new("c2"), &json!("x")).await;
    assert!(matches!(unsupported, Err(ApplyError::Op(OpFailure { source: OpError::Unsupported(_), .. }))));
}

fn registry() -> (Registry, BucketRegistration, ObjectRegistration) {
    let buckets = BucketRegistration::default();
    let objects = ObjectRegistration::default();
    let mut reg = Registry::new();
    reg.register(ConfigRegistration).unwrap();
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
    let mut schema = Schema::new();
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
    let def = NodeDef::from(bucket("logs", &[("env", "prod")], false));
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

impl BucketRegistration {
    fn log(&self, s: String) {
        self.log.lock().unwrap().push(s);
    }
}
