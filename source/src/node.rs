use {
    crate::value::{
        Expr,
        Field,
        PatSeg,
        Pattern,
        Value,
    },
    serde::{
        Deserialize,
        Serialize,
    },
    std::fmt,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangePolicy {
    Inert,
    Replace,
    Update,
}

impl Ord for ChangePolicy {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let strength = |p: &ChangePolicy| match p {
            ChangePolicy::Inert => 0,
            ChangePolicy::Update => 1,
            ChangePolicy::Replace => 2,
        };
        return strength(self).cmp(&strength(other));
    }
}

impl PartialOrd for ChangePolicy {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        return Some(self.cmp(other));
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    pub after: EventRef,
    pub before: EventRef,
}

impl Edge {
    pub fn new(after: EventRef, before: EventRef) -> Edge {
        return Edge {
            after: after,
            before: before,
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventRef {
    Delete(NodeId),
    Node(NodeId),
    PreviousDelete(NodeId),
}

impl EventRef {
    pub fn node(&self) -> &NodeId {
        return match self {
            EventRef::Node(n) | EventRef::Delete(n) | EventRef::PreviousDelete(n) => n,
        };
    }
}

impl fmt::Display for EventRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return match self {
            EventRef::Node(n) => write!(f, "{n}"),
            EventRef::Delete(n) => write!(f, "{n}.delete"),
            EventRef::PreviousDelete(n) => write!(f, "{n}.previous.delete"),
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldOverride {
    pub path: Pattern,
    #[serde(deserialize_with = "crate::value::present")]
    pub policy: Option<ChangePolicy>,
    #[serde(deserialize_with = "crate::value::present")]
    pub sensitive: Option<bool>,
}

impl FieldOverride {
    pub fn at(path: Pattern) -> FieldOverride {
        return FieldOverride {
            path: path,
            policy: None,
            sensitive: None,
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDef {
    pub delete_overrides: Vec<FieldOverride>,
    pub delete_params: Expr,
    pub descriptor: String,
    pub edges: Vec<Edge>,
    pub id: NodeId,
    pub inputs: Expr,
    pub overrides: Vec<FieldOverride>,
    pub type_id: TypeId,
}

impl NodeDef {
    pub fn after(mut self, before: EventRef) -> NodeDef {
        self.edges.push(Edge::new(EventRef::Node(self.id.clone()), before));
        return self;
    }

    pub fn create_before_delete(self) -> NodeDef {
        let id = self.id.clone();
        return self.previous_delete_after(EventRef::Node(id));
    }

    pub fn delete_after(mut self, before: EventRef) -> NodeDef {
        self.edges.push(Edge::new(EventRef::Delete(self.id.clone()), before));
        return self;
    }

    pub fn delete_before_create(self) -> NodeDef {
        let id = self.id.clone();
        return self.after(EventRef::PreviousDelete(id));
    }

    pub fn delete_params<T>(mut self, p: impl Into<Field<T>>) -> NodeDef {
        let p: Field<T> = p.into();
        self.delete_params = p.expr;
        self.delete_overrides = p.overrides;
        return self;
    }

    pub fn descriptor(mut self, d: &str) -> NodeDef {
        self.descriptor = d.to_string();
        return self;
    }

    pub fn input<T>(mut self, key: &str, value: impl Into<Field<T>>) -> NodeDef {
        let value: Field<T> = value.into();
        if let Expr::Lit(Value::Object(m)) = &self.inputs {
            self.inputs = Expr::Map(m.iter().map(|(k, v)| (k.clone(), Expr::Lit(v.clone()))).collect());
        } else if let Expr::Lit(Value::Null) = &self.inputs {
            self.inputs = Expr::default();
        }
        let Expr::Map(m) = &mut self.inputs else {
            panic!("{}: cannot set input {key} on inputs that are not a map: {:?}", self.id, self.inputs);
        };
        m.insert(key.to_string(), value.expr);
        for mut o in value.overrides {
            o.path.0.insert(0, PatSeg::Key(key.to_string()));
            self.overrides.push(o);
        }
        return self;
    }

    pub fn is_delete_before_create(&self) -> bool {
        return self.edges.iter().any(|e| {
            return e.after == EventRef::Node(self.id.clone()) &&
                e.before == EventRef::PreviousDelete(self.id.clone());
        });
    }

    pub fn new<T>(id: impl Into<NodeId>, type_id: impl Into<TypeId>, inputs: impl Into<Field<T>>) -> NodeDef {
        let inputs: Field<T> = inputs.into();
        return NodeDef {
            id: id.into(),
            descriptor: String::new(),
            type_id: type_id.into(),
            inputs: inputs.expr,
            delete_params: Expr::default(),
            overrides: inputs.overrides,
            delete_overrides: Vec::new(),
            edges: Vec::new(),
        };
    }

    pub fn policy(mut self, path: impl Into<Pattern>, policy: ChangePolicy) -> NodeDef {
        override_at(&mut self.overrides, path.into()).policy = Some(policy);
        return self;
    }

    pub fn previous_delete_after(mut self, before: EventRef) -> NodeDef {
        self.edges.push(Edge::new(EventRef::PreviousDelete(self.id.clone()), before));
        return self;
    }

    pub fn sensitive(mut self, path: impl Into<Pattern>) -> NodeDef {
        override_at(&mut self.overrides, path.into()).sensitive = Some(true);
        return self;
    }

    pub fn sensitive_delete_param(mut self, path: impl Into<Pattern>) -> NodeDef {
        override_at(&mut self.delete_overrides, path.into()).sensitive = Some(true);
        return self;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub Vec<String>);

impl NodeId {
    pub fn check(&self) -> Result<(), String> {
        if self.0.is_empty() {
            return Err("node id has no segments".to_string());
        }
        for seg in &self.0 {
            if seg.is_empty() {
                return Err(format!("node id {self} has an empty segment"));
            }
            if seg.contains('/') {
                return Err(format!("node id segment {seg:?} contains a slash"));
            }
        }
        return Ok(());
    }

    pub fn child(&self, seg: impl Into<String>) -> NodeId {
        let mut out = self.0.clone();
        out.push(seg.into());
        return NodeId(out);
    }

    pub fn join(&self, rest: &NodeId) -> NodeId {
        let mut out = self.0.clone();
        out.extend(rest.0.iter().cloned());
        return NodeId(out);
    }

    pub fn leaf(&self) -> &str {
        return self.0.last().map(String::as_str).unwrap_or("");
    }

    pub fn parse(s: &str) -> Result<NodeId, String> {
        let id = NodeId(s.split('/').map(str::to_string).collect());
        return id.check().map(|_| id);
    }

    pub fn starts_with(&self, prefix: &NodeId) -> bool {
        return self.0.len() > prefix.0.len() && self.0.starts_with(&prefix.0);
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str(&self.0.join("/"));
    }
}

impl From<&str> for NodeId {
    fn from(s: &str) -> Self {
        return NodeId(s.split('/').map(str::to_string).collect());
    }
}

impl From<String> for NodeId {
    fn from(s: String) -> Self {
        return NodeId::from(s.as_str());
    }
}

impl PartialEq<&str> for NodeId {
    fn eq(&self, other: &&str) -> bool {
        return *self == **other;
    }
}

impl PartialEq<str> for NodeId {
    fn eq(&self, other: &str) -> bool {
        return self.0.len() == 1 && self.0[0] == other;
    }
}

impl Serialize for NodeId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        return s.serialize_str(&self.to_string());
    }
}

impl<'de> Deserialize<'de> for NodeId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        return NodeId::parse(&s).map_err(serde::de::Error::custom);
    }
}

impl<const N: usize> From<[&str; N]> for NodeId {
    fn from(segs: [&str; N]) -> Self {
        return NodeId(segs.iter().map(|s| s.to_string()).collect());
    }
}

fn override_at(overrides: &mut Vec<FieldOverride>, path: Pattern) -> &mut FieldOverride {
    let pos = match overrides.iter().position(|o| o.path == path) {
        Some(p) => p,
        None => {
            overrides.push(FieldOverride::at(path));
            overrides.len() - 1
        },
    };
    return &mut overrides[pos];
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TypeId(pub String);

impl fmt::Display for TypeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str(&self.0);
    }
}

impl From<&str> for TypeId {
    fn from(s: &str) -> Self {
        return TypeId(s.to_string());
    }
}

impl From<String> for TypeId {
    fn from(s: String) -> Self {
        return TypeId(s);
    }
}
