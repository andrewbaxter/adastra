use {
    adastra::{
        Created,
        InstanceView,
        Json,
        Observed,
        OpContext,
        OpError,
        Registry,
        ResourceType,
        Schema,
        TypeId,
        Value as AValue,
    },
    base64::Engine as _,
    crate::schema::{
        Maskoid,
        ResourceDescription,
        fields,
        unwrap_option,
    },
    exterra::{
        ExTerra,
        LogLevel,
        Params,
        Provider,
        ProviderLog,
        ResourceState,
    },
    serde_json::{
        Map,
        Value,
        json,
    },
    std::{
        collections::HashMap,
        path::{
            Path,
            PathBuf,
        },
        sync::{
            Arc,
            Mutex,
        },
    },
};

fn applied(r: Result<ResourceState, anyhow::Error>) -> Result<Created, OpError> {
    let e = match r {
        Ok(rs) => return Ok(ExterraType::created(rs)),
        Err(e) => e,
    };
    if let Some(rr) = e.downcast_ref::<exterra::RequiresReplace>() {
        let shown: Vec<String> = rr.paths.iter().map(|p| p.join("/")).collect();
        return Err(OpError::RequiresReplace(format!("provider requires replacement for {}", shown.join(", "))));
    }
    return match e.downcast::<exterra::ApplyFailed>() {
        Ok(failed) => {
            let message = format!("{:#}", failed.error);
            match failed.state {
                Some(rs) => Err(ExterraType::created(rs).partial(message)),
                None => Err(OpError::Failed(message)),
            }
        },
        Err(e) => Err(fail(e)),
    };
}

pub type Error = anyhow::Error;

pub(crate) struct ExterraType {
    binary: PathBuf,
    computed: Vec<String>,
    desc: ResourceDescription,
    host: Arc<Host>,
    outputs: Vec<String>,
    schema: Schema,
    settable: Vec<String>,
}

impl ExterraType {
    fn created(rs: ResourceState) -> Created {
        return Created {
            outputs: AValue::from(rs.state.clone()),
            provider_state: AValue::from(Self::provider_state(&rs)),
        };
    }

    fn inputs_from_state(&self, state: &Json, keep: Option<&Map<String, Value>>) -> Json {
        let mut out = Map::new();
        let params = fields(&self.desc.params, &self.desc.resource_type).unwrap_or_default();
        if let Some(s) = state.as_object() {
            for name in &self.settable {
                let wanted = match keep {
                    Some(k) => k.contains_key(name),
                    None => s.get(name).is_some_and(|v| !v.is_null()),
                };
                if wanted && let Some(v) = s.get(name) {
                    let prior = keep.and_then(|k| k.get(name));
                    let folded = match params.iter().find(|f| f.name == name) {
                        Some(f) => fold(f.maskoid, v, prior),
                        None => v.clone(),
                    };
                    out.insert(name.clone(), folded);
                }
            }
        }
        return Value::Object(out);
    }

    fn is_data_source(&self) -> bool {
        return self.desc.is_data_source();
    }

