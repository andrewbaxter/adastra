use {
    crate::{
        resource::{
            DynResourceType,
            Schema,
        },
        value::{
            Expr,
            Field,
            PatSeg,
            Pattern,
            Value,
        },
    },
    serde::{
        Deserialize,
        Serialize,
    },
    std::{
        fmt,
        sync::Arc,
    },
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

#[doc(hidden)]
#[derive(Clone, Serialize, Deserialize)]
pub struct Inline {
    #[serde(skip)]
    pub(crate) implementation: Option<Arc<dyn DynResourceType>>,
    pub(crate) schema: Schema,
}

impl Eq for Inline { }

impl fmt::Debug for Inline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.debug_struct("Inline").field("schema", &self.schema).finish_non_exhaustive();
    }
}

impl PartialEq for Inline {
    fn eq(&self, other: &Self) -> bool {
        return self.schema == other.schema;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDef {
    pub delete_overrides: Vec<FieldOverride>,
    pub delete_params: Expr,
    pub descriptor: String,
    pub edges: Vec<Edge>,
    pub id: NodeId,
    #[doc(hidden)]
    #[serde(deserialize_with = "crate::value::present")]
    pub inline: Option<Inline>,
    pub inputs: Expr,
    pub overrides: Vec<FieldOverride>,
    pub provider_config: Expr,
    pub provider_config_overrides: Vec<FieldOverride>,
    pub type_id: TypeId,
}

impl NodeDef {
    pub fn after(mut self, before: EventRef) -> NodeDef {
        self.edges.push(Edge::new(EventRef::Node(self.id.clone()), before));
        return self;
    }

    pub fn delete_after(mut self, before: EventRef) -> NodeDef {
        self.edges.push(Edge::new(EventRef::Delete(self.id.clone()), before));
        return self;
    }

    #[doc(hidden)]
    pub fn delete_param<T>(mut self, key: &str, value: impl Into<Field<T>>) -> NodeDef {
        set_key(
            &self.id,
            "delete parameter",
            &mut self.delete_params,
            &mut self.delete_overrides,
            key,
            value.into(),
        );
        return self;
    }

    pub fn delete_params<T>(mut self, p: impl Into<Field<T>>) -> NodeDef {
        let p: Field<T> = p.into();
        self.delete_params = p.expr;
        self.delete_overrides = p.overrides;
        return self;
    }

    pub fn input<T>(mut self, key: &str, value: impl Into<Field<T>>) -> NodeDef {
        set_key(&self.id, "input", &mut self.inputs, &mut self.overrides, key, value.into());
        return self;
    }

    pub fn new<
        T,
    >(id: NodeId, descriptor: impl Into<String>, type_id: TypeId, inputs: impl Into<Field<T>>) -> NodeDef {
        let inputs: Field<T> = inputs.into();
        return NodeDef {
            id: id,
            descriptor: descriptor.into(),
            type_id: type_id,
            inputs: inputs.expr,
            delete_params: Expr::default(),
            overrides: inputs.overrides,
            delete_overrides: Vec::new(),
            provider_config: Expr::default(),
            provider_config_overrides: Vec::new(),
            edges: Vec::new(),
            inline: None,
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

    pub fn provider_config<T>(mut self, p: impl Into<Field<T>>) -> NodeDef {
        let p: Field<T> = p.into();
        self.provider_config = p.expr;
        self.provider_config_overrides = p.overrides;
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
pub struct NodeId(Vec<String>);

impl NodeId {
    pub(crate) fn check(&self) -> Result<(), String> {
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

    pub fn child(&self, segment: impl Into<String>) -> NodeId {
        let mut out = self.0.clone();
        out.push(segment.into());
        return NodeId(out);
    }

    pub fn new(segment: impl Into<String>) -> NodeId {
        return NodeId(vec![segment.into()]);
    }

    pub fn segments(&self) -> &[String] {
        return &self.0;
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

impl Serialize for NodeId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        return s.serialize_str(&self.to_string());
    }
}

impl<'de> Deserialize<'de> for NodeId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        let id = NodeId(s.split('/').map(str::to_string).collect());
        return id.check().map(|_| id).map_err(serde::de::Error::custom);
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

fn set_key<
    T,
>(id: &NodeId, what: &str, target: &mut Expr, overrides: &mut Vec<FieldOverride>, key: &str, value: Field<T>) {
    if let Expr::Lit(Value::Object(m)) = target {
        *target = Expr::Map(m.iter().map(|(k, v)| (k.clone(), Expr::Lit(v.clone()))).collect());
    } else if let Expr::Lit(Value::Null) = target {
        *target = Expr::default();
    }
    let Expr::Map(m) = target else {
        panic!("{id}: cannot set {what} {key} on {what}s that are not a map: {target:?}");
    };
    m.insert(key.to_string(), value.expr);
    for mut o in value.overrides {
        o.path.0.insert(0, PatSeg::Key(key.to_string()));
        overrides.push(o);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TypeId(String);

impl TypeId {
    pub fn new(id: impl Into<String>) -> TypeId {
        return TypeId(id.into());
    }
}

impl fmt::Display for TypeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str(&self.0);
    }
}
