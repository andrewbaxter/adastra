use std::collections::HashMap;
use std::hash::{
    BuildHasher,
    Hasher,
};
use sha2::{
    Digest,
    Sha256,
};
use crate::error::ApplyError;
use crate::node::NodeDef;
use crate::resource::{
    Registry,
    Schema,
};
use crate::state::{
    Redaction,
    State,
};
use crate::value::{
    Expr,
    Json,
    REDACTED_KEY,
    expired_hash,
    json_leaves,
    json_set,
};

pub fn fresh_salt() -> String {
    let mut salt = Vec::new();
    for i in 0u64 .. 2 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(i);
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
        salt.extend_from_slice(&h.finish().to_le_bytes());
    }
    return hex(&salt);
}

pub fn salted_hash(salt: &str, v: &Json) -> String {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(b"\n");
    h.update(serde_json::to_string(v).expect("json serializes").as_bytes());
    return hex(&h.finalize());
}

pub fn sanitize(state: &State, registry: &Registry) -> Result<State, ApplyError> {
    if let Some(r) = &state.redaction {
        let mut out = state.clone();
        out.redaction = Some(r.clone());
        return Ok(out);
    }
    let redaction = Redaction { salt: fresh_salt() };
    let mut schemas: HashMap<String, Schema> = HashMap::new();
    for ns in state.nodes.values() {
        for d in std::iter::once(&ns.def).chain(ns.instances().map(|i| &i.def)) {
            if !schemas.contains_key(&d.type_id) {
                schemas.insert(d.type_id.clone(), registry.get(&d.type_id)?.schema());
            }
        }
    }
    let type_of = |node: &crate::node::NodeId| -> Option<&Schema> {
        return state.nodes.get(node).map(|ns| &schemas[&ns.def.type_id]);
    };
    let mut out = state.clone();
    for (id, ns) in &mut out.nodes {
        let src = &state.nodes[id];
        if let Some(li) = &src.last_inputs {
            ns.last_inputs = Some(redact_inputs(&redaction, &schemas, &type_of, &src.def, li));
        }
        for inst in ns.current.iter_mut().chain(ns.previous.iter_mut()) {
            let schema = &schemas[&inst.def.type_id];
            inst.inputs = redact_inputs(&redaction, &schemas, &type_of, &inst.def, &inst.inputs);
            redact_def(&redaction, &schemas, &mut inst.def);
            let mut outputs = inst.outputs.clone();
            for (p, v) in json_leaves(&inst.outputs) {
                if schema.output_sensitive(&p) && !crate::value::is_marker(&v) {
                    json_set(&mut outputs, &p, redaction.redact(&v));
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

fn redact_def(r: &Redaction, schemas: &HashMap<String, Schema>, def: &mut NodeDef) {
    fn walk(
        r: &Redaction,
        schema: &Schema,
        def_overrides: &std::collections::BTreeMap<String, crate::node::FieldOverride>,
        e: &mut Expr,
        path: &mut Vec<String>,
    ) {
        match e {
            Expr::Lit(v) => {
                if !v.is_null() && schema.input_sensitive(path, def_overrides) {
                    *v = r.redact(v);
                } else if let Json::Object(_) | Json::Array(_) = v {
                    let mut out = v.clone();
                    for (p, leaf) in json_leaves(v) {
                        let mut full = path.clone();
                        full.extend(p.iter().cloned());
                        if !leaf.is_null() && schema.input_sensitive(&full, def_overrides) {
                            json_set(&mut out, &p, r.redact(&leaf));
                        }
                    }
                    *v = out;
                }
            },
            Expr::Ref(_) => { },
            Expr::List(items) => {
                for (i, item) in items.iter_mut().enumerate() {
                    path.push(i.to_string());
                    walk(r, schema, def_overrides, item, path);
                    path.pop();
                }
            },
            Expr::Map(m) => {
                for (k, item) in m.iter_mut() {
                    path.push(k.clone());
                    walk(r, schema, def_overrides, item, path);
                    path.pop();
                }
            },
        }
    }

    let schema = &schemas[&def.type_id];
    let overrides = def.overrides.clone();
    walk(r, schema, &overrides, &mut def.inputs, &mut Vec::new());
    let delete_schema = Schema {
        default_policy: schema.default_policy,
        inputs: Vec::new(),
        outputs: Vec::new(),
    };
    let delete_overrides = def.delete_overrides.clone();
    walk(r, &delete_schema, &delete_overrides, &mut def.delete_params, &mut Vec::new());
}

fn redact_inputs<
    'a,
>(
    r: &Redaction,
    schemas: &HashMap<String, Schema>,
    type_of: &dyn Fn(&crate::node::NodeId) -> Option<&'a Schema>,
    def: &NodeDef,
    inputs: &Json,
) -> Json {
    let schema = &schemas[&def.type_id];
    let refs = def.inputs.refs();
    let mut out = inputs.clone();
    for (p, v) in json_leaves(inputs) {
        let mut sensitive = schema.input_sensitive(&p, &def.overrides);
        if !sensitive {
            sensitive = refs.iter().any(|(rp, rf)| {
                return (p.starts_with(rp) || rp.starts_with(&p)) &&
                    type_of(&rf.node).is_some_and(|s| s.output_sensitive(&rf.path));
            });
        }
        if sensitive && !v.is_null() && expired_hash(&v).is_none() && crate::value::redacted_hash(&v).is_none() {
            json_set(&mut out, &p, r.redact(&v));
        }
    }
    return out;
}

impl Redaction {
    pub fn redact(&self, v: &Json) -> Json {
        serde_json::json!({
            REDACTED_KEY: self.hash(v)
        })
    }

    pub fn hash(&self, v: &Json) -> String {
        return salted_hash(&self.salt, v);
    }

    pub fn matches(&self, marker: &Json, v: &Json) -> bool {
        return crate::value::redacted_hash(marker).is_some_and(|h| h == self.hash(v));
    }
}

fn hex(bytes: &[u8]) -> String {
    return bytes.iter().map(|b| format!("{b:02x}")).collect();
}