    pub(crate) async fn logged<T>(&self, op: impl Future<Output = Result<T, OpError>>) -> Result<T, OpError> {
        let mark = self.host.recent.lock().unwrap().next;
        let result = op.await;
        if !matches!(result, Err(OpError::Failed(_) | OpError::Partial(..))) {
            return result;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let engine = self.binary.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let shown: Vec<String> =
            self
                .host
                .recent
                .lock()
                .unwrap()
                .lines
                .iter()
                .filter(|(seq, e, _)| *seq >= mark && *e == engine)
                .map(|(_, _, line)| format!("\n  {line}"))
                .collect();
        if shown.is_empty() {
            return result;
        }
        let shown = format!("\n{engine} logged:{}", shown.concat());
        return result.map_err(|e| match e {
            OpError::Failed(m) => OpError::Failed(m + &shown),
            OpError::Partial(created, m) => OpError::Partial(created, m + &shown),
            other => other,
        });
    }

    pub(crate) fn new(
        host: Arc<Host>,
        binary: &Path,
        desc: ResourceDescription,
    ) -> Result<ExterraType, crate::schema::SchemaError> {
        let schema = desc.schema()?;
        let params = fields(&desc.params, &desc.resource_type)?;
        let state = fields(&desc.state, &desc.resource_type)?;
        let settable = params.iter().map(|f| f.name.to_string()).collect();
        let outputs = state.iter().map(|f| f.name.to_string()).collect();
        let computed =
            state
                .iter()
                .filter(|f| params.iter().find(|p| p.name == f.name).is_none_or(|p| p.computed))
                .map(|f| f.name.to_string())
                .collect();
        return Ok(ExterraType {
            host: host,
            binary: binary.to_path_buf(),
            desc: desc,
            schema: schema,
            settable: settable,
            outputs: outputs,
            computed: computed,
        });
    }

    fn params(inputs: &Json) -> Result<Map<String, Value>, OpError> {
        let Some(m) = inputs.as_object() else {
            return Err(OpError::Failed(format!("inputs must be an object, got {inputs}")));
        };
        let mut params = m.clone();
        params.retain(|_, v| !v.is_null());
        return Ok(params);
    }

    fn predict(&self, prior: Option<&Json>, params: &Map<String, Value>) -> AValue {
        let mut out = std::collections::BTreeMap::new();
        for name in &self.outputs {
            let v = match params.get(name) {
                Some(v) => AValue::from(v.clone()),
                None => match (prior.and_then(|p| p.get(name)), self.computed.contains(name)) {
                    (Some(p), true) => AValue::from(p.clone()),
                    (_, true) => AValue::Unknown,
                    _ => AValue::Null,
                },
            };
            out.insert(name.clone(), v);
        }
        return AValue::Object(out);
    }

    async fn provider(&self, config: &Value) -> Result<Arc<Provider>, OpError> {
        return self.host.provider(&self.binary, config).await.map_err(fail);
    }

    fn provider_config(ctx: &OpContext) -> Result<Option<Value>, OpError> {
        let Some(config) = ctx.provider_config.to_json() else {
            if ctx.dry {
                return Ok(None);
            }
            return Err(OpError::Failed("the provider configuration is not resolved".into()));
        };
        if !config.is_object() {
            return Err(OpError::Failed(format!("the provider configuration must be an object, got {config}")));
        }
        return Ok(Some(config));
    }

    fn provider_state(rs: &ResourceState) -> Json {
        return json!({
            "schema_version": rs.schema_version,
            "private": base64:: engine:: general_purpose:: STANDARD.encode(&rs.private),
        });
    }

    async fn read_data(&self, provider: &Value, params: Map<String, Value>) -> Result<ResourceState, OpError> {
        let p = self.provider(provider).await?;
        return p.create(&self.desc.resource_type, Params(params)).await.map_err(fail);
    }

    fn resource_state(view: &InstanceView) -> Result<ResourceState, OpError> {
        let ps = &view.provider_state;
        let Some(private) = ps.get("private").and_then(Value::as_str) else {
            return Err(OpError::Failed(format!("provider state lacks string `private`: {ps}")));
        };
        let private =
            base64::engine::general_purpose::STANDARD
                .decode(private)
                .map_err(|e| OpError::Failed(format!("provider state has invalid private bytes: {e}")))?;
        let Some(schema_version) = ps.get("schema_version").and_then(Value::as_i64) else {
            return Err(OpError::Failed(format!("provider state lacks integer `schema_version`: {ps}")));
        };
        return Ok(ResourceState {
            state: view.outputs.clone(),
            schema_version: schema_version,
            private: private,
        });
    }
}

impl ResourceType for ExterraType {
    async fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        return self.logged(async {
            let params = Self::params(inputs)?;
            let provider = Self::provider_config(ctx)?;
            if self.is_data_source() {
                let Some(provider) = provider else {
                    return Ok(Created {
                        outputs: AValue::Unknown,
                        provider_state: AValue::Unknown,
                    });
                };
                return Ok(Self::created(self.read_data(&provider, params).await?));
            }
            if ctx.dry {
                return Ok(Created {
                    outputs: self.predict(None, &params),
                    provider_state: AValue::Null,
                });
            }
            let Some(provider) = provider else {
                unreachable!("the provider configuration is always resolved outside a dry run");
            };
            let p = self.provider(&provider).await?;
            return applied(p.create(&self.desc.resource_type, Params(params)).await);
        }).await;
    }

