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
    #[error(transparent)]
    Failures(Failures),
    #[error("invalid graph: {0}")]
    Invalid(String),
    #[error(transparent)]
    Looping(LoopingError),
    #[error(transparent)]
    NoPolicy(NoPolicyError),
    #[error("{0} is not a resource type; expanders have no instances to operate on")]
    NotAResource(TypeId),
    #[error(transparent)]
    Op(OpFailure),
    #[error(transparent)]
    OutputMissing(OutputMissingError),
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
    #[error(transparent)]
    Version(VersionError),
}

#[derive(Debug, Error)]
pub struct Failures {
    pub blocked: Vec<NodeId>,
    pub errors: Vec<ApplyError>,
}

impl fmt::Display for Failures {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failures", self.errors.len())?;
        for e in &self.errors {
            write!(f, "\n  {e}")?;
        }
        if !self.blocked.is_empty() {
            let blocked: Vec<String> = self.blocked.iter().map(ToString::to_string).collect();
            write!(f, "\nblocked by the failures: {}", blocked.join(", "))?;
        }
        return Ok(());
    }
}

#[derive(Debug, Error)]
#[error("node {node} was created {count} times in one apply; giving up")]
pub struct LoopingError {
    pub count: u32,
    pub node: NodeId,
}

#[derive(Debug, Error)]
#[error("no change policy covers input {path} of {node}")]
pub struct NoPolicyError {
    pub node: NodeId,
    pub path: Path,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Create,
    Delete,
    Expand,
    Import,
    Refresh,
    Release,
    Update,
}

impl Op {
    pub fn targets_any_instance(self) -> bool {
        return matches!(self, Op::Delete | Op::Refresh | Op::Release);
    }
}

impl fmt::Display for Op {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str(match self {
            Op::Create => "create",
            Op::Update => "update",
            Op::Delete => "delete",
            Op::Refresh => "refresh",
            Op::Release => "release",
            Op::Import => "import",
            Op::Expand => "expand",
        });
    }
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum OpError {
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Partial(PartialResult),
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

#[derive(Debug, Error)]
#[error("{action} of {node} ({descriptor}) failed: {source}")]
pub struct OpFailure {
    pub action: Op,
    pub descriptor: String,
    pub node: NodeId,
    #[source]
    pub source: OpError,
}

#[derive(Debug, Error)]
#[error("output {path} missing on {node}")]
pub struct OutputMissingError {
    pub node: NodeId,
    pub path: Path,
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub struct PartialResult {
    pub created: Box<Created>,
    pub error: String,
}

impl fmt::Display for PartialResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return write!(f, "{}; the partial result was recorded", self.error);
    }
}

#[derive(Debug, Error)]
#[error("state version {found} is not supported; this library reads version {supported}")]
pub struct VersionError {
    pub found: u32,
    pub supported: u32,
}
