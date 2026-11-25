use std::collections::BTreeMap;
use std::fmt;
use serde::{
    Deserialize,
    Serialize,
};
use crate::value::Expr;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangePolicy {
    Inert,
    Update,
    Replace,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<ChangePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensitive: Option<bool>,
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
    #[serde(default)]
    pub descriptor: String,
    pub type_id: String,
    #[serde(default)]
    pub inputs: Expr,
    #[serde(default)]
    pub delete_params: Expr,
    #[serde(default)]
    pub overrides: BTreeMap<String, FieldOverride>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub delete_overrides: BTreeMap<String, FieldOverride>,
    #[serde(default)]
    pub edges: Vec<Edge>,
}

impl NodeDef {
    pub fn new(id: impl Into<NodeId>, type_id: &str, inputs: Expr) -> NodeDef {
        return NodeDef {
            id: id.into(),
            descriptor: String::new(),
            type_id: type_id.to_string(),
            inputs: inputs,
            delete_params: Expr::default(),
            overrides: BTreeMap::new(),
            delete_overrides: BTreeMap::new(),
            edges: Vec::new(),
        };
    }

    pub fn descriptor(mut self, d: &str) -> NodeDef {
        self.descriptor = d.to_string();
        return self;
    }

    pub fn delete_params(mut self, p: Expr) -> NodeDef {
        self.delete_params = p;
        return self;
    }

    pub fn policy(mut self, path: &str, policy: ChangePolicy) -> NodeDef {
        self.overrides.entry(path.to_string()).or_default().policy = Some(policy);
        return self;
    }

    pub fn sensitive(mut self, path: &str) -> NodeDef {
        self.overrides.entry(path.to_string()).or_default().sensitive = Some(true);
        return self;
    }

    pub fn sensitive_delete_param(mut self, path: &str) -> NodeDef {
        self.delete_overrides.entry(path.to_string()).or_default().sensitive = Some(true);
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