    async fn delete(&self, ctx: &OpContext, instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
        return self.logged(async {
            if self.is_data_source() {
                return Ok(());
            }
            let Some(provider) = Self::provider_config(ctx)? else {
                return Ok(());
            };
            let rs = Self::resource_state(instance)?;
            let p = self.provider(&provider).await?;
            return p.delete(&self.desc.resource_type, rs).await.map_err(fail);
        }).await;
    }

    async fn fetch(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Json, OpError> {
        return self.logged(async {
            if !self.is_data_source() {
                return Ok(instance.outputs.clone());
            }
            let Some(provider) = Self::provider_config(ctx)? else {
                return Ok(instance.outputs.clone());
            };
            return Ok(self.read_data(&provider, Self::params(&instance.inputs)?).await?.state);
        }).await;
    }

    async fn import(&self, ctx: &OpContext, id: &Json) -> Result<Observed, OpError> {
        return self.logged(async {
            if self.is_data_source() {
                return Err(OpError::Unsupported("data sources are read, not imported".into()));
            }
            let Some(m) = id.as_object() else {
                return Err(OpError::Failed(format!("import id must be an object with `id` or `state`, got {id}")));
            };
            let Some(provider) = Self::provider_config(ctx)? else {
                return Err(OpError::Failed("import needs a resolved provider configuration".into()));
            };
            let p = self.provider(&provider).await?;
            let rs = match m.get("state") {
                Some(s) => {
                    let private =
                        base64::engine::general_purpose::STANDARD
                            .decode(s.get("private").and_then(Value::as_str).unwrap_or_default())
                            .map_err(
                                |e| OpError::Failed(format!("Terraform state has invalid private bytes: {e}")),
                            )?;
                    let prior = ResourceState {
                        state: s.get("attributes").cloned().unwrap_or(Value::Null),
                        schema_version: s.get("schema_version").and_then(Value::as_i64).unwrap_or(0),
                        private: private,
                    };
                    let rs = p.refresh(&self.desc.resource_type, prior).await.map_err(fail)?;
                    if rs.state.is_null() {
                        return Err(OpError::Failed("the resource in the Terraform state no longer exists".into()));
                    }
                    rs
                },
                None => {
                    let id =
                        m
                            .get("id")
                            .and_then(Value::as_str)
                            .ok_or("import object needs a string `id` or a Terraform `state`")?
                            .to_string();
                    p.import(&self.desc.resource_type, &id).await.map_err(fail)?
                },
            };
            let inputs = self.inputs_from_state(&rs.state, m.get("shape").and_then(Value::as_object));
            return Ok(Observed {
                inputs: inputs,
                provider_state: Self::provider_state(&rs),
                outputs: rs.state,
            });
        }).await;
    }

    async fn refresh(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Option<Observed>, OpError> {
        return self.logged(async {
            let params = Self::params(&instance.inputs)?;
            let Some(provider) = Self::provider_config(ctx)? else {
                return Err(OpError::Failed("refresh needs a resolved provider configuration".into()));
            };
            if self.is_data_source() {
                let rs = self.read_data(&provider, params).await?;
                return Ok(Some(Observed {
                    inputs: instance.inputs.clone(),
                    provider_state: Self::provider_state(&rs),
                    outputs: rs.state,
                }));
            }
            let rs = Self::resource_state(instance)?;
            let p = self.provider(&provider).await?;
            let rs = p.refresh(&self.desc.resource_type, rs).await.map_err(fail)?;
            if rs.state.is_null() {
                return Ok(None);
            }
            let mut inputs = self.inputs_from_state(&rs.state, Some(&params));
            if inputs != instance.inputs {
                let plan =
                    p.plan_modify(&self.desc.resource_type, rs.clone(), Params(params)).await.map_err(fail)?;
                if !plan.changed && plan.requires_replace.is_empty() {
                    inputs = instance.inputs.clone();
                }
            }
            return Ok(Some(Observed {
                inputs: inputs,
                provider_state: Self::provider_state(&rs),
                outputs: rs.state,
            }));
        }).await;
    }

    fn schema(&self) -> Schema {
        return self.schema.clone();
    }

    async fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        return self.logged(async {
            let params = Self::params(inputs)?;
            let provider = Self::provider_config(ctx)?;
            if self.is_data_source() {
                let Some(provider) = provider else {
                    return Ok(Created {
                        outputs: AValue::Unknown,
                        provider_state: AValue::Unknown,
                    });
                };
                return Ok(Self::created(self.read_data(&provider, params).await?));
            }
            if params == Self::params(&instance.inputs)? {
                return Ok(Created {
                    outputs: AValue::from(instance.outputs.clone()),
                    provider_state: AValue::from(instance.provider_state.clone()),
                });
            }
            let Some(provider) = provider else {
                return Ok(Created {
                    outputs: self.predict(Some(&instance.outputs), &params),
                    provider_state: AValue::from(instance.provider_state.clone()),
                });
            };
            let rs = Self::resource_state(instance)?;
            let p = self.provider(&provider).await?;
            if ctx.dry {
                let plan =
                    p.plan_modify(&self.desc.resource_type, rs, Params(params.clone())).await.map_err(fail)?;
                if !plan.requires_replace.is_empty() {
                    let shown: Vec<String> = plan.requires_replace.iter().map(|p| p.join("/")).collect();
                    return Err(
                        OpError::RequiresReplace(format!("provider requires replacement for {}", shown.join(", "))),
                    );
                }
                return Ok(Created {
                    outputs: self.predict(Some(&instance.outputs), &params),
                    provider_state: AValue::from(instance.provider_state.clone()),
                });
            }
            return applied(p.modify(&self.desc.resource_type, rs, Params(params)).await);
        }).await;
    }
}

fn fail(e: anyhow::Error) -> OpError {
    return OpError::Failed(format!("{e:#}"));
}

fn fold(maskoid: &Maskoid, observed: &Value, prior: Option<&Value>) -> Value {
    return match (unwrap_option(maskoid), observed) {
        (Maskoid::Set(_), Value::Array(seen)) => {
            let Some(Value::Array(before)) = prior else {
                return observed.clone();
            };
            let mut a: Vec<String> = seen.iter().map(Value::to_string).collect();
            let mut b: Vec<String> = before.iter().map(Value::to_string).collect();
            a.sort();
            b.sort();
            if a == b {
                Value::Array(before.clone())
            } else {
                observed.clone()
            }
        },
        (Maskoid::List(e), Value::Array(seen)) => {
            let before = prior.and_then(Value::as_array).filter(|b| b.len() == seen.len());
            Value::Array(
                seen
                    .iter()
                    .enumerate()
                    .map(|(i, v)| fold(&e.element, v, before.and_then(|b| b.get(i))))
                    .collect(),
            )
        },
        (Maskoid::StringMap(e), Value::Object(seen)) => {
            let before = prior.and_then(Value::as_object);
            Value::Object(
                seen
                    .iter()
                    .map(|(k, v)| (k.clone(), fold(&e.element, v, before.and_then(|b| b.get(k)))))
                    .collect(),
            )
        },
        (Maskoid::Record(r), Value::Object(seen)) => {
            let before = prior.and_then(Value::as_object);
            Value::Object(seen.iter().filter(|(k, _)| before.is_none_or(|b| b.contains_key(*k))).map(|(k, v)| {
                let folded = match r.fields.get(k) {
                    Some(f) => fold(&f.maskoid, v, before.and_then(|b| b.get(k))),
                    None => v.clone(),
                };
                return (k.clone(), folded);
            }).collect())
        },
        _ => observed.clone(),
    };
}

pub struct Host {
    et: ExTerra,
    providers: Mutex<Providers>,
    pub(crate) recent: Arc<Mutex<Recent>>,
}

impl Host {
    pub(crate) async fn describe(
        &self,
        name: &str,
        binary: &Path,
        resource_type: &str,
    ) -> Result<ResourceDescription, anyhow::Error> {
        let p = self.provider(binary, &json!({ })).await?;
        let binding = |s: schemask_core::v1::SchemaskV1, name: &str| -> Result<Maskoid, anyhow::Error> {
            let mut s = s;
            return s.bindings.remove(name).ok_or_else(|| anyhow::anyhow!("schemask lacks binding {name}"));
        };
        return Ok(ResourceDescription {
            provider_name: name.to_string(),
            resource_type: resource_type.to_string(),
            provider: binding(p.provider_schemask()?, "Params")?,
            params: binding(p.params_schemask(resource_type)?, "Params")?,
            state: binding(p.state_schemask(resource_type)?, "State")?,
        });
    }

