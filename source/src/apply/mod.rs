mod diff;
mod engine;
mod ready;
mod resolve;

pub use self::diff::mirror_outputs;
pub(crate) use self::ready::Item;
use {
    crate::{
        error::ApplyError,
        graph::{
            Graph,
            ValidGraph,
        },
        node::NodeId,
        observe::Log,
        resource::Registry,
        state::{
            InstanceId,
            State,
        },
        value::{
            Path,
            Value,
        },
    },
    self::engine::Engine,
    std::{
        collections::{
            BTreeMap,
            BTreeSet,
        },
        fmt,
        sync::{
            Arc,
            atomic::AtomicBool,
        },
    },
};

pub(crate) trait Mode: Sync {
    fn deletes(&self) -> bool;
    fn dry(&self) -> bool;
    fn instance_item(&self, node: &NodeId, instance: InstanceId) -> Item;
    fn log(&self, options: &Options) -> Log;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Create {
        node: NodeId,
        descriptor: String,
        inputs: Value,
        changes: Vec<Change>,
        replaces: Option<InstanceId>,
        forced: bool,
    },
    Delete {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
    },
    Forget {
        node: NodeId,
        descriptor: String,
    },
    Update {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
        inputs: Value,
        changes: Vec<Change>,
    },
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn who(node: &NodeId, d: &str) -> String {
            return if d.is_empty() {
                node.to_string()
            } else {
                format!("{node} ({d})")
            };
        }

        fn paths(cs: &[Change]) -> String {
            return cs.iter().map(Change::to_string).collect::<Vec<_>>().join(", ");
        }

        return match self {
            Action::Create { node, descriptor, inputs, changes, replaces: None, forced: false } if
                changes.is_empty() => {
                write!(f, "create {} {inputs}", who(node, descriptor))
            },
            Action::Create { node, descriptor, inputs, changes, replaces, forced } => {
                write!(f, "replace {}", who(node, descriptor))?;
                if let Some(i) = replaces {
                    write!(f, "{i}")?;
                }
                write!(f, " {inputs}; changed: {}", paths(changes))?;
                if *forced {
                    write!(f, " (forced)")?;
                }
                Ok(())
            },
            Action::Update { node, descriptor, instance, inputs, changes } => {
                write!(f, "update {}{instance} {inputs}; changed: {}", who(node, descriptor), paths(changes))
            },
            Action::Delete { node, descriptor, instance } => {
                write!(f, "delete {}{instance}", who(node, descriptor))
            },
            Action::Forget { node, descriptor } => write!(f, "forget {}", who(node, descriptor)),
        };
    }
}

pub async fn apply(graph: &Graph, state: State, registry: &Registry) -> Outcome<Report> {
    return apply_with(graph, state, registry, &Options::default()).await;
}

pub async fn apply_valid(
    graph: &ValidGraph,
    mut state: State,
    registry: &Registry,
    options: &Options,
) -> Outcome<Report> {
    let checked = if state.is_sanitized() {
        Err(ApplyError::Sanitized)
    } else {
        options.validate(Some(graph), &state)
    };
    let (report, error) = match checked {
        Err(e) => (Report::default(), Some(e)),
        Ok(()) => match Engine::new(&ApplyMode, graph, &mut state, registry, options) {
            Err(e) => (Report::default(), Some(e)),
            Ok(mut engine) => match engine.run().await {
                Ok(()) => {
                    let finished = engine.finalize();
                    (engine.report, finished.err())
                },
                Err(e) => {
                    engine.rollback_deposed();
                    (engine.report, Some(e))
                },
            },
        },
    };
    return Outcome {
        state: state,
        report: report,
        error: error,
    };
}

pub async fn apply_with(graph: &Graph, state: State, registry: &Registry, options: &Options) -> Outcome<Report> {
    let valid = match graph.validate(registry) {
        Ok(v) => v,
        Err(e) => {
            return Outcome {
                state: state,
                report: Report::default(),
                error: Some(e),
            };
        },
    };
    return apply_valid(&valid, state, registry, options).await;
}
struct ApplyMode;

impl Mode for ApplyMode {
    fn deletes(&self) -> bool {
        return true;
    }

    fn dry(&self) -> bool {
        return false;
    }

    fn instance_item(&self, node: &NodeId, instance: InstanceId) -> Item {
        return Item::Delete(node.clone(), instance);
    }

    fn log(&self, options: &Options) -> Log {
        return options.log.clone();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub after: Option<Value>,
    pub before: Option<Value>,
    pub path: Path,
    pub sensitive: bool,
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn side(v: &Option<Value>) -> String {
            return match v {
                Some(v) => v.to_string(),
                None => "(none)".to_string(),
            };
        }

        if self.path.is_empty() {
            f.write_str("<root>")?;
        } else {
            write!(f, "{}", self.path)?;
        }
        return write!(f, ": {} -> {}", side(&self.before), side(&self.after));
    }
}

