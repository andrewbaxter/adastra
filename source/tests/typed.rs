use std::collections::BTreeMap;
use std::sync::Mutex;
use adastra::*;
use serde::{
    Deserialize,
    Serialize,
};
use serde_json::json;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct BucketInputs {
    name: Input<String>,
    region: Input<String>,
    #[serde(default)]
    tags: BTreeMap<String, Input<String>>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
struct BucketOutputs {
    name: String,
    arn: String,
    tags: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
struct BucketState {
    generation: u32,
}

#[derive(Deserialize, Debug)]
struct BucketDelete {
    #[serde(default)]
    force: bool,
}

type Tags = BTreeMap<String, String>;

#[derive(Default)]
struct Buckets {
    log: Mutex<Vec<String>>,
    live: Mutex<BTreeMap<String, (String, Tags)>>,
    fetches: Mutex<u32>,
}

impl Buckets {
    fn log(&self, s: String) {
        self.log.lock().unwrap().push(s);
    }
}

impl Resource for Buckets {
    const TYPE_ID: &'static str = "example:bucket";
    type Inputs = BucketInputs;
    type Outputs = BucketOutputs;
    type ProviderState = BucketState;
    type DeleteParams = BucketDelete;

    fn schema(&self) -> Schema {
        return Schema::new(ChangePolicy::Replace).input("tags", ChangePolicy::Update).expiring_output("token");
    }

    fn create_dry(&self, _ctx: &OpContext, inputs: &BucketInputs) -> Result<Json, OpError> {
        return Ok(json!({
            "name": * inputs.name,
            "arn": unknown(),
            "tags": inputs.tags.iter().map(|(k, v)| (k.clone(), json!(**v))).collect::< serde_json:: Map < _,
            _ >> (),
            "token": unknown(),
        }));
    }

    fn create(&self, ctx: &OpContext, inputs: &BucketInputs) -> Result<TypedCreated<Self>, OpError> {
        let n = self.live.lock().unwrap().len() + 1;
        let arn = format!("arn:{}:{}:{n}", *inputs.region, *inputs.name);
        let tags: BTreeMap<String, String> =
            inputs.tags.iter().map(|(k, v)| (k.clone(), (**v).clone())).collect();
        self.live.lock().unwrap().insert(arn.clone(), (inputs.region.to_string(), tags.clone()));
        self.log(format!("create {} {}", ctx.node, arn));
        return Ok(TypedCreated::with_state(BucketOutputs {
            name: inputs.name.to_string(),
            arn: arn,
            tags: tags,
            token: Some("tok-0".into()),
        }, BucketState { generation: 1 }));
    }

    fn update(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
        inputs: &BucketInputs,
    ) -> Result<TypedCreated<Self>, OpError> {
        if inputs.tags.contains_key("replace") {
            return Err(OpError::RequiresReplace("the service refuses this tag change".into()));
        }
        let tags: BTreeMap<String, String> =
            inputs.tags.iter().map(|(k, v)| (k.clone(), (**v).clone())).collect();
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

    fn delete(&self, ctx: &OpContext, instance: &TypedInstance<Self>, params: &BucketDelete) -> Result<(), OpError> {
        let removed = self.live.lock().unwrap().remove(&instance.outputs.arn).is_some();
        if !removed && !params.force {
            return Err(OpError::failed("bucket already gone; pass force"));
        }
        self.log(format!("delete {} {} force={}", ctx.node, instance.outputs.arn, params.force));
        return Ok(());
    }

    fn refresh(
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
        obs.inputs.tags = tags.iter().map(|(k, v)| (k.clone(), Input::value(v.clone()))).collect();
        obs.outputs.tags = tags.clone();
        return Ok(Some(obs));
    }

    fn import(&self, _ctx: &OpContext, id: &Json) -> Result<TypedObserved<Self>, OpError> {
        let arn = id.as_str().ok_or("import id must be an arn string")?;
        let live = self.live.lock().unwrap();
        let (region, tags) = live.get(arn).ok_or("no such bucket")?;
        let name = arn.rsplit(':').nth(1).unwrap_or("").to_string();
        return Ok(TypedObserved::new(BucketInputs {
            name: name.clone().into(),
            region: region.clone().into(),
            tags: tags.iter().map(|(k, v)| (k.clone(), v.clone().into())).collect(),
        }, BucketOutputs {
            name: name,
            arn: arn.to_string(),
            tags: tags.clone(),
            token: None,
        }));
    }

    fn fetch(&self, _ctx: &OpContext, instance: &TypedInstance<Self>) -> Result<BucketOutputs, OpError> {
        *self.fetches.lock().unwrap() += 1;
        return Ok(BucketOutputs {
            token: Some("tok-fresh".into()),
            ..instance.outputs.clone()
        });
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct ObjectInputs {
    bucket: Input<String>,
    token: Input<String>,
    body: Input<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct ObjectOutputs {
    key: String,
}

#[derive(Default)]
struct Objects {
    log: Mutex<Vec<String>>,
}

impl Resource for Objects {
    const TYPE_ID: &'static str = "example:object";
    type Inputs = ObjectInputs;
    type Outputs = ObjectOutputs;
    type ProviderState = Empty;
    type DeleteParams = Empty;

    fn create(&self, ctx: &OpContext, inputs: &ObjectInputs) -> Result<TypedCreated<Self>, OpError> {
        self.log.lock().unwrap().push(format!("create {} in {} with {}", ctx.node, *inputs.bucket, *inputs.token));
        return Ok(TypedCreated::new(ObjectOutputs { key: format!("{}/{}", *inputs.bucket, ctx.node) }));
    }

    fn update(
        &self,
        _: &OpContext,
        _: &TypedInstance<Self>,
        _: &ObjectInputs,
    ) -> Result<TypedCreated<Self>, OpError> {
        unreachable!("objects always replace")
    }

    fn delete(&self, ctx: &OpContext, instance: &TypedInstance<Self>, _: &Empty) -> Result<(), OpError> {
        self.log.lock().unwrap().push(format!("delete {} {}", ctx.node, instance.outputs.key));
        return Ok(());
    }
}

fn bucket(name: &str, tags: &[(&str, &str)]) -> BucketInputs {
    return BucketInputs {
        name: name.to_string().into(),
        region: Input::strong("cfg", "region"),
        tags: tags.iter().map(|(k, v)| (k.to_string(), v.to_string().into())).collect(),
    };
}

fn graph(tags: &[(&str, &str)]) -> Graph {
    return Graph::new()
        .node(NodeDef::new("cfg", "example:config", Expr::map([("region", Expr::lit("eu"))])))
        .node(Buckets::node("logs", &bucket("logs", tags)).unwrap())
        .root_node(Objects::node("readme", &ObjectInputs {
            bucket: Input::strong("logs", "arn"),
            token: Input::strong("logs", "token"),
            body: "hello".to_string().into(),
        }).unwrap().delete_params(Expr::default()).policy("token", ChangePolicy::Inert));
}
struct Config;

impl Resource for Config {
    const TYPE_ID: &'static str = "example:config";
    type Inputs = Json;
    type Outputs = Json;
    type ProviderState = Empty;
    type DeleteParams = Empty;

    fn create(&self, _: &OpContext, inputs: &Json) -> Result<TypedCreated<Self>, OpError> {
        return Ok(TypedCreated::new(inputs.clone()));
    }

    fn create_dry(&self, _: &OpContext, inputs: &Json) -> Result<Json, OpError> {
        return Ok(inputs.clone());
    }

    fn update(&self, _: &OpContext, _: &TypedInstance<Self>, inputs: &Json) -> Result<TypedCreated<Self>, OpError> {
        return Ok(TypedCreated::new(inputs.clone()));
    }

    fn update_dry(&self, _: &OpContext, _: &TypedInstance<Self>, inputs: &Json) -> Result<Json, OpError> {
        return Ok(inputs.clone());
    }

    fn delete(&self, _: &OpContext, _: &TypedInstance<Self>, _: &Empty) -> Result<(), OpError> {
        return Ok(());
    }
}

fn registry() -> (Registry, std::sync::Arc<Buckets>, std::sync::Arc<Objects>) {
    let buckets = std::sync::Arc::new(Buckets::default());
    let objects = std::sync::Arc::new(Objects::default());
    let reg =
        Registry::new()
            .with_resource(Config)
            .with_resource(Shared(buckets.clone()))
            .with_resource(Shared(objects.clone()));
    return (reg, buckets, objects);
}

struct Shared<R>(std::sync::Arc<R>);

impl<R: Resource> Resource for Shared<R> {
    const TYPE_ID: &'static str = R::TYPE_ID;
    type Inputs = R::Inputs;
    type Outputs = R::Outputs;
    type ProviderState = R::ProviderState;
    type DeleteParams = R::DeleteParams;

    fn schema(&self) -> Schema {
        return self.0.schema();
    }

    fn create(&self, ctx: &OpContext, inputs: &R::Inputs) -> Result<TypedCreated<Self>, OpError> {
        return self.0.create(ctx, inputs).map(|c| TypedCreated::with_state(c.outputs, c.provider_state));
    }

    fn update(
        &self,
        ctx: &OpContext,
        i: &TypedInstance<Self>,
        inputs: &R::Inputs,
    ) -> Result<TypedCreated<Self>, OpError> {
        return self
            .0
            .update(ctx, &inner(i), inputs)
            .map(|c| TypedCreated::with_state(c.outputs, c.provider_state));
    }

    fn delete(&self, ctx: &OpContext, i: &TypedInstance<Self>, params: &R::DeleteParams) -> Result<(), OpError> {
        return self.0.delete(ctx, &inner(i), params);
    }

    fn refresh(&self, ctx: &OpContext, i: &TypedInstance<Self>) -> Result<Option<TypedObserved<Self>>, OpError> {
        return Ok(
            self
                .0
                .refresh(ctx, &inner(i))?
                .map(|o| TypedObserved::with_state(o.inputs, o.outputs, o.provider_state)),
        );
    }

    fn import(&self, ctx: &OpContext, id: &Json) -> Result<TypedObserved<Self>, OpError> {
        return self.0.import(ctx, id).map(|o| TypedObserved::with_state(o.inputs, o.outputs, o.provider_state));
    }

    fn fetch(&self, ctx: &OpContext, i: &TypedInstance<Self>) -> Result<R::Outputs, OpError> {
        return self.0.fetch(ctx, &inner(i));
    }
}

fn inner<R: Resource>(i: &TypedInstance<Shared<R>>) -> TypedInstance<R> {
    return TypedInstance {
        id: i.id,
        inputs: i.inputs.clone(),
        outputs: i.outputs.clone(),
        provider_state: i.provider_state.clone(),
    };
}

#[test]
fn typed_node_inputs_resolve_references() {
    let def = Buckets::node("logs", &bucket("logs", &[("env", "prod")])).unwrap();
    assert_eq!(def.type_id, "example:bucket");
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

#[test]
fn create_update_replace_and_delete_through_typed_calls() {
    let (reg, buckets, objects) = registry();
    let mut state = State::new();
    let report = apply(&graph(&[]), &mut state, &reg).unwrap();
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
        state.current(&"readme".into()).unwrap().inputs["token"]["$expired"].is_string(),
        "expiring input stored as a hash"
    );
    let mut state = reload(&state);
    let report = apply(&graph(&[("env", "prod")]), &mut state, &reg).unwrap();
    assert_eq!(report, Report {
        updated: 1,
        ..Default::default()
    });
    assert_eq!(buckets.log.lock().unwrap().last().unwrap(), "update logs gen2");
    assert_eq!(state.current(&"logs".into()).unwrap().provider_state, json!({
        "generation": 2
    }));
    let before = buckets.log.lock().unwrap().len();
    assert!(plan(&graph(&[("env", "prod")]), &state, &reg).unwrap().is_empty());
    assert_eq!(buckets.log.lock().unwrap().len(), before);
    let g = Graph {
        nodes: graph(&[("env", "prod")]).nodes.into_iter().map(|mut n| {
            if let (true, Expr::Map(m)) = (n.id.0 == "readme", &mut n.inputs) {
                m.insert("body".into(), Expr::lit("changed"));
            }
            return n;
        }).collect(),
        ..graph(&[])
    };
    apply(&g, &mut state, &reg).unwrap();
    assert_eq!(*buckets.fetches.lock().unwrap(), 1);
    let olog = objects.log.lock().unwrap().clone();
    assert!(olog.contains(&"create readme in arn:eu:logs:1 with tok-fresh".to_string()), "{olog:?}");
    let empty = Graph::new();
    let report = apply(&empty, &mut state, &reg).unwrap();
    assert_eq!(report.deleted, 3);
    let log = buckets.log.lock().unwrap().clone();
    assert_eq!(log.last().unwrap(), "delete logs arn:eu:logs:1 force=false");
    assert!(state.node(&"logs".into()).is_none());
}

#[test]
fn provider_veto_escalates_to_replacement() {
    let (reg, buckets, _) = registry();
    let mut state = State::new();
    let mk = |tags: &[(&str, &str)]| {
        return Graph::new().node(Config::node("cfg", &json!({
            "region": "eu"
        })).unwrap()).root_node(Buckets::node("logs", &bucket("logs", tags)).unwrap());
    };
    apply(&mk(&[]), &mut state, &reg).unwrap();
    let report = apply(&mk(&[("replace", "yes")]), &mut state, &reg).unwrap();
    assert_eq!((report.created, report.deleted), (1, 1), "{report:?}");
    let log = buckets.log.lock().unwrap().clone();
    assert_eq!(
        log,
        vec!["create logs arn:eu:logs:1", "create logs arn:eu:logs:2", "delete logs arn:eu:logs:1 force=false"]
    );
    assert_eq!(state.current(&"logs".into()).unwrap().outputs["arn"], json!("arn:eu:logs:2"));
}

#[test]
fn delete_parameters_are_typed() {
    let (reg, buckets, _) = registry();
    let mut state = State::new();
    let mk = |force: bool| {
        return Graph::new()
            .node(Config::node("cfg", &json!({
                "region": "eu"
            })).unwrap())
            .root_node(
                Buckets::node("logs", &bucket("logs", &[]))
                    .unwrap()
                    .delete_params(Expr::map([("force", Expr::lit(force))])),
            );
    };
    apply(&mk(true), &mut state, &reg).unwrap();
    buckets.live.lock().unwrap().clear();
    apply(&Graph::new(), &mut state, &reg).unwrap();
    assert_eq!(buckets.log.lock().unwrap().last().unwrap(), "delete logs arn:eu:logs:1 force=true");
    let mut state = State::new();
    apply(&mk(false), &mut state, &reg).unwrap();
    buckets.live.lock().unwrap().clear();
    let err = apply(&Graph::new(), &mut state, &reg).unwrap_err();
    assert!(matches!(err, ApplyError::Op {
        action: "delete",
        source: OpError::Failed(_),
        ..
    }), "{err}");
    assert!(state.current(&"logs".into()).is_some());
}

#[test]
fn inputs_that_do_not_fit_the_type_fail_the_operation() {
    let (reg, _, _) = registry();
    let mut state = State::new();
    let g = Graph::new().root_node(NodeDef::new("logs", "example:bucket", Expr::map([("name", Expr::lit(7))])));
    let err = apply(&g, &mut state, &reg).unwrap_err();
    match err {
        ApplyError::Op { action: "create", source: OpError::Failed(msg), .. } => {
            assert!(msg.starts_with("example:bucket: inputs do not match the type"), "{msg}");
        },
        other => panic!("{other}"),
    }
    assert!(state.node(&"logs".into()).is_none());
}

#[test]
fn refresh_and_import_go_through_typed_observed() {
    let (reg, buckets, _) = registry();
    let mut state = State::new();
    let g = Graph::new().node(Config::node("cfg", &json!({
        "region": "eu"
    })).unwrap()).root_node(Buckets::node("logs", &bucket("logs", &[("env", "dev")])).unwrap());
    apply(&g, &mut state, &reg).unwrap();
    buckets.live.lock().unwrap().get_mut("arn:eu:logs:1").unwrap().1.insert("env".into(), "prod".into());
    let report = refresh(&mut state, &reg).unwrap();
    assert_eq!(report.refreshed, 2);
    assert_eq!(report.drifted, 1);
    assert_eq!(state.current(&"logs".into()).unwrap().inputs["tags"], json!({
        "env": "prod"
    }));
    let actions = plan(&g, &state, &reg).unwrap();
    assert_eq!(actions.actions.len(), 1, "{actions:?}");
    assert!(actions.actions[0].to_string().contains("update"), "{actions:?}");
    buckets.live.lock().unwrap().clear();
    let report = refresh(&mut state, &reg).unwrap();
    assert_eq!(report.vanished, 1);
    assert!(state.current(&"logs".into()).is_none());
    buckets.live.lock().unwrap().insert("arn:eu:logs:9".into(), ("eu".into(), BTreeMap::new()));
    import(&g, &mut state, &reg, &"logs".into(), &json!("arn:eu:logs:9")).unwrap();
    let inst = state.current(&"logs".into()).unwrap();
    assert_eq!(inst.outputs["arn"], json!("arn:eu:logs:9"));
    assert_eq!(inst.inputs["region"], json!("eu"));
    assert_eq!(inst.provider_state, json!({
        "generation": 0
    }));
    assert_eq!(inst.refs.len(), 1, "import records the cfg reference");
    let g2 = Graph::new().root_node(Config::node("c2", &json!({ })).unwrap());
    let unsupported = import(&g2, &mut state, &reg, &"c2".into(), &json!("x"));
    assert!(matches!(unsupported, Err(ApplyError::Op { source: OpError::Unsupported(_), .. })));
}

fn reload(state: &State) -> State {
    let text = serde_json::to_string_pretty(&state.to_json()).unwrap();
    return State::from_json(serde_json::from_str(&text).unwrap()).unwrap();
}
