use {
    adastra::*,
    serde_json::json,
    std::{
        sync::{
            Arc,
            Mutex,
            atomic::{
                AtomicBool,
                AtomicU64,
                AtomicUsize,
                Ordering,
            },
        },
        time::Duration,
    },
};

#[derive(Default)]
pub struct Cloud {
    pub counter: AtomicU64,
    pub diffs: Mutex<Vec<String>>,
    pub drift: Mutex<Vec<(String, Json)>>,
    pub fail: Mutex<Vec<String>>,
    pub force_replace: Mutex<Vec<String>>,
    pub gone: Mutex<Vec<String>>,
    pub hold: Mutex<Option<(String, Arc<AtomicBool>)>>,
    pub in_flight: AtomicUsize,
    pub latency: Mutex<Duration>,
    pub log: Mutex<Vec<String>>,
    pub max_in_flight: AtomicUsize,
}

impl Cloud {
    fn check_fail(&self, action: &str, node: &NodeId) -> Result<(), OpError> {
        let key = format!("{action} {node}");
        let mut f = self.fail.lock().unwrap();
        if let Some(pos) = f.iter().position(|x| *x == key) {
            f.remove(pos);
            return Err(OpError::Failed(format!("injected failure for {key}")));
        }
        return Ok(());
    }

    fn check_partial(&self, action: &str, node: &NodeId) -> bool {
        let key = format!("partial {action} {node}");
        let mut f = self.fail.lock().unwrap();
        if let Some(pos) = f.iter().position(|x| *x == key) {
            f.remove(pos);
            return true;
        }
        return false;
    }

    pub fn fail_once(&self, action_node: &str) {
        self.fail.lock().unwrap().push(action_node.to_string());
    }

    fn log(&self, line: String) {
        self.log.lock().unwrap().push(line);
    }

    pub fn new() -> Arc<Cloud> {
        return Arc::new(Cloud::default());
    }

    pub fn take_diffs(&self) -> Vec<String> {
        return std::mem::take(&mut *self.diffs.lock().unwrap());
    }

    pub fn take_log(&self) -> Vec<String> {
        return std::mem::take(&mut *self.log.lock().unwrap());
    }

