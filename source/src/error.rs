use thiserror::Error;

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum OpError {
    #[error("{0}")]
    Failed(String),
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

#[derive(Debug, Error)]
pub enum ApplyError {
    #[error("invalid graph: {0}")]
    Invalid(String),
    #[error("corrupt state: {0}")]
    Corrupt(String),
    #[error("state is sanitized; it can be planned against but not applied or refreshed")]
    Sanitized,
    #[error("unknown resource type {0}")]
    UnknownType(String),
    #[error("reference cycle: {}", .0.join(" -> "))]
    ReferenceCycle(Vec<String>),
    #[error("{action} of {node} ({descriptor}) failed: {source}")]
    Op {
        node: String,
        descriptor: String,
        action: &'static str,
        #[source]
        source: OpError,
    },
    #[error("output {path} missing on {node}")]
    OutputMissing {
        node: String,
        path: String,
    },
    #[error("apply cannot make progress; events wait on each other: {}", .0.join(", "))]
    Cycle(Vec<String>),
    #[error("apply stalled with no cycle found; pending: {}", .0.join(", "))]
    Stalled(Vec<String>),
    #[error("node {0} was created {1} times in one apply; giving up")]
    Looping(String, u32),
    #[error("{0} is protected; its instance would be deleted")]
    Protected(String),
    #[error("cancelled")]
    Cancelled,
    #[error("state version {0} is newer than this library supports ({1})")]
    Version(u32, u32),
}
