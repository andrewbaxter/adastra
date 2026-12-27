use {
    adastra::{
        Created,
        Ephemeral,
        InstanceView,
        Json,
        Observed,
        OpContext,
        OpError,
        Prior,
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
        Toward,
        computed,
        fields,
        from_terraform,
        terraform_path,
        to_terraform,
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

pub type Error = anyhow::Error;

pub(crate) struct ExterraType {
    binary: PathBuf,
    computed: Vec<String>,
    desc: ResourceDescription,
    host: Arc<Host>,
    outputs: Vec<String>,
    schema: Schema,
    settable: Vec<String>,
    terraform: ResourceDescription,
}

impl ExterraType {
    fn applied(&self, r: Result<ResourceState, anyhow::Error>) -> Result<Created, OpError> {
        let e = match r {
            Ok(rs) => return Ok(Self::created(self.ours(rs))),
            Err(e) => e,
        };
        if let Some(rr) = e.downcast_ref::<exterra::RequiresReplace>() {
            let shown: Vec<String> =
                rr
                    .paths
                    .iter()
                    .map(|p| terraform_path(&self.terraform.params, p, Toward::Adastra).join("/"))
                    .collect();
            return Err(OpError::RequiresReplace(format!("provider requires replacement for {}", shown.join(", "))));
        }
        return match e.downcast::<exterra::ApplyFailed>() {
            Ok(failed) => {
                let message = format!("{:#}", failed.error);
                match failed.state {
                    Some(rs) => Err(Self::created(self.ours(rs)).partial(message)),
                    None => Err(OpError::Failed(message)),
                }
            },
            Err(e) => Err(fail(e)),
        };
    }

    fn created(rs: ResourceState) -> Created {
        return Created {
            hold: None,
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
                                        .map(
                                            |(k, v)| (
                                                k.clone(),
                                                fold(&e.element, v, before.and_then(|b| b.get(k))),
                                            ),
                                        )
                                        .collect(),
                                )
                            },
                            (Maskoid::Record(r), Value::Object(seen)) => {
                                let before = prior.and_then(Value::as_object);
                                Value::Object(
                                    seen
                                        .iter()
                                        .filter(|(k, _)| before.is_none_or(|b| b.contains_key(*k)))
                                        .map(|(k, v)| {
                                            let folded = match r.fields.get(k) {
                                                Some(f) => fold(&f.maskoid, v, before.and_then(|b| b.get(k))),
                                                None => v.clone(),
                                            };
                                            return (k.clone(), folded);
                                        })
                                        .collect(),
                                )
                            },
                            _ => observed.clone(),
                        };
                    }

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
            OpError::Partial(mut partial) => {
                partial.error += &shown;
                OpError::Partial(partial)
            },
            other => other,
        });
    }

    pub(crate) fn new(
        host: Arc<Host>,
        binary: &Path,
        desc: ResourceDescription,
    ) -> Result<ExterraType, crate::schema::SchemaError> {
        let schema = desc.schema()?;
        let terraform = desc;
        let desc = terraform.for_adastra();
        let params = fields(&desc.params, &desc.resource_type)?;
        let state = fields(&desc.state, &desc.resource_type)?;
        let settable = params.iter().map(|f| f.name.to_string()).collect();
        let outputs = state.iter().map(|f| f.name.to_string()).collect();
        let computed =
            state
                .iter()
                .filter(|f| computed(params.iter().find(|p| p.name == f.name).map(|p| p.maskoid)))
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
            terraform: terraform,
        });
    }

    async fn open(&self, provider: &Value, params: Map<String, Value>) -> Result<Created, OpError> {
        let p = self.provider(provider).await?;
        let mut opened = p.open(&self.desc.resource_type, self.terraform_params(params)).await.map_err(fail)?;
        from_terraform(&self.terraform.state, &mut opened.result);
        return Ok(Created {
            hold: Some(json!({
                "private": base64:: engine:: general_purpose:: STANDARD.encode(&opened.private),
            })),
            outputs: AValue::from(opened.result),
            provider_state: AValue::Null,
        });
    }

    fn ours(&self, mut rs: ResourceState) -> ResourceState {
        from_terraform(&self.terraform.state, &mut rs.state);
        return rs;
    }

    fn params(inputs: &Json) -> Result<Map<String, Value>, OpError> {
        let Some(m) = inputs.as_object() else {
            return Err(OpError::Failed(format!("inputs must be an object, got {inputs}")));
        };

        fn nonfirst_to_null(v: &mut Value) {
            if matches!(serde_json::from_value::<Ephemeral<Value>>(v.clone()), Ok(Ephemeral::Nonfirst)) {
                *v = Value::Null;
                return;
            }
            match v {
                Value::Object(m) => m.values_mut().for_each(nonfirst_to_null),
                Value::Array(a) => a.iter_mut().for_each(nonfirst_to_null),
                _ => { },
            }
        }

        let mut params = m.clone();
        params.values_mut().for_each(nonfirst_to_null);
        params.retain(|_, v| !v.is_null());
        return Ok(params);
    }

    fn planned(&self, mut plan: exterra::Plan) -> AValue {
        from_terraform(&self.terraform.state, &mut plan.state);
        let mut out = AValue::from(plan.state);
        for path in &plan.unknown {
            let path = &terraform_path(&self.terraform.state, path, Toward::Adastra);

            fn set(v: &mut AValue, path: &[String]) {
                let Some((step, rest)) = path.split_first() else {
                    *v = AValue::Unknown;
                    return;
                };
                match v {
                    AValue::Object(m) => set(m.entry(step.clone()).or_insert(AValue::Null), rest),
                    AValue::Array(items) => {
                        if let Some(item) = step.parse::<usize>().ok().and_then(|i| items.get_mut(i)) {
                            set(item, rest);
                        }
                    },
                    _ => { },
                }
            }

            set(&mut out, path);
        }
        return out;
    }

    async fn provider(&self, config: &Value) -> Result<Arc<Provider>, OpError> {
        let mut config = config.clone();
        to_terraform(&self.terraform.provider, &mut config);
        return self.host.provider(&self.binary, &config).await.map_err(fail);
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
        let rs = p.create(&self.desc.resource_type, self.terraform_params(params)).await.map_err(fail)?;
        return Ok(self.ours(rs));
    }

    fn resource_state(&self, view: &InstanceView) -> Result<ResourceState, OpError> {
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
        let mut state = view.outputs.clone();
        to_terraform(&self.terraform.state, &mut state);
        return Ok(ResourceState {
            state: state,
            schema_version: schema_version,
            private: private,
        });
    }

    fn terraform_params(&self, params: Map<String, Value>) -> Params {
        let mut v = Value::Object(params);
        to_terraform(&self.terraform.params, &mut v);
        let Value::Object(params) = v else {
            unreachable!("conversion keeps an object an object");
        };
        return Params(params);
    }
}