    pub fn new(terraform_version: Option<String>) -> Result<Arc<Host>, Error> {
        return Self::new_with_log(terraform_version, |_| { });
    }

    pub fn new_with_log(
        terraform_version: Option<String>,
        log: impl Fn(&ProviderLog) + Send + Sync + 'static,
    ) -> Result<Arc<Host>, Error> {
        let recent = Arc::new(Mutex::new(Recent::default()));
        let keep = recent.clone();
        return Ok(Arc::new(Host {
            et: ExTerra::new(terraform_version)?.log(move |l: &ProviderLog| {
                keep.lock().unwrap().record(l);
                log(l);
            }),
            providers: Mutex::new(HashMap::new()),
            recent: recent,
        }));
    }

    async fn provider(&self, binary: &Path, config: &Value) -> Result<Arc<Provider>, anyhow::Error> {
        let key = (binary.to_path_buf(), serde_json::to_string(config)?);
        let slot = self.providers.lock().unwrap().entry(key).or_default().clone();
        let Value::Object(m) = config else {
            anyhow::bail!("provider configuration must be an object, got {config}");
        };
        return slot
            .get_or_try_init(async || Ok(Arc::new(self.et.provider(binary, Params(m.clone())).await?)))
            .await
            .cloned();
    }

    pub(crate) fn register_all(
        self: &Arc<Self>,
        registry: &mut Registry,
        binary: &Path,
        descs: Vec<ResourceDescription>,
    ) -> Result<Vec<TypeId>, anyhow::Error> {
        let mut ids = Vec::new();
        for desc in descs {
            let id = desc.type_id();
            registry.register_untyped(id.clone(), ExterraType::new(self.clone(), binary, desc)?)?;
            ids.push(id);
        }
        return Ok(ids);
    }

