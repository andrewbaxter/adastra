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
    PROVIDER_KEY,
    ResourceDescription,
    fields,
};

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
        let params = Params(match config {
            Value::Object(m) => m.clone(),
            Value::Null => Map::new(),
            other => anyhow::bail!("provider configuration must be an object, got {other}"),
        });
        let p = Arc::new(self.rt.block_on(self.et.provider(binary, params))?);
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
        binary: &Path,
        config: &Value,
        resource_type: &str,
    ) -> Result<ResourceDescription, anyhow::Error> {
        let p = self.provider(binary, config)?;
        let binding = |s: &dyn erased::Ser, name: &str| -> Result<Value, anyhow::Error> {
            let v = s.to_value()?;
            return v
                .get("bindings")
                .and_then(|b| b.get(name))
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("schemask lacks binding {name}"));
        };
        return Ok(ResourceDescription {
            resource_type: resource_type.to_string(),
            provider: binding(&p.provider_schemask()?, "Params")?,
            params: binding(&p.params_schemask(resource_type)?, "Params")?,
            state: binding(&p.state_schemask(resource_type)?, "State")?,
        });
    }

    pub fn describe_all(&self, binary: &Path, config: &Value) -> Result<Vec<ResourceDescription>, anyhow::Error> {
        let mut out = Vec::new();
        for rt in self.list_resource_types(binary, config)? {
            out.push(self.describe(binary, config, &rt)?);
        }
        return Ok(out);
    }

    pub fn register(
        self: &Arc<Self>,
        registry: &mut Registry,
        type_id: &str,
        binary: &Path,
        desc: ResourceDescription,
    ) {
        registry.register(type_id, Box::new(ExterraType::new(self.clone(), binary, desc)));
    }

    pub fn register_all(
        self: &Arc<Self>,
        registry: &mut Registry,
        prefix: &str,
        binary: &Path,
        descs: Vec<ResourceDescription>,
    ) -> Vec<String> {
        let mut ids = Vec::new();
        for d in descs {
            let id = format!("{prefix}:{}", d.resource_type);
            self.register(registry, &id, binary, d);
            ids.push(id);
        }
        return ids;
    }
}

mod erased {
    pub trait Ser {
        fn to_value(&self) -> Result<serde_json::Value, serde_json::Error>;
    }

    impl<T: serde::Serialize> Ser for T {
        fn to_value(&self) -> Result<serde_json::Value, serde_json::Error> {
            return serde_json::to_value(self);
        }
    }
}

pub struct ExterraType {
    host: Arc<Host>,
    binary: PathBuf,
    desc: ResourceDescription,
    schema: Schema,
    settable: Vec<String>,
    computed: Vec<String>,
}

impl ExterraType {
    pub fn new(host: Arc<Host>, binary: &Path, desc: ResourceDescription) -> ExterraType {
        let schema = desc.schema();
        let params = fields(&desc.params);
        let settable = params.iter().map(|f| f.name.to_string()).collect();
        let computed =
            fields(&desc.state)
                .iter()
                .filter(|f| params.iter().find(|p| p.name == f.name).is_none_or(|p| p.computed))
                .map(|f| f.name.to_string())
                .collect();
        return ExterraType {
            host: host,
            binary: binary.to_path_buf(),
            desc: desc,
            schema: schema,
            settable: settable,
            computed: computed,
        };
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
        let provider = params.remove(PROVIDER_KEY).unwrap_or(Value::Object(Map::new()));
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
        let private = match ps.get("private").and_then(Value::as_str) {
            Some(b) => base64::engine::general_purpose::STANDARD
                .decode(b)
                .map_err(|e| OpError::Failed(format!("provider state has invalid private bytes: {e}")))?,
            None => Vec::new(),
        };
        return Ok(ResourceState {
            state: view.outputs.clone(),
            schema_version: ps.get("schema_version").and_then(Value::as_i64).unwrap_or(0),
            private: private,
        });
    }

    fn created(rs: ResourceState) -> Created {
        return Created {
            outputs: rs.state,
            provider_state: json!({
                "schema_version": rs.schema_version,
                "private": base64:: engine:: general_purpose:: STANDARD.encode(&rs.private),
            }),
        };
    }

    fn read_data(&self, provider: &Value, params: Map<String, Value>) -> Result<Created, OpError> {
        let p = self.provider(provider)?;
        let rs = self.block_on(p.create(&self.desc.resource_type, Params(params)))?;
        return Ok(Self::created(rs));
    }

    fn predict(&self, prior: Option<&Json>, params: &Map<String, Value>) -> Json {
        let mut out = Map::new();
        for f in fields(&self.desc.state) {
            let v = match params.get(f.name) {
                Some(v) => v.clone(),
                None => match (prior.and_then(|p| p.get(f.name)), self.computed.iter().any(|c| c == f.name)) {
                    (Some(p), true) => p.clone(),
                    (_, true) => adastra::unknown(),
                    _ => Value::Null,
                },
            };
            out.insert(f.name.to_string(), v);
        }
        return Value::Object(out);
    }

