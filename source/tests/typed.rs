use {
    adastra::*,
    serde::{
        Deserialize,
        Serialize,
    },
    serde_json::json,
    std::{
        collections::BTreeMap,
        sync::Mutex,
    },
};

inputs!{
    #[derive(Clone, Debug, PartialEq)] struct BucketInputs => BucketFields {
        name: String,
        region: String,
        #[serde(default)] tags: BTreeMap < String,
        String > [update],
    }
}

inputs!{
    #[derive(Debug)] struct BucketDelete => BucketDeleteFields {
        #[serde(default)] force: bool,
    }
}

inputs!{
    #[derive(Clone, Debug)] struct ObjectInputs => ObjectFields {
        bucket: String,
        token: String,
        body: String,
    }
}

inputs!{
    #[derive(Clone, Debug)] struct Secret => SecretFields {
        value: String[sensitive],
    }
}

outputs!{
    #[derive(Clone, Debug, PartialEq)] struct BucketOutputs => BucketRefs {
        name: String,
        arn: String,
        tags: BTreeMap < String,
        String >,
        #[serde(default, skip_serializing_if = "Option::is_none")] token: Option < String >[expiring],
    }
}

outputs!{
    #[derive(Clone, Debug)] struct ObjectOutputs => ObjectRefs {
        key: String,
    }
}

async fn apply(graph: &Graph, state: &mut State, reg: &Registry) -> Result<Report, ApplyError> {
    return adastra::apply(graph, std::mem::take(state), reg).await.store(state);
}

fn bucket(name: &str, tags: &[(&str, &str)]) -> BucketFields {
    return BucketFields {
        name: name.into(),
        region: Field::strong("cfg", "region"),
        tags: Field::map(tags.iter().map(|(k, v)| (*k, *v))),
    };
}

#[derive(Default)]
struct Buckets {
    fetches: Mutex<u32>,
    live: Mutex<BTreeMap<String, (String, Tags)>>,
    log: Mutex<Vec<String>>,
}

impl Buckets {
    fn log(&self, s: String) {
        self.log.lock().unwrap().push(s);
    }
}

impl Resource for Buckets {
    const TYPE_ID: &'static str = "example:bucket";
    type DeleteParams = BucketDelete;
    type Inputs = BucketInputs;
    type Outputs = BucketOutputs;
    type ProviderState = BucketState;

    async fn create(&self, ctx: &OpContext, inputs: &BucketInputs) -> Result<TypedCreated<Self>, OpError> {
        let n = self.live.lock().unwrap().len() + 1;
        let arn = format!("arn:{}:{}:{n}", inputs.region, inputs.name);
        let tags = inputs.tags.clone();
        self.live.lock().unwrap().insert(arn.clone(), (inputs.region.clone(), tags.clone()));
        self.log(format!("create {} {}", ctx.node, arn));
        return Ok(TypedCreated::with_state(BucketOutputs {
            name: inputs.name.clone(),
            arn: arn,
            tags: tags,
            token: Some("tok-0".into()),
        }, BucketState { generation: 1 }));
    }

    async fn create_dry(&self, _ctx: &OpContext, inputs: &BucketInputs) -> Result<Value, OpError> {
        let mut outputs = Value::from(json!({
            "name": inputs.name,
            "tags": inputs.tags,
        }));
        outputs["arn"] = Value::Unknown;
        outputs["token"] = Value::Unknown;
        return Ok(outputs);
    }

    async fn delete(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
        params: &BucketDelete,
    ) -> Result<(), OpError> {
        let removed = self.live.lock().unwrap().remove(&instance.outputs.arn).is_some();
        if !removed && !params.force {
            return Err(OpError::failed("bucket already gone; pass force"));
        }
        self.log(format!("delete {} {} force={}", ctx.node, instance.outputs.arn, params.force));
        return Ok(());
    }

    async fn fetch(&self, _ctx: &OpContext, instance: &TypedInstance<Self>) -> Result<BucketOutputs, OpError> {
        *self.fetches.lock().unwrap() += 1;
        return Ok(BucketOutputs {
            token: Some("tok-fresh".into()),
            ..instance.outputs.clone()
        });
    }

