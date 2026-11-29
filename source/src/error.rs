use std::fmt;
use thiserror::Error;
use crate::node::{
    NodeId,
    TypeId,
};
use crate::resource::Created;
use crate::value::Path;

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum OpError {
    #[error("{0}")]
    Failed(String),
    #[error("update requires replacement: {0}")]
    RequiresReplace(String),
    #[error("{1}; the partial result was recorded")]
    Partial(Box<Created>, String),
    #[error("unsupported: {0}")]
    Unsupported(String),
}

impl OpError {
    pub fn failed(msg: impl Into<String>) -> OpError {
        return OpError::Failed(msg.into());
    }
}

impl From<String> for OpError {
    fn from(s: String) -> Self {
        return OpError::Failed(s);
    }
}

impl From<&str> for OpError {
    fn from(s: &str) -> Self {
        return OpError::Failed(s.to_string());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Op {
    Create,
    Update,
    Delete,
    Refresh,
    Fetch,
    Import,
    Expand,
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str(match self {
            Op::Create => "create",
            Op::Update => "update",
            Op::Delete => "delete",
            Op::Refresh => "refresh",
            Op::Fetch => "fetch",
            Op::Import => "import",
            Op::Expand => "expand",
        });
    }
}

#[derive(Debug, Error)]
pub enum ApplyError {
    #[error("invalid graph: {0}")]
    Invalid(String),
    #[error("corrupt state: {0}")]
    Corrupt(String),
    #[error("state is sanitized; it can be planned against but not applied or refreshed")]
    Sanitized,
    #[error("unknown resource type {0}")]
    UnknownType(TypeId),
    #[error("resource type {0} is registered twice")]
    DuplicateType(TypeId),
    #[error("reference cycle: {}", .0.iter().map(ToString::to_string).collect::< Vec < _ >>().join(" -> "))]
    ReferenceCycle(Vec<NodeId>),
    #[error("{action} of {node} ({descriptor}) failed: {source}")]
    Op {
        node: NodeId,
        descriptor: String,
        action: Op,
        #[source]
        source: OpError,
    },
    #[error("output {path} missing on {node}")]
    OutputMissing {
        node: NodeId,
        path: Path,
    },
    #[error("apply cannot make progress; events wait on each other: {}", .0.join(", "))]
    Cycle(Vec<String>),
    #[error("apply stalled with no cycle found; pending: {}", .0.join(", "))]
    Stalled(Vec<String>),
    #[error("node {0} was created {1} times in one apply; giving up")]
    Looping(NodeId, u32),
    #[error("{0} is protected; its instance would be deleted")]
    Protected(NodeId),
    #[error("cancelled")]
    Cancelled,
    #[error("state version {0} is newer than this library supports ({1})")]
    Version(u32, u32),
    #[error("state version {0} is too old to migrate; this library migrates from version {1}")]
    TooOld(u32, u32),
    #[error("{0} is not a resource type; expanders have no instances to operate on")]
    NotAResource(TypeId),
}
