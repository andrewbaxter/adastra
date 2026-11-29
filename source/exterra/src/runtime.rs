use std::collections::HashMap;
use std::path::{
    Path,
    PathBuf,
};
use std::sync::{
    Arc,
    Mutex,
};
use adastra::{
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
};
use base64::Engine as _;
use exterra::{
    ExTerra,
    Params,
    Provider,
    ResourceState,
};
use serde_json::{
    Map,
    Value,
    json,
};
use crate::schema::{
    DATA_PREFIX,
    Maskoid,
    PROVIDER_KEY,
    ProviderSource,
    ResourceDescription,
    fields,
    unwrap_option,
};

pub type Error = anyhow::Error;
type Providers = HashMap<(PathBuf, String), Arc<Provider>>;

pub struct Host {
    et: ExTerra,
    rt: tokio::runtime::Runtime,
    providers: Mutex<Providers>,
}

impl Host {
    pub fn new(terraform_version: Option<String>) -> Result<Arc<Host>, anyhow::Error> {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
        return Ok(Arc::new(Host {
            et: ExTerra::new(terraform_version)?,
            rt: rt,
            providers: Mutex::new(HashMap::new()),
        }));
    }

    fn provider(&self, binary: &Path, config: &Value) -> Result<Arc<Provider>, anyhow::Error> {
        let key = (binary.to_path_buf(), serde_json::to_string(config)?);
        if let Some(p) = self.providers.lock().unwrap().get(&key) {
            return Ok(p.clone());
        }
        let Value::Object(m) = config else {
            anyhow::bail!("provider configuration must be an object, got {config}");
        };
        let p = Arc::new(self.rt.block_on(self.et.provider(binary, Params(m.clone())))?);
        self.providers.lock().unwrap().insert(key, p.clone());
        return Ok(p);
    }

    pub fn list_resource_types(&self, binary: &Path, config: &Value) -> Result<Vec<String>, anyhow::Error> {
        let p = self.provider(binary, config)?;
        let mut types = p.list_resource_types();
        types.extend(p.list_datasource_types().into_iter().map(|t| format!("{DATA_PREFIX}{t}")));
        return Ok(types);
    }

    pub fn describe(
        &self,
        source: &ProviderSource,
        binary: &Path,
        config: &Value,
        resource_type: &str,
    ) -> Result<ResourceDescription, anyhow::Error> {
        let p = self.provider(binary, config)?;
        let binding = |s: schemask_core::v1::SchemaskV1, name: &str| -> Result<Maskoid, anyhow::Error> {
            let mut s = s;
            return s.bindings.remove(name).ok_or_else(|| anyhow::anyhow!("schemask lacks binding {name}"));
        };
        return Ok(ResourceDescription {
            source: source.clone(),
            describe_config: config.clone(),
            resource_type: resource_type.to_string(),
            provider: binding(p.provider_schemask()?, "Params")?,
            params: binding(p.params_schemask(resource_type)?, "Params")?,
            state: binding(p.state_schemask(resource_type)?, "State")?,
        });
    }

    pub fn describe_all(
        &self,
        source: &ProviderSource,
        binary: &Path,
        config: &Value,
    ) -> Result<Vec<ResourceDescription>, anyhow::Error> {
        let mut out = Vec::new();
        for rt in self.list_resource_types(binary, config)? {
            out.push(self.describe(source, binary, config, &rt)?);
        }
        return Ok(out);
    }

    pub fn register(
        self: &Arc<Self>,
        registry: &mut Registry,
        binary: &Path,
        desc: ResourceDescription,
    ) -> Result<TypeId, anyhow::Error> {
        let id = desc.type_id();
        registry.register(id.clone(), Box::new(ExterraType::new(self.clone(), binary, desc)?))?;
        return Ok(id);
    }

    pub fn register_all(
        self: &Arc<Self>,
        registry: &mut Registry,
        binary: &Path,
        descs: Vec<ResourceDescription>,
    ) -> Result<Vec<TypeId>, anyhow::Error> {
        let mut ids = Vec::new();
        for d in descs {
            ids.push(self.register(registry, binary, d)?);
        }
        return Ok(ids);
    }