    async fn import(&self, _ctx: &OpContext, id: &Json) -> Result<TypedObserved<Self>, OpError> {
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
            token: None,
        }));
    }

    async fn refresh(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
    ) -> Result<Option<TypedObserved<Self>>, OpError> {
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

    async fn update(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
        inputs: &BucketInputs,
    ) -> Result<TypedCreated<Self>, OpError> {
        if inputs.tags.contains_key("replace") {
            return Err(OpError::RequiresReplace("the service refuses this tag change".into()));
        }
        let tags = inputs.tags.clone();
        let mut live = self.live.lock().unwrap();
        let entry = live.get_mut(&instance.outputs.arn).ok_or("bucket is gone")?;
        entry.1 = tags.clone();
        self.log(format!("update {} gen{}", ctx.node, instance.provider_state.generation + 1));
        return Ok(TypedCreated::with_state(BucketOutputs {
            tags: tags,
            token: Some("tok-1".into()),
            ..instance.outputs.clone()
        }, BucketState { generation: instance.provider_state.generation + 1 }));
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
struct BucketState {
    generation: u32,
}

#[test]
fn build_adds_a_root_and_returns_typed_references() {
    let mut g = Graph::new();
    let logs = Buckets::build(&mut g, "logs", bucket("logs", &[("team", "a")]));
    assert_eq!(g.root, vec![NodeId::from("logs")]);
    assert_eq!(g.nodes, vec![Buckets::node("logs", bucket("logs", &[("team", "a")]))]);
    assert_eq!(logs.arn().expr, Expr::strong("logs", "arn"));
    assert_eq!(logs.tags().get("team").expr, Expr::strong("logs", Path::from("tags").key("team")));
    let token: Field<Option<String>> = logs.token();
    assert_eq!(token.expr, Expr::strong("logs", "token"), "an Option output keeps the option in its type");
    let mut weak_generation = Expr::generation("logs");
    weak_generation.weaken();
    assert_eq!(logs.clone().weak().generation().expr, weak_generation);
    assert_eq!(logs.all().expr, Expr::strong("logs", Path::root()));
    assert_eq!(*logs.node(), NodeId::from("logs"));
}
struct Config;

impl Resource for Config {
    const TYPE_ID: &'static str = "example:config";
    type DeleteParams = Empty;
    type Inputs = Json;
    type Outputs = Json;
    type ProviderState = Empty;

    async fn create(&self, _: &OpContext, inputs: &Json) -> Result<TypedCreated<Self>, OpError> {
        return Ok(TypedCreated::new(inputs.clone()));
    }

    async fn create_dry(&self, _: &OpContext, inputs: &Json) -> Result<Value, OpError> {
        return Ok(inputs.clone().into());
    }

    async fn delete(&self, _: &OpContext, _: &TypedInstance<Self>, _: &Empty) -> Result<(), OpError> {
        return Ok(());
    }

    async fn update(
        &self,
        _: &OpContext,
        _: &TypedInstance<Self>,
        inputs: &Json,
    ) -> Result<TypedCreated<Self>, OpError> {
        return Ok(TypedCreated::new(inputs.clone()));
    }

    async fn update_dry(&self, _: &OpContext, _: &TypedInstance<Self>, inputs: &Json) -> Result<Value, OpError> {
        return Ok(inputs.clone().into());
    }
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
    let inst = state.current(&"logs".into()).unwrap();
    assert_eq!(inst.outputs, json!({
        "name": "logs",
        "arn": "arn:eu:logs:1",
        "tags": {
        }
    }), "token is expiring");
    assert_eq!(inst.provider_state, json!({
        "generation": 1
    }));
    assert_eq!(state.current(&"readme".into()).unwrap().provider_state, json!({ }));
    assert!(
        state.current(&"readme".into()).unwrap().inputs["token"].expired().is_some(),
        "expiring input stored as a hash"
    );
    let mut state = reload(&state);
    let report = apply(&graph(&[("env", "prod")]), &mut state, &reg).await.unwrap();
    assert_eq!(report, Report {
        updated: 1,
        ..Default::default()
    });
    assert_eq!(buckets.log.lock().unwrap().last().unwrap(), "update logs gen2");
    assert_eq!(state.current(&"logs".into()).unwrap().provider_state, json!({
        "generation": 2
    }));
    let before = buckets.log.lock().unwrap().len();
    assert!(plan(&graph(&[("env", "prod")]), &state, &reg).await.unwrap().is_empty());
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
    assert!(state.node(&"logs".into()).is_none());
}

#[tokio::test]
async fn delete_parameters_are_typed() {
    let (reg, buckets, _) = registry();
    let mut state = State::new();
    let mk = |force: bool| {
        return Graph::new()
            .node(Config::node("cfg", json!({
                "region": "eu"
            })))
            .root_node(
                Buckets::node(
                    "logs",
                    bucket("logs", &[]),
                ).delete_params(BucketDeleteFields { force: force.into() }),
            );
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
    assert!(state.current(&"logs".into()).is_some());
}

fn graph(tags: &[(&str, &str)]) -> Graph {
    return Graph::new()
        .node(NodeDef::new("cfg", "example:config", Expr::map([("region", Expr::lit("eu"))])))
        .node(Buckets::node("logs", bucket("logs", tags)))
        .root_node(Objects::node("readme", ObjectFields {
            bucket: BucketRefs::of("logs").arn(),
            token: BucketRefs::of("logs").token().required().inert(),
            body: "hello".into(),
        }).delete_params(Expr::default()));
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

fn inner<R: Resource>(i: &TypedInstance<Shared<R>>) -> TypedInstance<R> {
    return TypedInstance {
        id: i.id,
        inputs: i.inputs.clone(),
        outputs: i.outputs.clone(),
        provider_state: i.provider_state.clone(),
    };
}

#[tokio::test]
async fn inputs_that_do_not_fit_the_type_fail_the_operation() {
    let (reg, _, _) = registry();
    let mut state = State::new();
    let g = Graph::new().root_node(NodeDef::new("logs", "example:bucket", Expr::map([("name", Expr::lit(7))])));
    let err = apply(&g, &mut state, &reg).await.unwrap_err();
    match err {
        ApplyError::Op { action: Op::Create, source: OpError::Failed(msg), .. } => {
            assert!(msg.starts_with("example:bucket: inputs do not match the type"), "{msg}");
        },
        other => panic!("{other}"),
    }
    assert!(state.node(&"logs".into()).is_none());
}

#[derive(Default)]
struct Objects {
    log: Mutex<Vec<String>>,
}

impl Resource for Objects {
    const TYPE_ID: &'static str = "example:object";
    type DeleteParams = Empty;
    type Inputs = ObjectInputs;
    type Outputs = ObjectOutputs;
    type ProviderState = Empty;

    async fn create(&self, ctx: &OpContext, inputs: &ObjectInputs) -> Result<TypedCreated<Self>, OpError> {
        self.log.lock().unwrap().push(format!("create {} in {} with {}", ctx.node, inputs.bucket, inputs.token));
        return Ok(TypedCreated::new(ObjectOutputs { key: format!("{}/{}", inputs.bucket, ctx.node) }));
    }

    async fn delete(&self, ctx: &OpContext, instance: &TypedInstance<Self>, _: &Empty) -> Result<(), OpError> {
        self.log.lock().unwrap().push(format!("delete {} {}", ctx.node, instance.outputs.key));
        return Ok(());
    }

    async fn update(
        &self,
        _: &OpContext,
        _: &TypedInstance<Self>,
        _: &ObjectInputs,
    ) -> Result<TypedCreated<Self>, OpError> {
        unreachable!("objects always replace")
    }
}

#[tokio::test]
async fn provider_veto_escalates_to_replacement() {
    let (reg, buckets, _) = registry();
    let mut state = State::new();
    let mk = |tags: &[(&str, &str)]| {
        return Graph::new().node(Config::node("cfg", json!({
            "region": "eu"
        }))).root_node(Buckets::node("logs", bucket("logs", tags)));
    };
    apply(&mk(&[]), &mut state, &reg).await.unwrap();
    let report = apply(&mk(&[("replace", "yes")]), &mut state, &reg).await.unwrap();
    assert_eq!((report.created, report.deleted), (1, 1), "{report:?}");
    let log = buckets.log.lock().unwrap().clone();
    assert_eq!(
        log,
        vec!["create logs arn:eu:logs:1", "create logs arn:eu:logs:2", "delete logs arn:eu:logs:1 force=false"]
    );
    assert_eq!(state.current(&"logs".into()).unwrap().outputs["arn"], json!("arn:eu:logs:2"));
}

async fn refresh(state: &mut State, reg: &Registry) -> Result<RefreshReport, ApplyError> {
    return adastra::refresh(std::mem::take(state), reg).await.store(state);
}

#[tokio::test]
async fn refresh_and_import_go_through_typed_observed() {
    let (reg, buckets, _) = registry();
    let mut state = State::new();
    let g = Graph::new().node(Config::node("cfg", json!({
        "region": "eu"
    }))).root_node(Buckets::node("logs", bucket("logs", &[("env", "dev")])));
    apply(&g, &mut state, &reg).await.unwrap();
    buckets.live.lock().unwrap().get_mut("arn:eu:logs:1").unwrap().1.insert("env".into(), "prod".into());
    let report = refresh(&mut state, &reg).await.unwrap();
    assert_eq!(report.refreshed, 2);
    assert_eq!(report.drifted, 1);
    assert_eq!(state.current(&"logs".into()).unwrap().inputs["tags"], json!({
        "env": "prod"
    }));
    let actions = plan(&g, &state, &reg).await.unwrap();
    assert_eq!(actions.actions.len(), 1, "{actions:?}");
    assert!(actions.actions[0].to_string().contains("update"), "{actions:?}");
    buckets.live.lock().unwrap().clear();
    let report = refresh(&mut state, &reg).await.unwrap();
    assert_eq!(report.vanished, 1);
    assert!(state.current(&"logs".into()).is_none());
    buckets.live.lock().unwrap().insert("arn:eu:logs:9".into(), ("eu".into(), BTreeMap::new()));
    import(&g, &mut state, &reg, &"logs".into(), &json!("arn:eu:logs:9")).await.unwrap();
    let inst = state.current(&"logs".into()).unwrap();
    assert_eq!(inst.outputs["arn"], json!("arn:eu:logs:9"));
    assert_eq!(inst.inputs["region"], json!("eu"));
    assert_eq!(inst.provider_state, json!({
        "generation": 0
    }));
    assert_eq!(inst.refs.len(), 1, "import records the cfg reference");
    let g2 = Graph::new().root_node(Config::node("c2", json!({ })));
    let unsupported = import(&g2, &mut state, &reg, &"c2".into(), &json!("x")).await;
    assert!(matches!(unsupported, Err(ApplyError::Op { source: OpError::Unsupported(_), .. })));
}

fn registry() -> (Registry, std::sync::Arc<Buckets>, std::sync::Arc<Objects>) {
    let buckets = std::sync::Arc::new(Buckets::default());
    let objects = std::sync::Arc::new(Objects::default());
    let reg =
        Registry::new()
            .with_resource(Config)
            .unwrap()
            .with_resource(Shared(buckets.clone()))
            .unwrap()
            .with_resource(Shared(objects.clone()))
            .unwrap();
    return (reg, buckets, objects);
}

fn reload(state: &State) -> State {
    let text = serde_json::to_string_pretty(&state.to_json()).unwrap();
    return State::from_json(serde_json::from_str(&text).unwrap()).unwrap();
}

struct Shared<R>(std::sync::Arc<R>);

impl<R: Resource> Resource for Shared<R> {
    const TYPE_ID: &'static str = R::TYPE_ID;
    type DeleteParams = R::DeleteParams;
    type Inputs = R::Inputs;
    type Outputs = R::Outputs;
    type ProviderState = R::ProviderState;

    async fn create(&self, ctx: &OpContext, inputs: &R::Inputs) -> Result<TypedCreated<Self>, OpError> {
        return self.0.create(ctx, inputs).await.map(|c| TypedCreated::with_state(c.outputs, c.provider_state));
    }

    async fn delete(
        &self,
        ctx: &OpContext,
        i: &TypedInstance<Self>,
        params: &R::DeleteParams,
    ) -> Result<(), OpError> {
        return self.0.delete(ctx, &inner(i), params).await;
    }

    async fn fetch(&self, ctx: &OpContext, i: &TypedInstance<Self>) -> Result<R::Outputs, OpError> {
        return self.0.fetch(ctx, &inner(i)).await;
    }

    async fn import(&self, ctx: &OpContext, id: &Json) -> Result<TypedObserved<Self>, OpError> {
        return self
            .0
            .import(ctx, id)
            .await
            .map(|o| TypedObserved::with_state(o.inputs, o.outputs, o.provider_state));
    }

    async fn refresh(
        &self,
        ctx: &OpContext,
        i: &TypedInstance<Self>,
    ) -> Result<Option<TypedObserved<Self>>, OpError> {
        return Ok(
            self
                .0
                .refresh(ctx, &inner(i))
                .await?
                .map(|o| TypedObserved::with_state(o.inputs, o.outputs, o.provider_state)),
        );
    }

    fn schema(&self) -> Schema {
        return self.0.schema();
    }

    async fn update(
        &self,
        ctx: &OpContext,
        i: &TypedInstance<Self>,
        inputs: &R::Inputs,
    ) -> Result<TypedCreated<Self>, OpError> {
        return self
            .0
            .update(ctx, &inner(i), inputs)
            .await
            .map(|c| TypedCreated::with_state(c.outputs, c.provider_state));
    }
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
    let def = Buckets::node("logs", bucket("logs", &[("env", "prod")]));
    assert_eq!(def.type_id, Buckets::type_id());
    assert_eq!(
        def.inputs,
        Expr::map(
            [
                ("name", Expr::lit("logs")),
                ("region", Expr::strong("cfg", "region")),
                ("tags", Expr::map([("env", Expr::lit("prod"))])),
            ]
        )
    );
}
