use {
    crate::{
        node::{
            NodeId,
            TypeId,
        },
        resource::Created,
        value::Path,
    },
    std::fmt,
    thiserror::Error,
};

#[derive(Debug, Error)]
pub enum ApplyError {
    #[error("cancelled")]
    Cancelled,
    #[error("corrupt state: {0}")]
    Corrupt(String),
    #[error("apply cannot make progress; events wait on each other: {}", .0.join(", "))]
    Cycle(Vec<String>),
    #[error("resource type {0} is registered twice")]
    DuplicateType(TypeId),
    #[error("invalid graph: {0}")]
    Invalid(String),
    #[error("node {0} was created {1} times in one apply; giving up")]
    Looping(NodeId, u32),
    #[error("no change policy covers input {path} of {node}")]
    NoPolicy {
        node: NodeId,
        path: Path,
    },
    #[error("{0} is not a resource type; expanders have no instances to operate on")]
    NotAResource(TypeId),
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
    #[error("{0} is protected; its instance would be deleted")]
    Protected(NodeId),
    #[error("reference cycle: {}", .0.iter().map(ToString::to_string).collect::< Vec < _ >>().join(" -> "))]
    ReferenceCycle(Vec<NodeId>),
    #[error("state is sanitized; it can be planned against but not applied or refreshed")]
    Sanitized,
    #[error("apply stalled with no cycle found; pending: {}", .0.join(", "))]
    Stalled(Vec<String>),
    #[error("unknown resource type {0}")]
    UnknownType(TypeId),
    #[error("state version {0} is not supported; this library reads version {1}")]
    Version(u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Op {
    Create,
    Delete,
    Expand,
    Fetch,
    Import,
    Refresh,
    Update,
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

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum OpError {
    #[error("{0}")]
    Failed(String),
    #[error("{1}; the partial result was recorded")]
    Partial(Box<Created>, String),
    #[error("update requires replacement: {0}")]
    RequiresReplace(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
}

impl OpError {
    pub fn failed(msg: impl Into<String>) -> OpError {
        return OpError::Failed(msg.into());
    }
}

impl From<&str> for OpError {
    fn from(s: &str) -> Self {
        return OpError::Failed(s.to_string());
    }
}

impl From<String> for OpError {
    fn from(s: String) -> Self {
        return OpError::Failed(s);
    }
}