#[derive(Clone)]
pub struct Checkpoint(Arc<dyn Fn(&State) + Send + Sync>);

impl Checkpoint {
    pub fn new(f: impl Fn(&State) + Send + Sync + 'static) -> Checkpoint {
        return Checkpoint(Arc::new(f));
    }

    pub fn record(&self, state: &State) {
        (self.0)(state);
    }
}

impl fmt::Debug for Checkpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str("Checkpoint");
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closure {
    Dependencies,
    Dependents,
    Exact,
}

pub async fn diff(graph: &Graph, state: &State, registry: &Registry) -> Result<DiffReport, ApplyError> {
    return diff_with(graph, state, registry, &Options::default()).await;
}

pub async fn diff_valid(
    graph: &ValidGraph,
    state: &State,
    registry: &Registry,
    options: &Options,
) -> Result<DiffReport, ApplyError> {
    options.validate(Some(graph), state)?;
    let mut scratch = state.clone();
    let mut engine = Engine::new(&DiffMode, graph, &mut scratch, registry, options)?;
    engine.run().await?;
    engine.finalize()?;
    return Ok(DiffReport { actions: engine.actions });
}

pub async fn diff_with(
    graph: &Graph,
    state: &State,
    registry: &Registry,
    options: &Options,
) -> Result<DiffReport, ApplyError> {
    let valid = graph.validate(registry)?;
    return diff_valid(&valid, state, registry, options).await;
}
struct DiffMode;

impl Mode for DiffMode {
    fn deletes(&self) -> bool {
        return true;
    }

    fn dry(&self) -> bool {
        return true;
    }

    fn instance_item(&self, node: &NodeId, instance: InstanceId) -> Item {
        return Item::Delete(node.clone(), instance);
    }

    fn log(&self, _options: &Options) -> Log {
        return Log::silent();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffReport {
    pub actions: Vec<Action>,
}

impl DiffReport {
    pub fn is_empty(&self) -> bool {
        return self.actions.is_empty();
    }
}

impl fmt::Display for DiffReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.actions.is_empty() {
            return f.write_str("no changes");
        }
        for a in &self.actions {
            writeln!(f, "{a}")?;
        }
        return Ok(());
    }
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub cancel: Option<Arc<AtomicBool>>,
    pub checkpoint: Option<Checkpoint>,
    pub log: Log,
    pub parallelism: usize,
    pub protect: BTreeSet<NodeId>,
    pub replace: BTreeSet<NodeId>,
    pub scope: Option<Scope>,
}

impl Options {
    pub fn cancel(mut self, flag: Arc<AtomicBool>) -> Options {
        self.cancel = Some(flag);
        return self;
    }

    pub fn checkpoint(mut self, checkpoint: Checkpoint) -> Options {
        self.checkpoint = Some(checkpoint);
        return self;
    }

    pub fn log(mut self, log: Log) -> Options {
        self.log = log;
        return self;
    }

    pub fn parallelism(mut self, n: usize) -> Options {
        self.parallelism = n;
        return self;
    }

    pub fn protect(mut self, node: impl Into<NodeId>) -> Options {
        self.protect.insert(node.into());
        return self;
    }

    pub fn replace(mut self, node: impl Into<NodeId>) -> Options {
        self.replace.insert(node.into());
        return self;
    }

    pub fn scope(mut self, scope: Scope) -> Options {
        self.scope = Some(scope);
        return self;
    }

    fn validate(&self, graph: Option<&ValidGraph>, state: &State) -> Result<(), ApplyError> {
        for n in &self.replace {
            if !graph.is_some_and(|g| g.nodes.contains_key(n)) && !state.nodes.contains_key(n) {
                return Err(ApplyError::Invalid(format!("replace names {n}, which is in neither graph nor state")));
            }
        }
        for n in &self.protect {
            if !graph.is_some_and(|g| g.nodes.contains_key(n)) && !state.nodes.contains_key(n) {
                return Err(ApplyError::Invalid(format!("protect names {n}, which is in neither graph nor state")));
            }
        }
        return Ok(());
    }
}

#[derive(Debug)]
pub struct Outcome<R> {
    pub error: Option<ApplyError>,
    pub report: R,
    pub state: State,
}

impl<R> Outcome<R> {
    pub fn into_parts(self) -> (State, Result<R, ApplyError>) {
        return (self.state, match self.error {
            Some(e) => Err(e),
            None => Ok(self.report),
        });
    }

    pub fn store(self, into: &mut State) -> Result<R, ApplyError> {
        let (state, result) = self.into_parts();
        *into = state;
        return result;
    }
}

pub async fn refresh(state: State, registry: &Registry) -> Outcome<RefreshReport> {
    return refresh_with(state, registry, &Options::default()).await;
}

