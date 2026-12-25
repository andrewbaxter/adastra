use {
    crate::{
        error::{
            ApplyError,
            VersionError,
        },
        node::{
            EventRef,
            NodeDef,
            NodeId,
        },
        value::{
            Expr,
            Json,
            Value,
        },
    },
    serde::{
        Deserialize,
        Serialize,
    },
    std::{
        collections::{
            BTreeMap,
            BTreeSet,
        },
        fmt,
    },
};

pub const STATE_VERSION: u32 = 6;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expanded {
    pub outputs: Expr,
    pub roots: Vec<NodeId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    pub created_at: u64,
    pub def: NodeDef,
    #[serde(deserialize_with = "crate::value::present")]
    pub expansion: Option<Expanded>,
    pub generation: u64,
    pub id: InstanceId,
    pub inputs: Value,
    pub outputs: Value,
    pub partial: bool,
    pub provider_state: Value,
    pub refs: Vec<InstanceRef>,
}

impl Instance {
    pub fn ref_nodes(&self) -> BTreeSet<NodeId> {
        let mut out = self.def.inputs.ref_nodes();
        out.extend(self.def.delete_params.ref_nodes());
        out.extend(self.def.provider_config.ref_nodes());
        if let Some(x) = &self.expansion {
            out.extend(x.outputs.ref_nodes());
            out.extend(x.roots.iter().cloned());
        }
        return out;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InstanceId(pub u64);

impl fmt::Display for InstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceRef {
    #[serde(deserialize_with = "crate::value::present")]
    pub instance: Option<InstanceId>,
    pub node: NodeId,
    pub strong: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeState {
    #[serde(deserialize_with = "crate::value::present")]
    pub current: Option<Instance>,
    pub def: NodeDef,
    #[serde(deserialize_with = "crate::value::present")]
    pub last_inputs: Option<Value>,
    pub previous: Vec<Instance>,
}

impl NodeState {
    pub fn depose(&mut self) -> Option<InstanceId> {
        let cur = self.current.take()?;
        let id = cur.id;
        self.previous.push(cur);
        return Some(id);
    }

    pub fn has_instances(&self) -> bool {
        return self.current.is_some() || !self.previous.is_empty();
    }

    pub fn instance(&self, id: InstanceId) -> Option<&Instance> {
        return self.instances().find(|i| i.id == id);
    }

    pub fn instance_mut(&mut self, id: InstanceId) -> Option<&mut Instance> {
        return self.current.iter_mut().chain(self.previous.iter_mut()).find(|i| i.id == id);
    }

    pub fn instances(&self) -> impl Iterator<Item = &Instance> {
        return self.current.iter().chain(self.previous.iter());
    }

    pub fn new(def: NodeDef) -> NodeState {
        return NodeState {
            def: def,
            last_inputs: None,
            current: None,
            previous: Vec::new(),
        };
    }

    pub fn ref_nodes(&self) -> BTreeSet<NodeId> {
        let mut out = self.def.inputs.ref_nodes();
        out.extend(self.def.delete_params.ref_nodes());
        out.extend(self.def.provider_config.ref_nodes());
        for i in self.instances() {
            out.extend(i.ref_nodes());
        }
        return out;
    }

    pub fn take_instance(&mut self, id: InstanceId) -> Option<Instance> {
        if self.current.as_ref().is_some_and(|c| c.id == id) {
            return self.current.take();
        }
        let pos = self.previous.iter().position(|i| i.id == id)?;
        return Some(self.previous.remove(pos));
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Redaction {
    pub salt: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub next_instance: u64,
    pub nodes: BTreeMap<NodeId, NodeState>,
    #[serde(deserialize_with = "crate::value::present")]
    pub redaction: Option<Redaction>,
    #[serde(deserialize_with = "crate::value::present")]
    pub salt: Option<String>,
    pub version: u32,
}

impl State {
    pub fn alloc(&mut self) -> InstanceId {
        self.next_instance += 1;
        return InstanceId(self.next_instance);
    }

    pub fn current(&self, id: &NodeId) -> Option<&Instance> {
        return self.nodes.get(id).and_then(|n| n.current.as_ref());
    }

    pub fn export_nodes(&mut self, nodes: &[NodeId]) -> Result<State, ApplyError> {
        let mut out = State {
            next_instance: self.next_instance,
            salt: self.salt.clone(),
            ..State::new()
        };
        for id in nodes {
            let Some(ns) = self.nodes.remove(id) else {
                return Err(ApplyError::Invalid(format!("cannot export {id}: not in state")));
            };
            out.nodes.insert(id.clone(), ns);
        }
        let mut stack: Vec<NodeId> = out.nodes.keys().cloned().collect();
        while let Some(id) = stack.pop() {
            let Some(ns) = out.nodes.get(&id) else {
                continue;
            };
            let mut targets = ns.ref_nodes();
            for d in std::iter::once(&ns.def).chain(ns.instances().map(|i| &i.def)) {
                targets.extend(d.edges.iter().map(|e| e.before.node().clone()));
            }
            for t in targets {
                if out.nodes.contains_key(&t) {
                    continue;
                }
                if let Some(src) = self.nodes.get(&t) {
                    out.nodes.insert(t.clone(), NodeState::new(src.def.clone()));
                    stack.push(t);
                }
            }
        }
        return Ok(out);
    }

    pub fn forget_instances(&mut self, node: &NodeId) -> Result<Vec<Instance>, ApplyError> {
        let Some(ns) = self.nodes.get_mut(node) else {
            return Err(ApplyError::Invalid(format!("cannot forget {node}: not in state")));
        };
        let mut out: Vec<Instance> = ns.current.take().into_iter().collect();
        out.append(&mut ns.previous);
        ns.last_inputs = None;
        return Ok(out);
    }

    pub fn from_json(mut v: Json) -> Result<State, ApplyError> {
        let version = match v.get("version").and_then(Json::as_u64) {
            Some(n) => n as u32,
            None => return Err(ApplyError::Corrupt("state has no integer version".into())),
        };
        if !(4 ..= STATE_VERSION).contains(&version) {
            return Err(ApplyError::Version(VersionError {
                found: version,
                supported: STATE_VERSION,
            }));
        }
        if version < 6 {
            fn rename_markers(v: &mut Json) {
                match v {
                    Json::Object(m) => {
                        if m.len() == 1 && let Some(h) = m.remove("$expired") {
                            m.insert("$ephemeral".to_string(), h);
                        }
                        m.values_mut().for_each(rename_markers);
                    },
                    Json::Array(items) => items.iter_mut().for_each(rename_markers),
                    _ => { },
                }
            }

            rename_markers(&mut v);
            let now =
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
            let nodes = v.get_mut("nodes").and_then(Json::as_object_mut).into_iter().flat_map(|m| m.values_mut());
            for ns in nodes.filter_map(Json::as_object_mut) {
                let mut defs: Vec<&mut Json> = Vec::new();
                for (k, entry) in ns.iter_mut() {
                    let instances: Vec<&mut Json> = match (k.as_str(), entry) {
                        ("def", def) => {
                            defs.push(def);
                            continue;
                        },
                        ("current", inst @ Json::Object(_)) => vec![inst],
                        ("previous", Json::Array(items)) => items.iter_mut().collect(),
                        _ => continue,
                    };
                    for inst in instances.into_iter().filter_map(Json::as_object_mut) {
                        inst.insert("created_at".to_string(), Json::from(now));
                        if let Some(def) = inst.get_mut("def") {
                            defs.push(def);
                        }
                    }
                }
                for def in defs.into_iter().filter_map(Json::as_object_mut) {
                    def.insert("expire_after".to_string(), Json::Null);
                }
            }
        }
        let mut state: State = serde_json::from_value(v).map_err(|e| ApplyError::Corrupt(e.to_string()))?;
        if version == 4 {
            let retype = |def: &mut NodeDef| {
                if def.type_id.to_string() == "adastra:env" {
                    let Expr::Map(m) = &def.inputs else {
                        return Err(ApplyError::Corrupt(format!("{}: an env node has no inputs map", def.id)));
                    };
                    let Some(Expr::Lit(Value::String(name))) = m.get("name") else {
                        return Err(ApplyError::Corrupt(format!("{}: an env node has no variable name", def.id)));
                    };
                    def.type_id = crate::env::type_id(name);
                }
                return Ok(());
            };
            for ns in state.nodes.values_mut() {
                retype(&mut ns.def)?;
                for inst in ns.current.iter_mut().chain(ns.previous.iter_mut()) {
                    retype(&mut inst.def)?;
                }
            }
        }
        state.version = STATE_VERSION;
        return Ok(state);
    }

    pub fn instances(&self) -> impl Iterator<Item = (&NodeId, &Instance)> {
        return self.nodes.iter().flat_map(|(id, n)| n.instances().map(move |i| (id, i)));
    }

    pub fn is_sanitized(&self) -> bool {
        return self.redaction.is_some();
    }

    pub fn merge(&mut self, other: State) -> Result<(), ApplyError> {
        if other.redaction.is_some() || self.redaction.is_some() {
            return Err(ApplyError::Sanitized);
        }
        let offset = self.next_instance;
        let mut incoming = BTreeMap::new();
        for (id, mut ns) in other.nodes {
            if let Some(existing) = self.nodes.get(&id) {
                if ns.has_instances() {
                    return Err(ApplyError::Invalid(format!("cannot merge {id}: both states have instances")));
                }
                if existing.def != ns.def {
                    return Err(ApplyError::Invalid(format!("cannot merge {id}: the states define it differently")));
                }
                continue;
            }
            for inst in ns.current.iter_mut().chain(ns.previous.iter_mut()) {
                inst.id = InstanceId(inst.id.0 + offset);
                for r in &mut inst.refs {
                    if let Some(i) = r.instance {
                        r.instance = Some(InstanceId(i.0 + offset));
                    }
                }
            }
            incoming.insert(id, ns);
        }
        self.next_instance += other.next_instance;
        self.nodes.extend(incoming);
        return Ok(());
    }

    pub fn new() -> State {
        return State {
            version: STATE_VERSION,
            ..State::default()
        };
    }

    pub fn node(&self, id: &NodeId) -> Option<&NodeState> {
        return self.nodes.get(id);
    }

    pub fn rename(&mut self, old: &NodeId, new: &NodeId) -> Result<(), ApplyError> {
        if old == new {
            return Ok(());
        }
        if self.nodes.contains_key(new) {
            return Err(ApplyError::Invalid(format!("cannot rename {old} to {new}: {new} exists in state")));
        }
        let Some(mut ns) = self.nodes.remove(old) else {
            return Err(ApplyError::Invalid(format!("cannot rename {old}: not in state")));
        };
        ns.def.id = new.clone();
        for inst in ns.current.iter_mut().chain(ns.previous.iter_mut()) {
            inst.def.id = new.clone();
        }
        self.nodes.insert(new.clone(), ns);
        for ns in self.nodes.values_mut() {
            fn rename_in_expr(e: &mut Expr, old: &NodeId, new: &NodeId) {
                match e {
                    Expr::Lit(_) => { },
                    Expr::Ref(r) => {
                        if &r.node == old {
                            r.node = new.clone();
                        }
                    },
                    Expr::List(items) => items.iter_mut().for_each(|i| rename_in_expr(i, old, new)),
                    Expr::Map(m) => m.values_mut().for_each(|i| rename_in_expr(i, old, new)),
                }
            }

            fn rename_in_def(d: &mut NodeDef, old: &NodeId, new: &NodeId) {
                rename_in_expr(&mut d.inputs, old, new);
                rename_in_expr(&mut d.delete_params, old, new);
                rename_in_expr(&mut d.provider_config, old, new);
                for e in &mut d.edges {
                    for ev in [&mut e.after, &mut e.before] {
                        let n = match ev {
                            EventRef::Node(n) | EventRef::Delete(n) | EventRef::PreviousDelete(n) => n,
                        };
                        if &*n == old {
                            *n = new.clone();
                        }
                    }
                }
            }

            rename_in_def(&mut ns.def, old, new);
            for inst in ns.current.iter_mut().chain(ns.previous.iter_mut()) {
                rename_in_def(&mut inst.def, old, new);
                for r in &mut inst.refs {
                    if &r.node == old {
                        r.node = new.clone();
                    }
                }
                if let Some(x) = &mut inst.expansion {
                    rename_in_expr(&mut x.outputs, old, new);
                    for r in &mut x.roots {
                        if &*r == old {
                            *r = new.clone();
                        }
                    }
                }
            }
        }
        return Ok(());
    }

    pub fn salt(&mut self) -> &str {
        if self.salt.is_none() {
            self.salt = Some(crate::sanitize::fresh_salt());
        }
        return self.salt.as_deref().unwrap();
    }

    pub fn strong_dependents(&self, node: &NodeId, instance: InstanceId) -> Vec<(NodeId, InstanceId)> {
        return self.instances().filter(|(_, i)| {
            return i.refs.iter().any(|r| r.strong && &r.node == node && r.instance == Some(instance));
        }).map(|(n, i)| (n.clone(), i.id)).collect();
    }

    pub fn to_json(&self) -> Json {
        return serde_json::to_value(self).expect("state serializes");
    }
}