    async fn work(&self, node: &NodeId) {
        let gate = self.hold.lock().unwrap().clone();
        if let Some((held, release)) = gate && held == node.to_string() {
            let until = std::time::Instant::now() + Duration::from_secs(5);
            while !release.load(Ordering::SeqCst) {
                if std::time::Instant::now() > until {
                    panic!("{node} was never released");
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        let n = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(n, Ordering::SeqCst);
        let d = *self.latency.lock().unwrap();
        if !d.is_zero() {
            tokio::time::sleep(d).await;
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn compact(a: &Action) -> String {
    let who = |node: &NodeId, d: &str| -> String {
        return if d.is_empty() {
            node.to_string()
        } else {
            format!("{node} ({d})")
        };
    };
    let json = |v: &Value| serde_json::to_string(v).unwrap();
    let changes = |cs: &[Change]| -> String {
        return cs.iter().map(|c| {
            let side = |v: &Option<Value>| v.as_ref().map(json).unwrap_or_else(|| "(none)".to_string());
            let path = if c.path.is_empty() {
                "<root>".to_string()
            } else {
                c.path.to_string()
            };
            format!("{path}: {} -> {}", side(&c.before), side(&c.after))
        }).collect::<Vec<_>>().join(", ");
    };
    return match a {
        Action::Create(
            CreateAction { node, descriptor, type_id: _, inputs, changes: cs, replaces: None, forced: false },
        ) if
            cs.is_empty() => {
            format!("create {} {}", who(node, descriptor), json(inputs))
        },
        Action::Create(create) => {
            let at = create.replaces.map(|i| i.to_string()).unwrap_or_default();
            let forced = if create.forced {
                " (forced)"
            } else {
                ""
            };
            format!(
                "replace {}{at} {}; changed: {}{forced}",
                who(&create.node, &create.descriptor),
                json(&create.inputs),
                changes(&create.changes)
            )
        },
        Action::Update(update) => {
            format!(
                "update {}{} {}; changed: {}",
                who(&update.node, &update.descriptor),
                update.instance,
                json(&update.inputs),
                changes(&update.changes)
            )
        },
        Action::Delete(del) => format!("delete {}{}", who(&del.node, &del.descriptor), del.instance),
        Action::Forget(forget) => format!("forget {}", who(&forget.node, &forget.descriptor)),
    };
}

pub struct Mock {
    pub cloud: Arc<Cloud>,
    pub schema: Schema,
}

impl Mock {
    pub fn new(cloud: &Arc<Cloud>, schema: Schema) -> Mock {
        return Mock {
            cloud: cloud.clone(),
            schema: schema,
        };
    }
}

impl ResourceType for Mock {
    async fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        if ctx.dry {
            self.cloud.diffs.lock().unwrap().push(format!("diff-create {} {}", ctx.node, inputs));
            let mut outputs = Value::from(inputs.clone());
            if outputs.as_object().is_none() {
                outputs = Value::object();
            }
            outputs.as_object_mut().unwrap().remove("token");
            outputs["id"] = Value::Unknown;
            if self.schema.has_ephemeral_outputs() {
                outputs["token"] = Value::Unknown;
            }
            return Ok(Created {
                hold: None,
                outputs: outputs,
                provider_state: Value::Null,
            });
        }
        self.cloud.check_fail("create", &ctx.node)?;
        self.cloud.work(&ctx.node).await;
        let n = self.cloud.counter.fetch_add(1, Ordering::SeqCst) + 1;
        self.cloud.log(format!("create {} {}", ctx.node, inputs));
        let mut outputs = inputs.clone();
        if !outputs.is_object() {
            outputs = json!({ });
        }
        outputs.as_object_mut().unwrap().remove("token");
        outputs["id"] = json!(format!("{}-{n}", ctx.node));
        if self.schema.has_ephemeral_outputs() {
            outputs["token"] = json!(format!("tok-{n}-0"));
        }
        let created = Created {
            hold: None,
            outputs: outputs.into(),
            provider_state: json!({
                "serial": n
            }).into(),
        };
        if self.cloud.check_partial("create", &ctx.node) {
            return Err(created.partial("injected timeout after creation"));
        }
        return Ok(created);
    }

    async fn delete(&self, ctx: &OpContext, instance: &InstanceView, params: &Json) -> Result<(), OpError> {
        self.cloud.check_fail("delete", &ctx.node)?;
        self.cloud.work(&ctx.node).await;
        let id = instance.outputs["id"].as_str().unwrap_or("?").to_string();
        let shown = if params.as_object().is_some_and(|m| m.is_empty()) {
            String::new()
        } else {
            format!(" {params}")
        };
        self.cloud.log(format!("delete {id}{shown}"));
        return Ok(());
    }

    async fn import(&self, ctx: &OpContext, id: &Json) -> Result<Observed, OpError> {
        self.cloud.log(format!("import {} {id}", ctx.node));
        let id = id.as_str().ok_or("import id must be a string")?;
        let mut inputs = json!({ });
        for (gid, attrs) in self.cloud.drift.lock().unwrap().iter() {
            if gid == id {
                inputs = attrs.clone();
            }
        }
        let mut outputs = inputs.clone();
        outputs["id"] = json!(id);
        return Ok(Observed {
            inputs: inputs,
            outputs: outputs,
            provider_state: json!({
                "serial": 0
            }),
        });
    }

    async fn refresh(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Option<Observed>, OpError> {
        let id = instance.outputs["id"].as_str().unwrap_or("?").to_string();
        self.cloud.log(format!("refresh {} {}", ctx.node, instance.inputs));
        if self.cloud.gone.lock().unwrap().contains(&id) {
            return Ok(None);
        }
        let mut inputs = instance.inputs.clone();
        let mut outputs = instance.outputs.clone();
        for (gid, attrs) in self.cloud.drift.lock().unwrap().iter() {
            if *gid == id {
                for (k, v) in attrs.as_object().unwrap() {
                    if inputs.get(k).is_some() {
                        inputs[k] = v.clone();
                    }
                    outputs[k] = v.clone();
                }
            }
        }
        return Ok(Some(Observed {
            inputs: inputs,
            outputs: outputs,
            provider_state: instance.provider_state.clone(),
        }));
    }

    fn schema(&self) -> Schema {
        return self.schema.clone();
    }

    async fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        if ctx.dry {
            self.cloud.diffs.lock().unwrap().push(format!("diff-update {} {}", ctx.node, inputs));
            if self.cloud.force_replace.lock().unwrap().contains(&ctx.node.to_string()) {
                return Err(OpError::RequiresReplace("provider says so".into()));
            }
            let mut outputs = Value::from(inputs.clone());
            outputs.as_object_mut().map(|m| m.remove("token"));
            outputs["id"] = instance.outputs["id"].clone().into();
            if self.schema.has_ephemeral_outputs() {
                outputs["token"] = Value::Unknown;
            }
            return Ok(Created {
                hold: None,
                outputs: outputs,
                provider_state: instance.provider_state.clone().into(),
            });
        }
        self.cloud.check_fail("update", &ctx.node)?;
        {
            let mut f = self.cloud.force_replace.lock().unwrap();
            if let Some(pos) = f.iter().position(|x| *x == ctx.node.to_string()) {
                f.remove(pos);
                self.cloud.log(format!("refuse-update {}", ctx.node));
                return Err(OpError::RequiresReplace("provider says so".into()));
            }
        }
        self.cloud.work(&ctx.node).await;
        self.cloud.log(format!("update {} {}", ctx.node, inputs));
        let mut outputs = inputs.clone();
        outputs.as_object_mut().map(|m| m.remove("token"));
        outputs["id"] = instance.outputs["id"].clone();
        if self.schema.has_ephemeral_outputs() {
            let n = self.cloud.counter.fetch_add(1, Ordering::SeqCst) + 1;
            outputs["token"] = json!(format!("tok-{n}-u"));
        }
        let created = Created {
            hold: None,
            outputs: outputs.into(),
            provider_state: instance.provider_state.clone().into(),
        };
        if self.cloud.check_partial("update", &ctx.node) {
            return Err(created.partial("injected timeout after update"));
        }
        return Ok(created);
    }
}

pub fn registry(cloud: &Arc<Cloud>) -> Registry {
    let mut reg = Registry::new();
    reg
        .register_untyped(
            TypeId::new("thing"),
            Mock::new(
                cloud,
                Schema::new().input(Pattern::root(), ChangePolicy::Replace).input("size", ChangePolicy::Update),
            ),
        )
        .unwrap();
    reg
        .register_untyped(
            TypeId::new("keyed"),
            Mock::new(
                cloud,
                Schema::new()
                    .input(Pattern::root(), ChangePolicy::Replace)
                    .input("size", ChangePolicy::Update)
                    .ephemeral_input("token"),
            ),
        )
        .unwrap();
    reg
        .register_untyped(
            TypeId::new("cred"),
            Mock::new(
                cloud,
                Schema::new()
                    .input(Pattern::root(), ChangePolicy::Replace)
                    .ephemeral_output("token")
                    .sensitive_output("token"),
            ),
        )
        .unwrap();
    return reg;
}

pub fn reload(state: &State) -> State {
    let text = serde_json::to_string_pretty(&state.to_json()).unwrap();
    return State::from_json(serde_json::from_str(&text).unwrap()).unwrap();
}

pub async fn run(graph: &Graph, state: &mut State, reg: &Registry) -> Result<Report, ApplyError> {
    return apply(graph, std::mem::take(state), reg).await.store(state);
}

pub async fn run_collect(
    graph: &Graph,
    state: &mut State,
    reg: &Registry,
) -> (Result<Report, ApplyError>, Vec<Event>) {
    let c = Collect::default();
    let r = apply_with(graph, std::mem::take(state), reg, &Options::default().log(c.log())).await.store(state);
    return (r, c.events());
}