pub async fn refresh_with(mut state: State, registry: &Registry, options: &Options) -> Outcome<RefreshReport> {
    let outcome: Result<RefreshReport, (RefreshReport, ApplyError)> = 'run: {
        let state = &mut state;
        let none = |e: ApplyError| (RefreshReport::default(), e);
        if state.is_sanitized() {
            break 'run Err(none(ApplyError::Sanitized));
        }
        if let Err(e) = options.validate(None, state) {
            break 'run Err(none(e));
        }
        let mut in_scope: Option<BTreeSet<NodeId>> = None;
        if let Some(scope) = &options.scope {
            for n in &scope.nodes {
                if !state.nodes.contains_key(n) {
                    break 'run Err(none(ApplyError::Invalid(format!("scope names {n}, which is not in state"))));
                }
            }
            let mut forward: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
            let mut reverse: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
            for (id, ns) in &state.nodes {
                for t in ns.ref_nodes() {
                    forward.entry(id.clone()).or_default().insert(t.clone());
                    reverse.entry(t).or_default().insert(id.clone());
                }
            }
            let mut out = scope.nodes.clone();
            let edges = match scope.closure {
                Closure::Exact => None,
                Closure::Dependents => Some(&reverse),
                Closure::Dependencies => Some(&forward),
            };
            if let Some(edges) = edges {
                let mut stack: Vec<NodeId> = out.iter().cloned().collect();
                while let Some(n) = stack.pop() {
                    if let Some(next) = edges.get(&n) {
                        for t in next {
                            if out.insert(t.clone()) {
                                stack.push(t.clone());
                            }
                        }
                    }
                }
            }
            in_scope = Some(out);
        }
        let empty = ValidGraph {
            root: Vec::new(),
            nodes: BTreeMap::new(),
            wanted: BTreeSet::new(),
        };
        let mut engine = match Engine::new(&RefreshMode, &empty, state, registry, options) {
            Ok(e) => e,
            Err(e) => break 'run Err(none(e)),
        };
        if let Some(scope) = in_scope {
            for (id, inst) in engine.state.instances() {
                if !scope.contains(id) {
                    engine.refreshed.insert(inst.id);
                }
            }
        }
        let run = engine.run().await;
        let finished = match &run {
            Ok(()) => engine.finalize(),
            Err(_) => {
                engine.rollback_deposed();
                Ok(())
            },
        };
        let report = RefreshReport {
            refreshed: engine.refresh_report.refreshed,
            drifted: engine.refresh_report.drifted,
            vanished: engine.refresh_report.vanished,
            forgotten: engine.report.forgotten,
        };
        match run.and(finished) {
            Ok(()) => Ok(report),
            Err(e) => Err((report, e)),
        }
    };
    let (report, error) = match outcome {
        Ok(r) => (r, None),
        Err((r, e)) => (r, Some(e)),
    };
    return Outcome {
        state: state,
        report: report,
        error: error,
    };
}
struct RefreshMode;

impl Mode for RefreshMode {
    fn deletes(&self) -> bool {
        return false;
    }

    fn dry(&self) -> bool {
        return false;
    }

    fn instance_item(&self, node: &NodeId, instance: InstanceId) -> Item {
        return Item::Refresh(node.clone(), instance);
    }

    fn log(&self, options: &Options) -> Log {
        return options.log.clone();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefreshReport {
    pub drifted: usize,
    pub forgotten: usize,
    pub refreshed: usize,
    pub vanished: usize,
}

impl fmt::Display for RefreshReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if *self == RefreshReport::default() {
            return f.write_str("no changes");
        }
        return write!(
            f,
            "refreshed {}, drifted {}, vanished {}, forgot {}",
            self.refreshed,
            self.drifted,
            self.vanished,
            self.forgotten
        );
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub created: usize,
    pub deleted: usize,
    pub forgotten: usize,
    pub updated: usize,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if *self == Report::default() {
            return f.write_str("no changes");
        }
        return write!(
            f,
            "created {}, updated {}, deleted {}, forgot {}",
            self.created,
            self.updated,
            self.deleted,
            self.forgotten
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub closure: Closure,
    pub nodes: BTreeSet<NodeId>,
}

impl Scope {
    pub fn dependencies<I: IntoIterator<Item = T>, T: Into<NodeId>>(nodes: I) -> Scope {
        return Scope {
            closure: Closure::Dependencies,
            ..Scope::exact(nodes)
        };
    }

    pub fn dependents<I: IntoIterator<Item = T>, T: Into<NodeId>>(nodes: I) -> Scope {
        return Scope {
            closure: Closure::Dependents,
            ..Scope::exact(nodes)
        };
    }

    pub fn exact<I: IntoIterator<Item = T>, T: Into<NodeId>>(nodes: I) -> Scope {
        return Scope {
            nodes: nodes.into_iter().map(Into::into).collect(),
            closure: Closure::Exact,
        };
    }
}