    fn inputs_from_state(&self, provider: Value, state: &Json, keep: Option<&Map<String, Value>>) -> Json {
        let mut out = Map::new();
        out.insert(PROVIDER_KEY.to_string(), provider);
        if let Some(s) = state.as_object() {
            for name in &self.settable {
                let wanted = match keep {
                    Some(k) => k.contains_key(name),
                    None => s.get(name).is_some_and(|v| !v.is_null()),
                };
                if wanted && let Some(v) = s.get(name) {
                    out.insert(name.clone(), v.clone());
                }
            }
        }
        return Value::Object(out);
    }
}

fn fail(e: anyhow::Error) -> OpError {
    return OpError::Failed(format!("{e:#}"));
}

impl ResourceType for ExterraType {
    fn schema(&self) -> Schema {
        return self.schema.clone();
    }

    fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        let (provider, params) = Self::split(inputs)?;
        if self.is_data_source() {
            return self.read_data(&provider, params);
        }
        if ctx.dry {
            return Ok(Created {
                outputs: self.predict(None, &params),
                provider_state: Value::Null,
            });
        }
        let p = self.provider(&provider)?;
        let rs = self.block_on(p.create(&self.desc.resource_type, Params(params)))?;
        return Ok(Self::created(rs));
    }

    fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        let (provider, params) = Self::split(inputs)?;
        if self.is_data_source() {
            return self.read_data(&provider, params);
        }
        let (_, old_params) = Self::split(&instance.inputs)?;
        if params == old_params {
            return Ok(Created {
                outputs: instance.outputs.clone(),
                provider_state: instance.provider_state.clone(),
            });
        }
        let p = self.provider(&provider)?;
        let rs = Self::resource_state(instance)?;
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
                provider_state: instance.provider_state.clone(),
            });
        }
        return match self.host.rt.block_on(p.modify(&self.desc.resource_type, rs, Params(params))) {
            Ok(rs) => Ok(Self::created(rs)),
            Err(e) => match e.downcast_ref::<exterra::RequiresReplace>() {
                Some(rr) => {
                    let shown: Vec<String> = rr.paths.iter().map(|p| p.join("/")).collect();
                    Err(OpError::RequiresReplace(format!("provider requires replacement for {}", shown.join(", "))))
                },
                None => Err(fail(e)),
            },
        };
    }

    fn delete(&self, _ctx: &OpContext, instance: &InstanceView, params: &Json) -> Result<(), OpError> {
        if self.is_data_source() {
            return Ok(());
        }
        let provider = match params.get(PROVIDER_KEY) {
            Some(p) if !p.is_null() => p.clone(),
            _ => Self::split(&instance.inputs)?.0,
        };
        let p = self.provider(&provider)?;
        let rs = Self::resource_state(instance)?;
        return self.block_on(p.delete(&self.desc.resource_type, rs));
    }

    fn refresh(&self, _ctx: &OpContext, instance: &InstanceView) -> Result<Option<Observed>, OpError> {
        let (provider, params) = Self::split(&instance.inputs)?;
        if self.is_data_source() {
            let c = self.read_data(&provider, params)?;
            return Ok(Some(Observed {
                inputs: instance.inputs.clone(),
                outputs: c.outputs,
                provider_state: c.provider_state,
            }));
        }
        let p = self.provider(&provider)?;
        let rs = Self::resource_state(instance)?;
        let rs = self.block_on(p.refresh(&self.desc.resource_type, rs))?;
        if rs.state.is_null() {
            return Ok(None);
        }
        let inputs = self.inputs_from_state(provider, &rs.state, Some(&params));
        let c = Self::created(rs);
        return Ok(Some(Observed {
            inputs: inputs,
            outputs: c.outputs,
            provider_state: c.provider_state,
        }));
    }

    fn fetch(&self, _ctx: &OpContext, instance: &InstanceView) -> Result<Json, OpError> {
        if !self.is_data_source() {
            return Ok(instance.outputs.clone());
        }
        let (provider, params) = Self::split(&instance.inputs)?;
        return Ok(self.read_data(&provider, params)?.outputs);
    }

    fn import(&self, _ctx: &OpContext, id: &Json) -> Result<Observed, OpError> {
        if self.is_data_source() {
            return Err(OpError::Unsupported("data sources are read, not imported".into()));
        }
        let (provider, id) = match id {
            Value::String(s) => (Value::Object(Map::new()), s.clone()),
            Value::Object(m) => {
                let id = m.get("id").and_then(Value::as_str).ok_or("import object needs a string `id`")?;
                (m.get(PROVIDER_KEY).cloned().unwrap_or(Value::Object(Map::new())), id.to_string())
            },
            other => {
                return Err(OpError::Failed(format!("import id must be a string or object, got {other}")));
            },
        };
        let p = self.provider(&provider)?;
        let rs = self.block_on(p.import(&self.desc.resource_type, &id))?;
        let inputs = self.inputs_from_state(provider, &rs.state, None);
        let c = Self::created(rs);
        return Ok(Observed {
            inputs: inputs,
            outputs: c.outputs,
            provider_state: c.provider_state,
        });
    }
}
