use std::fmt;
use serde::{
    Deserialize,
    Serialize,
};
use crate::value::{
    Expr,
    Field,
    PatSeg,
    Pattern,
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(pub String);

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str(&self.0);
    }
}

impl From<&str> for NodeId {
    fn from(s: &str) -> Self {
        return NodeId(s.to_string());
    }
}

impl From<String> for NodeId {
    fn from(s: String) -> Self {
        return NodeId(s);
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangePolicy {
    Inert,
    Update,
    Replace,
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
#[serde(rename_all = "snake_case")]
pub enum EventRef {
    Node(NodeId),
    Delete(NodeId),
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeDef {
    pub id: NodeId,
    pub descriptor: String,
    pub type_id: TypeId,
    pub inputs: Expr,
    pub delete_params: Expr,
    pub overrides: Vec<FieldOverride>,
    pub delete_overrides: Vec<FieldOverride>,
    pub edges: Vec<Edge>,
}

impl NodeDef {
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

    pub fn input<T>(mut self, key: &str, value: impl Into<Field<T>>) -> NodeDef {
        let value: Field<T> = value.into();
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

    pub fn descriptor(mut self, d: &str) -> NodeDef {
        self.descriptor = d.to_string();
        return self;
    }

    pub fn delete_params<T>(mut self, p: impl Into<Field<T>>) -> NodeDef {
        let p: Field<T> = p.into();
        self.delete_params = p.expr;
        self.delete_overrides = p.overrides;
        return self;
    }

    pub fn policy(mut self, path: impl Into<Pattern>, policy: ChangePolicy) -> NodeDef {
        override_at(&mut self.overrides, path.into()).policy = Some(policy);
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

    pub fn is_delete_before_create(&self) -> bool {
        return self.edges.iter().any(|e| {
            return e.after == EventRef::Node(self.id.clone()) &&
                e.before == EventRef::PreviousDelete(self.id.clone());
        });
    }

    pub fn after(mut self, before: EventRef) -> NodeDef {
        self.edges.push(Edge::new(EventRef::Node(self.id.clone()), before));
        return self;
    }

    pub fn delete_after(mut self, before: EventRef) -> NodeDef {
        self.edges.push(Edge::new(EventRef::Delete(self.id.clone()), before));
        return self;
    }

    pub fn previous_delete_after(mut self, before: EventRef) -> NodeDef {
        self.edges.push(Edge::new(EventRef::PreviousDelete(self.id.clone()), before));
        return self;
    }

    pub fn delete_before_create(self) -> NodeDef {
        let id = self.id.clone();
        return self.after(EventRef::PreviousDelete(id));
    }

    pub fn create_before_delete(self) -> NodeDef {
        let id = self.id.clone();
        return self.previous_delete_after(EventRef::Node(id));
    }
}