    #[doc(hidden)]
    pub async fn register_generated(
        self: &Arc<Self>,
        registry: &mut Registry,
        binary: &Path,
        name: &str,
        schemas: &[(&str, &str)],
    ) -> Result<Vec<TypeId>, Error> {
        let mut descs = Vec::new();
        for (resource_type, want) in schemas {
            let d = self.describe(name, binary, resource_type).await?;
            let got = d.hash();
            if got != *want {
                anyhow::bail!(
                    "{resource_type} from {} has a different shape than the code was generated from (hash {got}, expected {want}); use the provider version the code was generated for, or regenerate it",
                    binary.display()
                );
            }
            descs.push(d);
        }
        return self.register_all(registry, binary, descs);
    }
}

pub fn log_stderr(min: LogLevel) -> impl Fn(&ProviderLog) + Send + Sync + 'static {
    return move |l: &ProviderLog| {
        if l.level >= min {
            match l.resource() {
                Some(r) => eprintln!("{} {r} {}: {}", l.engine, l.level, l.message),
                None => eprintln!("{} {}: {}", l.engine, l.level, l.message),
            }
        }
    };
}

type Providers = HashMap<(PathBuf, String), Arc<tokio::sync::OnceCell<Arc<Provider>>>>;

#[derive(Default)]
pub(crate) struct Recent {
    lines: std::collections::VecDeque<(u64, String, String)>,
    next: u64,
}

impl Recent {
    pub(crate) fn record(&mut self, l: &ProviderLog) {
        if l.level < LogLevel::Info {
            return;
        }
        let line = match l.resource() {
            Some(t) => format!("{} {t}: {}", l.level, l.message),
            None => format!("{}: {}", l.level, l.message),
        };
        self.lines.push_back((self.next, l.engine.clone(), line));
        self.next += 1;
        if self.lines.len() > 200 {
            self.lines.pop_front();
        }
    }
}