impl ResourceType for ExterraType {
    async fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        return self.logged(async {
            let params = Self::params(inputs)?;
            let Some(provider) = Self::provider_config(ctx)? else {
                return Err(OpError::Failed("the provider configuration is not resolved".into()));
            };
            if self.is_data_source() {
                return Ok(Self::created(self.read_data(&provider, params).await?));
            }
            if self.desc.is_ephemeral() {
                return self.open(&provider, params).await;
            }
            let p = self.provider(&provider).await?;
            return self.applied(p.create(&self.desc.resource_type, self.terraform_params(params)).await);
        }).await;
    }

    async fn delete(&self, ctx: &OpContext, instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
        return self.logged(async {
            if self.is_data_source() || self.desc.is_ephemeral() {
                return Ok(());
            }
            let Some(provider) = Self::provider_config(ctx)? else {
                return Ok(());
            };
            let rs = self.resource_state(instance)?;
            let p = self.provider(&provider).await?;
            return p.delete(&self.desc.resource_type, rs).await.map_err(fail);
        }).await;
    }

    async fn import(&self, ctx: &OpContext, id: &Json) -> Result<Observed, OpError> {
        return self.logged(async {
            if self.is_data_source() {
                return Err(OpError::Unsupported("data sources are read, not imported".into()));
            }
            if self.desc.is_ephemeral() {
                return Err(OpError::Unsupported("ephemeral resources are opened, not imported".into()));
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
            let rs = self.ours(rs);
            let inputs = self.inputs_from_state(&rs.state, m.get("shape").and_then(Value::as_object));
            return Ok(Observed {
                inputs: inputs,
                provider_state: Self::provider_state(&rs),
                outputs: rs.state,
            });
        }).await;
    }

    async fn plan(&self, ctx: &OpContext, prior: Option<&Prior>, inputs: &AValue) -> Result<Created, OpError> {
        return self.logged(async {
            if self.desc.is_ephemeral() {
                return Ok(Created {
                    hold: None,
                    outputs: AValue::Unknown,
                    provider_state: AValue::Null,
                });
            }

            fn walk(v: &AValue, path: &mut Vec<String>, markers: &mut Vec<(Vec<String>, AValue)>) -> Value {
                return match v {
                    AValue::Unknown | AValue::Redacted(_) => {
                        markers.push((path.clone(), v.clone()));
                        Value::Null
                    },
                    AValue::Ephemeral(_) => Value::Null,
                    AValue::Array(items) => Value::Array(items.iter().enumerate().map(|(i, item)| {
                        path.push(i.to_string());
                        let out = walk(item, path, markers);
                        path.pop();
                        return out;
                    }).collect()),
                    AValue::Object(m) => Value::Object(m.iter().map(|(k, item)| {
                        path.push(k.clone());
                        let out = walk(item, path, markers);
                        path.pop();
                        return (k.clone(), out);
                    }).collect()),
                    known => known.to_json().unwrap_or(Value::Null),
                };
            }

            let mut markers = Vec::new();
            let json = walk(inputs, &mut Vec::new(), &mut markers);
            let Value::Object(mut params) = json else {
                return Err(OpError::Failed(format!("inputs must be an object, got {json}")));
            };
            let unknown: Vec<Vec<String>> =
                markers
                    .iter()
                    .map(|(path, _)| terraform_path(&self.terraform.params, path, Toward::Terraform))
                    .collect();
            params.retain(|k, v| !v.is_null() || unknown.iter().any(|u| u.first() == Some(k)));
            let prior_state = prior.map(|p| p.provider_state.clone()).unwrap_or(AValue::Null);
            let redacted =
                markers.iter().any(|(_, m)| m.redacted().is_some()) ||
                    ctx.provider_config.leaves().iter().any(|(_, v)| v.redacted().is_some()) ||
                    prior.is_some_and(|p| {
                        return [&p.inputs, &p.outputs, &p.provider_state]
                            .into_iter()
                            .any(
                                |v| v.redacted().is_some() ||
                                    v.leaves().iter().any(|(_, l)| l.redacted().is_some()),
                            );
                    });
            let provider = if redacted {
                None
            } else {
                Self::provider_config(ctx)?
            };
            if let Some(prior) = prior.filter(|_| !self.is_data_source()) && unknown.is_empty() &&
                prior.inputs.to_json().is_some_and(|i| Self::params(&i).ok() == Some(params.clone())) {
                return Ok(Created {
                    hold: None,
                    outputs: prior.outputs.clone(),
                    provider_state: prior_state,
                });
            }
            let Some(provider) = provider else {
                let mut out = std::collections::BTreeMap::new();
                for name in &self.outputs {
                    let v = match inputs.as_object().and_then(|m| m.get(name)) {
                        Some(v) if !v.is_null() => v.clone(),
                        _ if self.computed.contains(name) => AValue::Unknown,
                        _ => AValue::Null,
                    };
                    out.insert(name.clone(), v);
                }
                return Ok(Created {
                    hold: None,
                    outputs: AValue::Object(out),
                    provider_state: prior_state,
                });
            };
            let p = self.provider(&provider).await?;
            let Some(prior) = prior.filter(|_| !self.is_data_source()) else {
                let plan =
                    p
                        .plan_create(&self.desc.resource_type, self.terraform_params(params), &unknown)
                        .await
                        .map_err(fail)?;
                return Ok(Created {
                    hold: None,
                    outputs: self.planned(plan),
                    provider_state: prior_state,
                });
            };
            let Some(view) = prior.view() else {
                return Err(OpError::Failed("the prior instance holds unknown values".into()));
            };
            let rs = self.resource_state(&view)?;
            let plan =
                p
                    .plan_modify(&self.desc.resource_type, rs, self.terraform_params(params), &unknown)
                    .await
                    .map_err(fail)?;
            if !plan.requires_replace.is_empty() {
                let shown: Vec<String> =
                    plan
                        .requires_replace
                        .iter()
                        .map(|p| terraform_path(&self.terraform.params, p, Toward::Adastra).join("/"))
                        .collect();
                return Err(
                    OpError::RequiresReplace(format!("provider requires replacement for {}", shown.join(", "))),
                );
            }
            return Ok(Created {
                hold: None,
                outputs: self.planned(plan),
                provider_state: prior_state,
            });
        }).await;
    }

    async fn refresh(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Option<Observed>, OpError> {
        return self.logged(async {
            if self.desc.is_ephemeral() {
                return Ok(Some(Observed {
                    inputs: instance.inputs.clone(),
                    outputs: instance.outputs.clone(),
                    provider_state: instance.provider_state.clone(),
                }));
            }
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
            let rs = self.resource_state(instance)?;
            let p = self.provider(&provider).await?;
            let refreshed = p.refresh(&self.desc.resource_type, rs).await.map_err(fail)?;
            if refreshed.state.is_null() {
                return Ok(None);
            }
            let mut rs = self.ours(refreshed.clone());

            fn keep_prior_empties(prior: &Value, new: &mut Value) {
                let empty = |v: &Value| match v {
                    Value::Array(a) => a.is_empty(),
                    Value::Object(m) => m.is_empty(),
                    _ => false,
                };
                if (prior.is_null() && empty(new)) || (empty(prior) && new.is_null()) {
                    *new = prior.clone();
                    return;
                }
                match (prior, new) {
                    (Value::Object(p), Value::Object(n)) => {
                        for (k, v) in n.iter_mut() {
                            if let Some(pv) = p.get(k) {
                                keep_prior_empties(pv, v);
                            }
                        }
                    },
                    (Value::Array(p), Value::Array(n)) if p.len() == n.len() => {
                        p.iter().zip(n.iter_mut()).for_each(|(pv, v)| keep_prior_empties(pv, v));
                    },
                    _ => { },
                }
            }

            keep_prior_empties(&instance.outputs, &mut rs.state);
            let mut inputs = self.inputs_from_state(&rs.state, Some(&params));
            if inputs != instance.inputs {
                let plan =
                    p
                        .plan_modify(&self.desc.resource_type, refreshed, self.terraform_params(params), &[])
                        .await
                        .map_err(fail)?;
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

    async fn release(&self, ctx: &OpContext, hold: &Json) -> Result<(), OpError> {
        return self.logged(async {
            let Some(provider) = Self::provider_config(ctx)? else {
                return Err(OpError::Failed("closing needs a resolved provider configuration".into()));
            };
            let private =
                base64::engine::general_purpose::STANDARD
                    .decode(hold["private"].as_str().unwrap_or_default())
                    .map_err(|e| OpError::Failed(format!("held private bytes are invalid: {e}")))?;
            let p = self.provider(&provider).await?;
            return p.close(&self.desc.resource_type, private).await.map_err(fail);
        }).await;
    }

    fn schema(&self) -> Schema {
        return self.schema.clone();
    }

    async fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        return self.logged(async {
            let params = Self::params(inputs)?;
            let Some(provider) = Self::provider_config(ctx)? else {
                return Err(OpError::Failed("the provider configuration is not resolved".into()));
            };
            if self.is_data_source() {
                return Ok(Self::created(self.read_data(&provider, params).await?));
            }
            if self.desc.is_ephemeral() {
                return self.open(&provider, params).await;
            }
            if params == Self::params(&instance.inputs)? {
                return Ok(Created {
                    hold: None,
                    outputs: AValue::from(instance.outputs.clone()),
                    provider_state: AValue::from(instance.provider_state.clone()),
                });
            }
            let rs = self.resource_state(instance)?;
            let p = self.provider(&provider).await?;
            return self.applied(p.modify(&self.desc.resource_type, rs, self.terraform_params(params)).await);
        }).await;
    }
}

fn fail(e: anyhow::Error) -> OpError {
    return OpError::Failed(format!("{e:#}"));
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

    pub(crate) async fn list(&self, binary: &Path) -> Result<Vec<String>, anyhow::Error> {
        let p = self.provider(binary, &json!({ })).await?;
        let mut out = p.list_resource_types();
        out.extend(p.list_datasource_types().into_iter().map(|t| format!("{}{t}", crate::schema::DATA_PREFIX)));
        out.extend(p.list_ephemeral_types().into_iter().map(|t| format!("{}{t}", crate::schema::EPHEMERAL_PREFIX)));
        return Ok(out);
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
