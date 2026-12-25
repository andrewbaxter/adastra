use {
    crate::{
        error::ApplyError,
        node::{
            FieldOverride,
            NodeDef,
            NodeId,
            TypeId,
        },
        resource::{
            Registry,
            Schema,
        },
        state::{
            Redaction,
            State,
        },
        value::{
            Expr,
            Hash,
            Path,
            Seg,
            Value,
        },
    },
    sha2::{
        Digest,
        Sha256,
    },
    std::collections::HashMap,
};

pub(crate) fn fresh_salt() -> String {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).expect("the operating system provides random bytes");
    return hex(&salt);
}

fn hex(bytes: &[u8]) -> String {
    return bytes.iter().map(|b| format!("{b:02x}")).collect();
}

pub(crate) fn salted_hash(salt: &str, v: &Value) -> Hash {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(b"\n");
    h.update(serde_json::to_string(v).expect("a value serializes").as_bytes());
    return Hash(hex(&h.finalize()));
}

pub fn sanitize(state: &State, registry: &Registry) -> Result<State, ApplyError> {
    if let Some(r) = &state.redaction {
        let mut out = state.clone();
        out.redaction = Some(r.clone());
        return Ok(out);
    }
    let redaction = Redaction { salt: fresh_salt() };
    let mut schemas: HashMap<TypeId, Schema> = HashMap::new();
    for ns in state.nodes.values() {
        for d in std::iter::once(&ns.def).chain(ns.instances().map(|i| &i.def)) {
            if !schemas.contains_key(&d.type_id) {
                schemas.insert(d.type_id.clone(), registry.schema(d)?);
            }
        }
    }
    let type_of = |node: &NodeId| -> Option<&Schema> {
        return state.nodes.get(node).map(|ns| &schemas[&ns.def.type_id]);
    };
    let mut out = state.clone();
    for (id, ns) in &mut out.nodes {
        fn redact_def(r: &Redaction, schemas: &HashMap<TypeId, Schema>, def: &mut NodeDef) {
            fn walk(r: &Redaction, schema: &Schema, def_overrides: &[FieldOverride], e: &mut Expr, path: &mut Path) {
                match e {
                    Expr::Lit(v) => {
                        if !v.is_null() && !v.is_marker() && schema.input_sensitive(path, def_overrides) {
                            *v = r.redact(v);
                        } else if let Value::Object(_) | Value::Array(_) = v {
                            let mut out = v.clone();
                            for (p, leaf) in v.leaves() {
                                let mut full = path.clone();
                                full.0.extend(p.0.iter().cloned());
                                if !leaf.is_null() && !leaf.is_marker() &&
                                    schema.input_sensitive(&full, def_overrides) {
                                    out.set(&p, r.redact(&leaf));
                                }
                            }
                            *v = out;
                        }
                    },
                    Expr::Ref(_) => { },
                    Expr::List(items) => {
                        for (i, item) in items.iter_mut().enumerate() {
                            path.0.push(Seg::Index(i));
                            walk(r, schema, def_overrides, item, path);
                            path.0.pop();
                        }
                    },
                    Expr::Map(m) => {
                        for (k, item) in m.iter_mut() {
                            path.0.push(Seg::Key(k.clone()));
                            walk(r, schema, def_overrides, item, path);
                            path.0.pop();
                        }
                    },
                }
            }

            let schema = &schemas[&def.type_id];
            let overrides = def.overrides.clone();
            walk(r, schema, &overrides, &mut def.inputs, &mut Path::root());
            let delete_schema = Schema::new();
            let delete_overrides = def.delete_overrides.clone();
            walk(r, &delete_schema, &delete_overrides, &mut def.delete_params, &mut Path::root());
            let provider_schema =
                schema.sensitive_provider_config.iter().fold(Schema::new(), |s, p| s.sensitive_input(p.clone()));
            let provider_overrides = def.provider_config_overrides.clone();
            walk(r, &provider_schema, &provider_overrides, &mut def.provider_config, &mut Path::root());
        }

        fn redact_inputs<
            'a,
        >(
            r: &Redaction,
            schemas: &HashMap<TypeId, Schema>,
            type_of: &dyn Fn(&NodeId) -> Option<&'a Schema>,
            def: &NodeDef,
            inputs: &Value,
        ) -> Value {
            let schema = &schemas[&def.type_id];
            let refs = def.inputs.refs();
            let mut out = inputs.clone();
            for (p, v) in inputs.leaves() {
                let mut sensitive = schema.input_sensitive(&p, &def.overrides);
                if !sensitive {
                    sensitive = refs.iter().any(|(rp, rf)| {
                        return (p.starts_with(rp) || rp.starts_with(&p)) &&
                            type_of(&rf.node).is_some_and(|s| s.target_sensitive(&rf.target));
                    });
                }
                if sensitive && !v.is_null() && v.ephemeral().is_none() && v.redacted().is_none() {
                    out.set(&p, r.redact(&v));
                }
            }
            return out;
        }

        let src = &state.nodes[id];
        if let Some(li) = &src.last_inputs {
            ns.last_inputs = Some(redact_inputs(&redaction, &schemas, &type_of, &src.def, li));
        }
        for inst in ns.current.iter_mut().chain(ns.previous.iter_mut()) {
            let schema = &schemas[&inst.def.type_id];
            inst.inputs = redact_inputs(&redaction, &schemas, &type_of, &inst.def, &inst.inputs);
            redact_def(&redaction, &schemas, &mut inst.def);
            let mut outputs = inst.outputs.clone();
            for (p, v) in inst.outputs.leaves() {
                if schema.output_sensitive(&p) && !v.is_marker() {
                    outputs.set(&p, redaction.redact(&v));
                }
            }
            inst.outputs = outputs;
            if !inst.provider_state.is_null() {
                inst.provider_state = redaction.redact(&inst.provider_state);
            }
        }
        redact_def(&redaction, &schemas, &mut ns.def);
    }
    out.redaction = Some(redaction);
    return Ok(out);
}

impl Redaction {
    pub(crate) fn hash(&self, v: &Value) -> Hash {
        return salted_hash(&self.salt, v);
    }

    pub(crate) fn redact(&self, v: &Value) -> Value {
        return Value::Redacted(Some(self.hash(v)));
    }
}
