use {
    crate::{
        error::{
            ApplyError,
            Op,
            OutputMissingError,
        },
        node::{
            ChangePolicy,
            NodeDef,
            NodeId,
        },
        resource::{
            InstanceView,
            Kind,
            Prior,
        },
        sanitize::salted_hash,
        state::{
            Expanded,
            Instance,
            InstanceRef,
        },
        value::{
            Expr,
            Path,
            Reference,
            Seg,
            Target,
            Value,
        },
    },
    std::collections::BTreeMap,
    super::{
        Change,
        diff::Partial,
        engine::{
            Engine,
            EngineFuture,
            Fresh,
            Plan,
        },
    },
};

impl Engine<'_> {
    pub(super) fn blank_ephemeral(&self, def: &NodeDef, mut inputs: Value) -> Value {
        for (p, _) in self.ephemeral_refs(def) {
            inputs.set(&p, Value::Null);
        }
        for p in self.ephemeral_input_paths(def, &inputs) {
            inputs.set(&p, Value::Null);
        }
        return inputs;
    }

    pub(super) fn classify(&self, def: &NodeDef, changed: &[Change]) -> Result<Option<ChangePolicy>, ApplyError> {
        let schema = self.schema_for(&def.type_id);
        let mut out = None;
        for c in changed {
            let p = schema.input_policy(&def.id, &c.path, &def.overrides)?;
            if p != ChangePolicy::Inert {
                out = out.max(Some(p));
            }
        }
        return Ok(out);
    }

    pub(super) fn ephemeral_input_paths(&self, def: &NodeDef, inputs: &Value) -> Vec<Path> {
        let mut out: Vec<Path> = Vec::new();
        for (pattern, attrs) in &self.schema_for(&def.type_id).inputs {
            if !attrs.ephemeral {
                continue;
            }
            for (leaf, _) in inputs.leaves() {
                if !pattern.covers(&leaf) {
                    continue;
                }
                let p = Path(leaf.0[..pattern.len()].to_vec());
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
        return out;
    }

    pub(super) fn ephemeral_refs(&self, def: &NodeDef) -> Vec<(Path, Reference)> {
        return def
            .inputs
            .refs()
            .into_iter()
            .filter(|(_, r)| self.target_ephemeral(&r.node, &r.target))
            .map(|(p, r)| (p, r.clone()))
            .collect();
    }

    pub(super) fn expansion_of(&self, n: &NodeId) -> Option<&Expanded> {
        if let Some(x) = self.work.get(n).and_then(|w| w.expansion.as_ref()) {
            return Some(x);
        }
        return self.state.current(n).and_then(|c| c.expansion.as_ref());
    }

    pub(super) fn instance_refs(&self, def: &NodeDef, expansion: Option<&Expanded>) -> Vec<InstanceRef> {
        let mut out: Vec<InstanceRef> = Vec::new();
        let mut push = |h: InstanceRef| {
            if !out.contains(&h) {
                out.push(h);
            }
        };
        for (_, r) in def.inputs.refs() {
            push(InstanceRef {
                node: r.node.clone(),
                instance: self.state.current(&r.node).map(|c| c.id),
                strong: !r.weak,
            });
        }
        for (_, r) in def.provider_config.refs() {
            push(InstanceRef {
                node: r.node.clone(),
                instance: self.state.current(&r.node).map(|c| c.id),
                strong: !r.weak,
            });
        }
        for (_, r) in def.delete_params.refs() {
            let instance = if r.weak {
                None
            } else {
                self.state.current(&r.node).map(|c| c.id)
            };
            push(InstanceRef {
                node: r.node.clone(),
                instance: instance,
                strong: !r.weak,
            });
        }
        if let Some(x) = expansion {
            for root in &x.roots {
                push(InstanceRef {
                    node: root.clone(),
                    instance: self.state.current(root).map(|c| c.id),
                    strong: true,
                });
            }
            for (_, r) in x.outputs.refs() {
                push(InstanceRef {
                    node: r.node.clone(),
                    instance: self.state.current(&r.node).map(|c| c.id),
                    strong: !r.weak,
                });
            }
        }
        return out;
    }

    pub(super) fn instance_view<'s>(&'s mut self, inst: &'s Instance) -> EngineFuture<'s, Option<InstanceView>> {
        return Box::pin(async move {
            return match self.prior(inst, None).await?.view() {
                Some(view) => Ok(Some(view)),
                None if self.dry() => Ok(None),
                None => Err(ApplyError::Corrupt(format!("{}{} holds unresolved values", inst.def.id, inst.id))),
            };
        });
    }

    pub(super) fn is_expander(&self, n: &NodeId) -> bool {
        let Some(w) = self.work.get(n) else {
            return false;
        };
        return matches!(self.registry.kind(&w.def.type_id), Ok(Kind::Expander(_)));
    }

    pub(super) fn node_has_ephemeral(&self, node: &NodeId) -> bool {
        if let Some(x) = self.expansion_of(node) {
            return x.outputs.refs().iter().any(|(_, r)| self.target_ephemeral(&r.node, &r.target));
        }
        return self.work.get(node).is_some_and(|w| self.schema_for(&w.def.type_id).has_ephemeral_outputs());
    }

    pub(super) fn partial(
        &self,
        expr: &Expr,
        prefix: &mut Path,
        pre: &BTreeMap<Path, Option<Value>>,
    ) -> Result<Partial, ApplyError> {
        return Ok(match expr {
            Expr::Lit(v) => Partial::Known(v.clone()),
            Expr::List(items) => Partial::List(items.iter().enumerate().map(|(i, e)| {
                prefix.0.push(Seg::Index(i));
                let p = self.partial(e, prefix, pre);
                prefix.0.pop();
                return p;
            }).collect::<Result<_, _>>()?),
            Expr::Map(m) => Partial::Map(m.iter().map(|(k, e)| {
                prefix.0.push(Seg::Key(k.clone()));
                let p = self.partial(e, prefix, pre);
                prefix.0.pop();
                return p.map(|p| (k.clone(), p));
            }).collect::<Result<_, _>>()?),
            Expr::Ref(r) => {
                match pre.get(prefix) {
                    Some(Some(v)) => return Ok(Partial::Known(v.clone())),
                    Some(None) => return Ok(Partial::Unknown),
                    None => { },
                }
                let Some(w) = self.work.get(&r.node) else {
                    return Ok(Partial::Unknown);
                };
                if self.target_ephemeral(&r.node, &r.target) {
                    return Ok(match w.plan {
                        Some(Plan::Fresh(Fresh { dirty: false })) if !w.acted => Partial::Skip,
                        _ => Partial::Unknown,
                    });
                }
                let settled = || -> Result<Partial, ApplyError> {
                    let Some(c) = self.state.current(&r.node) else {
                        return Ok(Partial::Unknown);
                    };
                    let path = match &r.target {
                        Target::Generation => return Ok(Partial::Known(Value::from(c.generation))),
                        Target::Output(p) => p,
                    };
                    return match c.outputs.marker_on_path(path) {
                        Some(m) if m.is_unknown() => Ok(Partial::Unknown),
                        Some(m) if c.outputs.at(path) == Some(m) => Ok(Partial::Known(m.clone())),
                        Some(_) => Ok(Partial::Unknown),
                        None => match c.outputs.at(path) {
                            Some(v) => Ok(Partial::Known(v.clone())),
                            None => Err(ApplyError::OutputMissing(OutputMissingError {
                                node: r.node.clone(),
                                path: path.clone(),
                            })),
                        },
                    };
                };
                match w.plan {
                    None => Partial::Unknown,
                    Some(Plan::Clean) => settled()?,
                    Some(Plan::Fresh(fresh)) => {
                        if w.acted {
                            settled()?
                        } else if fresh.dirty {
                            Partial::Unknown
                        } else {
                            Partial::Skip
                        }
                    },
                    Some(Plan::Update) | Some(Plan::Replace) | Some(Plan::Expand) => {
                        if w.acted {
                            settled()?
                        } else {
                            Partial::Unknown
                        }
                    },
                }
            },
        });
    }

    pub(super) fn prior<'s>(&'s mut self, inst: &'s Instance, fresh: Option<&'s Value>) -> EngineFuture<'s, Prior> {
        return Box::pin(async move {
            let mut inputs = inst.inputs.clone();
            for (p, r) in self.ephemeral_refs(&inst.def) {
                let v = self.resolve_live(&Expr::Ref(r)).await?;
                inputs.set(&p, v);
            }
            for p in self.ephemeral_input_paths(&inst.def, &inst.inputs) {
                if !inputs.at(&p).is_some_and(Value::is_marker) {
                    continue;
                }
                let expr = 'at: {
                    let mut cur = inst.def.inputs.clone();
                    for (i, seg) in p.0.iter().enumerate() {
                        cur = match (cur, seg) {
                            (Expr::Map(mut m), Seg::Key(k)) => match m.remove(k) {
                                Some(e) => e,
                                None => break 'at None,
                            },
                            (Expr::List(mut l), Seg::Index(j)) if *j < l.len() => l.swap_remove(*j),
                            (Expr::Lit(v), _) => break 'at v.at(&Path(p.0[i..].to_vec())).cloned().map(Expr::Lit),
                            (Expr::Ref(r), _) => {
                                let Target::Output(base) = r.target else {
                                    break 'at None;
                                };
                                let mut full = base;
                                full.0.extend(p.0[i..].iter().cloned());
                                break 'at Some(Expr::Ref(Reference {
                                    target: Target::Output(full),
                                    ..r
                                }));
                            },
                            _ => break 'at None,
                        };
                    }
                    Some(cur)
                };
                if let Some(expr) = expr {
                    let v = self.resolve_live(&expr).await?;
                    inputs.set(&p, v);
                }
            }
            let mut outputs = inst.outputs.clone();
            if let Some(fresh) = fresh {
                inputs = self.restore(inputs, fresh);
                outputs = self.restore(outputs, fresh);
            }
            return Ok(Prior {
                id: inst.id,
                inputs: inputs,
                outputs: outputs,
                provider_state: inst.provider_state.clone(),
            });
        });
    }

    pub(super) fn redact(&self, def: &NodeDef, inputs: &Value) -> Value {
        let mut out = inputs.clone();
        for (p, v) in inputs.leaves() {
            if self.sensitive_at(def, &p) && !v.is_marker() {
                out.set(&p, Value::Redacted(None));
            }
        }
        return out;
    }

    pub(super) fn resolve_live<'s>(&'s mut self, expr: &'s Expr) -> EngineFuture<'s, Value> {
        return Box::pin(async move {
            return Ok(match expr {
                Expr::Lit(v) => v.clone(),
                Expr::List(items) => {
                    let mut out = Vec::new();
                    for e in items {
                        out.push(self.resolve_live(e).await?);
                    }
                    Value::Array(out)
                },
                Expr::Map(m) => {
                    let mut out = BTreeMap::new();
                    for (k, e) in m {
                        out.insert(k.clone(), self.resolve_live(e).await?);
                    }
                    Value::Object(out)
                },
                Expr::Ref(r) => {
                    let t = &r.node;
                    let cur = self.state.current(t).cloned().ok_or_else(|| {
                        return ApplyError::Corrupt(format!("{t} has no current instance to read"));
                    })?;
                    let path = match &r.target {
                        Target::Generation => return Ok(Value::from(cur.generation)),
                        Target::Output(p) => p,
                    };
                    let outs = match self.live.get(&cur.id) {
                        Some(v) => v.clone(),
                        None => {
                            let cur = &cur;
                            let v = 'live: {
                                if let Some(x) = &cur.expansion {
                                    if !self.node_has_ephemeral(t) {
                                        break 'live cur.outputs.clone();
                                    }
                                    break 'live self.resolve_live(&x.outputs).await?;
                                }
                                if !self.schema_for(&cur.def.type_id).has_ephemeral_outputs() {
                                    break 'live cur.outputs.clone();
                                }
                                let Some(view) = self.instance_view(cur).await? else {
                                    break 'live cur.outputs.clone();
                                };
                                let provider_config = self.resolve_live(&cur.def.provider_config).await?;
                                let ctx = self.ctx(t, provider_config);
                                let fetched =
                                    self
                                        .registry
                                        .get(&cur.def.type_id)?
                                        .fetch(&ctx, &view)
                                        .await
                                        .map_err(|e| self.op_err(t, Op::Fetch, e))?;
                                serde_json::from_value::<Value>(fetched).map_err(|e| {
                                    return ApplyError::Corrupt(format!("{t}: fetched outputs are malformed: {e}"));
                                })?
                            };
                            self.live.insert(cur.id, v.clone());
                            v
                        },
                    };
                    if self.dry() && let Some(marker) = outs.marker_on_path(path) {
                        return Ok(if marker.redacted() == Some(None) {
                            Value::Redacted(None)
                        } else {
                            Value::Unknown
                        });
                    }
                    match outs.at(path).cloned() {
                        Some(v) => v,
                        None if self.dry() => Value::Unknown,
                        None => {
                            return Err(ApplyError::OutputMissing(OutputMissingError {
                                node: r.node.clone(),
                                path: path.clone(),
                            }));
                        },
                    }
                },
            });
        });
    }

    fn restore(&self, mut stored: Value, fresh: &Value) -> Value {
        for (p, v) in stored.leaves() {
            let Some(candidate) = fresh.at(&p).filter(|c| !c.is_marker()) else {
                continue;
            };
            let proven = match (v.redacted(), v.ephemeral()) {
                (Some(h), _) => self.redaction.as_ref().is_some_and(|r| Some(&r.hash(candidate)) == h),
                (_, Some(h)) => salted_hash(&self.salt, candidate) == *h,
                _ => false,
            };
            if proven {
                stored.set(&p, candidate.clone());
            }
        }
        return stored;
    }

    pub(super) fn sensitive_at(&self, def: &NodeDef, p: &Path) -> bool {
        if self.schema_for(&def.type_id).input_sensitive(p, &def.overrides) {
            return true;
        }
        return def.inputs.refs().iter().any(|(rp, r)| {
            return (p.starts_with(rp) || rp.starts_with(p)) && self.work.get(&r.node).is_some_and(|w| {
                return self.schema_for(&w.def.type_id).target_sensitive(&r.target);
            });
        });
    }

    pub(super) fn strip_ephemeral_inputs(&self, def: &NodeDef, mut inputs: Value) -> Value {
        let schema_paths = self.ephemeral_input_paths(def, &inputs);
        for p in self.ephemeral_refs(def).into_iter().map(|(p, _)| p).chain(schema_paths) {
            let marker = match inputs.at(&p) {
                Some(v) if v.is_marker() => v.clone(),
                Some(v) => Value::Ephemeral(salted_hash(&self.salt, v)),
                None => Value::Ephemeral(salted_hash(&self.salt, &Value::Null)),
            };
            inputs.set(&p, marker);
        }
        return inputs;
    }

    pub(super) fn target_ephemeral(&self, node: &NodeId, target: &Target) -> bool {
        let Some(w) = self.work.get(node) else {
            return false;
        };
        if let Some(x) = self.expansion_of(node) {
            let Target::Output(path) = target else {
                return false;
            };
            let expr = &x.outputs;
            let mut cur = expr;
            for (i, seg) in path.0.iter().enumerate() {
                match (cur, seg) {
                    (Expr::Ref(r), _) => {
                        let Target::Output(p) = &r.target else {
                            return false;
                        };
                        let mut full = p.clone();
                        full.0.extend(path.0[i..].iter().cloned());
                        return self.target_ephemeral(&r.node, &Target::Output(full));
                    },
                    (Expr::Map(m), Seg::Key(k)) => match m.get(k) {
                        Some(e) => cur = e,
                        None => return false,
                    },
                    (Expr::List(items), Seg::Index(ix)) => match items.get(*ix) {
                        Some(e) => cur = e,
                        None => return false,
                    },
                    _ => return false,
                }
            }
            return cur.refs().iter().any(|(_, r)| self.target_ephemeral(&r.node, &r.target));
        }
        return self.schema_for(&w.def.type_id).target_ephemeral(target);
    }
}