    pub fn register_verified(
        self: &Arc<Self>,
        registry: &mut Registry,
        source: &ProviderSource,
        binary: &Path,
        describe_config: &str,
        schemas: &[(&str, &str)],
    ) -> Result<Vec<TypeId>, anyhow::Error> {
        let config: Value = serde_json::from_str(describe_config)?;
        let mut descs = Vec::new();
        for (resource_type, want) in schemas {
            let d = self.describe(source, binary, &config, resource_type)?;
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

pub struct ExterraType {
    host: Arc<Host>,
    binary: PathBuf,
    desc: ResourceDescription,
    schema: Schema,
    settable: Vec<String>,
    outputs: Vec<String>,
    computed: Vec<String>,
}

impl ExterraType {
    pub fn new(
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

    pub fn description(&self) -> &ResourceDescription {
        return &self.desc;
    }

    fn is_data_source(&self) -> bool {
        return self.desc.is_data_source();
    }

    fn split(inputs: &Json) -> Result<(Value, Map<String, Value>), OpError> {
        let Some(m) = inputs.as_object() else {
            return Err(OpError::Failed(format!("inputs must be an object, got {inputs}")));
        };
        let mut params = m.clone();
        let provider = match params.remove(PROVIDER_KEY) {
            Some(p @ Value::Object(_)) => p,
            Some(other) => {
                return Err(OpError::Failed(format!("`{PROVIDER_KEY}` must be an object, got {other}")));
            },
            None => return Err(OpError::Failed(format!("inputs have no `{PROVIDER_KEY}` configuration"))),
        };
        params.retain(|_, v| !v.is_null());
        return Ok((provider, params));
    }

    fn provider(&self, config: &Value) -> Result<Arc<Provider>, OpError> {
        return self.host.provider(&self.binary, config).map_err(fail);
    }

    fn block_on<T>(&self, f: impl Future<Output = Result<T, anyhow::Error>>) -> Result<T, OpError> {
        return self.host.rt.block_on(f).map_err(fail);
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

    fn provider_state(rs: &ResourceState) -> Json {
        return json!({
            "schema_version": rs.schema_version,
            "private": base64:: engine:: general_purpose:: STANDARD.encode(&rs.private),
        });
    }

    fn created(rs: ResourceState) -> Created {
        return Created {
            outputs: AValue::from(rs.state.clone()),
            provider_state: AValue::from(Self::provider_state(&rs)),
        };
    }

    fn read_data(&self, provider: &Value, params: Map<String, Value>) -> Result<ResourceState, OpError> {
        let p = self.provider(provider)?;
        return self.block_on(p.create(&self.desc.resource_type, Params(params)));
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

    fn inputs_from_state(&self, provider: Value, state: &Json, keep: Option<&Map<String, Value>>) -> Json {
        let mut out = Map::new();
        out.insert(PROVIDER_KEY.to_string(), provider);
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

fn prune(observed: &Value, shape: &Value) -> Value {
    return match (observed, shape) {
        (Value::Object(o), Value::Object(s)) => {
            Value::Object(o.iter().filter_map(|(k, v)| s.get(k).map(|s| (k.clone(), prune(v, s)))).collect())
        },
        (Value::Array(o), Value::Array(s)) if o.len() == s.len() => {
            Value::Array(o.iter().zip(s).map(|(v, s)| prune(v, s)).collect())
        },
        _ => observed.clone(),
    };
}

fn fail(e: anyhow::Error) -> OpError {
    return OpError::Failed(format!("{e:#}"));
}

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

impl ResourceType for ExterraType {
    fn schema(&self) -> Schema {
        return self.schema.clone();
    }

    fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        let (provider, params) = Self::split(inputs)?;
        if self.is_data_source() {
            return Ok(Self::created(self.read_data(&provider, params)?));
        }
        if ctx.dry {
            return Ok(Created {
                outputs: self.predict(None, &params),
                provider_state: AValue::Null,
            });
        }
        let p = self.provider(&provider)?;
        return applied(self.host.rt.block_on(p.create(&self.desc.resource_type, Params(params))));
    }

    fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        let (provider, params) = Self::split(inputs)?;
        if self.is_data_source() {
            return Ok(Self::created(self.read_data(&provider, params)?));
        }
        let (_, old_params) = Self::split(&instance.inputs)?;
        if params == old_params {
            return Ok(Created {
                outputs: AValue::from(instance.outputs.clone()),
                provider_state: AValue::from(instance.provider_state.clone()),
            });
        }
        let rs = Self::resource_state(instance)?;
        let p = self.provider(&provider)?;
        if ctx.dry {
            let plan = self.block_on(p.plan_modify(&self.desc.resource_type, rs, Params(params.clone())))?;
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
        return applied(self.host.rt.block_on(p.modify(&self.desc.resource_type, rs, Params(params))));
    }

    fn delete(&self, _ctx: &OpContext, instance: &InstanceView, params: &Json) -> Result<(), OpError> {
        if self.is_data_source() {
            return Ok(());
        }
        let provider = match params.get(PROVIDER_KEY) {
            Some(p) if !p.is_null() => p.clone(),
            _ => Self::split(&instance.inputs)?.0,
        };
        let rs = Self::resource_state(instance)?;
        let p = self.provider(&provider)?;
        return self.block_on(p.delete(&self.desc.resource_type, rs));
    }

    fn refresh(&self, _ctx: &OpContext, instance: &InstanceView) -> Result<Option<Observed>, OpError> {
        let (provider, params) = Self::split(&instance.inputs)?;
        if self.is_data_source() {
            let rs = self.read_data(&provider, params)?;
            return Ok(Some(Observed {
                inputs: instance.inputs.clone(),
                provider_state: Self::provider_state(&rs),
                outputs: rs.state,
            }));
        }
        let rs = Self::resource_state(instance)?;
        let p = self.provider(&provider)?;
        let rs = self.block_on(p.refresh(&self.desc.resource_type, rs))?;
        if rs.state.is_null() {
            return Ok(None);
        }
        let mut inputs = self.inputs_from_state(provider, &rs.state, Some(&params));
        if inputs != instance.inputs {
            let plan = self.block_on(p.plan_modify(&self.desc.resource_type, rs.clone(), Params(params)))?;
            if !plan.changed && plan.requires_replace.is_empty() {
                inputs = instance.inputs.clone();
            }
        }
        return Ok(Some(Observed {
            inputs: inputs,
            provider_state: Self::provider_state(&rs),
            outputs: rs.state,
        }));
    }

    fn fetch(&self, _ctx: &OpContext, instance: &InstanceView) -> Result<Json, OpError> {
        if !self.is_data_source() {
            return Ok(instance.outputs.clone());
        }
        let (provider, params) = Self::split(&instance.inputs)?;
        return Ok(self.read_data(&provider, params)?.state);
    }

    fn import(&self, _ctx: &OpContext, id: &Json) -> Result<Observed, OpError> {
        if self.is_data_source() {
            return Err(OpError::Unsupported("data sources are read, not imported".into()));
        }
        let Some(m) = id.as_object() else {
            return Err(
                OpError::Failed(
                    format!("import id must be an object with `{PROVIDER_KEY}` and `id` or `state`, got {id}"),
                ),
            );
        };
        let provider = match m.get(PROVIDER_KEY) {
            Some(p @ Value::Object(_)) => p.clone(),
            _ => return Err(OpError::Failed(format!("import object needs an object `{PROVIDER_KEY}`"))),
        };
        let p = self.provider(&provider)?;
        let rs = match m.get("state") {
            Some(s) => {
                let private =
                    base64::engine::general_purpose::STANDARD
                        .decode(s.get("private").and_then(Value::as_str).unwrap_or_default())
                        .map_err(|e| OpError::Failed(format!("Terraform state has invalid private bytes: {e}")))?;
                let prior = ResourceState {
                    state: s.get("attributes").cloned().unwrap_or(Value::Null),
                    schema_version: s.get("schema_version").and_then(Value::as_i64).unwrap_or(0),
                    private: private,
                };
                let rs = self.block_on(p.refresh(&self.desc.resource_type, prior))?;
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
                self.block_on(p.import(&self.desc.resource_type, &id))?
            },
        };
        let inputs = match m.get("shape").and_then(Value::as_object) {
            Some(shape) => {
                let mut inputs = self.inputs_from_state(provider, &rs.state, Some(shape));
                if let Some(o) = inputs.as_object_mut() {
                    for (k, v) in o.iter_mut() {
                        if let Some(s) = shape.get(k) {
                            *v = prune(v, s);
                        }
                    }
                }
                inputs
            },
            None => self.inputs_from_state(provider, &rs.state, None),
        };
        return Ok(Observed {
            inputs: inputs,
            provider_state: Self::provider_state(&rs),
            outputs: rs.state,
        });
    }
}
