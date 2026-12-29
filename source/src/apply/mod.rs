mod diff;
mod engine;
mod ready;
mod resolve;

pub(crate) use self::ready::{
    DeleteItem,
    Item,
    RefreshItem,
};
use {
    crate::{
        error::ApplyError,
        graph::{
            Graph,
            ValidGraph,
        },
        node::{
            NodeId,
            TypeId,
        },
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

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Create(CreateAction),
    Delete(DeleteAction),
    Forget(ForgetAction),
    Update(UpdateAction),
}

pub async fn apply(graph: &Graph, state: State, registry: &Registry) -> Outcome<Report> {
    return apply_with(graph, state, registry, &Options::default()).await;
}

pub async fn apply_with(graph: &Graph, state: State, registry: &Registry, options: &Options) -> Outcome<Report> {
    struct ApplyMode;

    impl Mode for ApplyMode {
        fn deletes(&self) -> bool {
            return true;
        }

        fn dry(&self) -> bool {
            return false;
        }

        fn instance_item(&self, node: &NodeId, instance: InstanceId) -> Item {
            return Item::Delete(DeleteItem {
                node: node.clone(),
                instance: instance,
            });
        }

        fn log(&self, options: &Options) -> Log {
            return options.log.clone();
        }
    }

    let mut state = state;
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
    let graph = &valid;
    let checked = if state.is_sanitized() {
        Err(ApplyError::Sanitized)
    } else {
        options.validate(Some(graph), &state)
    };
    let (report, error) = match checked {
        Err(e) => (Report::default(), Some(e)),
        Ok(()) => match Engine::new(&ApplyMode, graph, &mut state, registry, options) {
            Err(e) => (Report::default(), Some(e)),
            Ok(mut engine) => {
                let run = engine.run().await;
                let released = engine.release_held().await;
                match run {
                    Ok(()) => {
                        let finished = engine.finalize();
                        (engine.report, finished.and(released).err())
                    },
                    Err(e) => {
                        engine.rollback_deposed();
                        (engine.report, Some(e))
                    },
                }
            },
        },
    };
    return Outcome {
        state: state,
        report: report,
        error: error,
    };
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Change {
    pub after: Option<Value>,
    pub before: Option<Value>,
    pub path: Path,
    pub sensitive: bool,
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

fn counts(f: &mut fmt::Formatter<'_>, counts: &[(&str, usize)]) -> fmt::Result {
    let shown: Vec<String> =
        counts.iter().filter(|(_, n)| *n > 0).map(|(what, n)| format!("{what} {n}")).collect();
    if shown.is_empty() {
        return f.write_str("no changes");
    }
    return f.write_str(&shown.join(", "));
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CreateAction {
    pub changes: Vec<Change>,
    pub descriptor: String,
    pub forced: bool,
    pub inputs: Value,
    pub node: NodeId,
    pub replaces: Option<InstanceId>,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeleteAction {
    pub descriptor: String,
    pub instance: InstanceId,
    pub node: NodeId,
    pub type_id: TypeId,
}

pub async fn diff(graph: &Graph, state: &State, registry: &Registry) -> Result<DiffReport, ApplyError> {
    return diff_with(graph, state, registry, &Options::default()).await;
}

pub async fn diff_with(
    graph: &Graph,
    state: &State,
    registry: &Registry,
    options: &Options,
) -> Result<DiffReport, ApplyError> {
    struct DiffMode;

    impl Mode for DiffMode {
        fn deletes(&self) -> bool {
            return true;
        }

        fn dry(&self) -> bool {
            return true;
        }

        fn instance_item(&self, node: &NodeId, instance: InstanceId) -> Item {
            return Item::Delete(DeleteItem {
                node: node.clone(),
                instance: instance,
            });
        }

        fn log(&self, _options: &Options) -> Log {
            return Log::silent();
        }
    }

    let graph = &graph.validate(registry)?;
    options.validate(Some(graph), state)?;
    let mut scratch = state.clone();
    let mut engine = Engine::new(&DiffMode, graph, &mut scratch, registry, options)?;
    let run = engine.run().await;
    let released = engine.release_held().await;
    run?;
    released?;
    engine.finalize()?;
    return Ok(DiffReport { actions: engine.actions });
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DiffReport {
    pub actions: Vec<Action>,
}

impl DiffReport {
    pub fn is_empty(&self) -> bool {
        return self.actions.is_empty();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ForgetAction {
    pub descriptor: String,
    pub node: NodeId,
    pub type_id: TypeId,
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub cancel: Option<Arc<AtomicBool>>,
    pub checkpoint: Option<Checkpoint>,
    pub log: Log,
    pub now: Option<std::time::SystemTime>,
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

    pub fn now(mut self, now: std::time::SystemTime) -> Options {
        self.now = Some(now);
        return self;
    }

    pub(crate) fn now_secs(&self) -> u64 {
        return self
            .now
            .unwrap_or_else(std::time::SystemTime::now)
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
    }

    pub fn parallelism(mut self, n: usize) -> Options {
        self.parallelism = n;
        return self;
    }

    pub fn protect(mut self, node: NodeId) -> Options {
        self.protect.insert(node);
        return self;
    }

    pub fn replace(mut self, node: NodeId) -> Options {
        self.replace.insert(node);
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
        struct RefreshMode;

        impl Mode for RefreshMode {
            fn deletes(&self) -> bool {
                return false;
            }

            fn dry(&self) -> bool {
                return false;
            }

            fn instance_item(&self, node: &NodeId, instance: InstanceId) -> Item {
                return Item::Refresh(RefreshItem {
                    node: node.clone(),
                    instance: instance,
                });
            }

            fn log(&self, options: &Options) -> Log {
                return options.log.clone();
            }
        }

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
        let released = engine.release_held().await;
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
        match run.and(finished).and(released) {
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

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RefreshReport {
    pub drifted: usize,
    pub forgotten: usize,
    pub refreshed: usize,
    pub vanished: usize,
}

impl fmt::Display for RefreshReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return counts(
            f,
            &[
                ("refreshed", self.refreshed),
                ("drifted", self.drifted),
                ("vanished", self.vanished),
                ("forgot", self.forgotten),
            ],
        );
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Report {
    pub created: usize,
    pub deleted: usize,
    pub forgotten: usize,
    pub updated: usize,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return counts(
            f,
            &[
                ("created", self.created),
                ("updated", self.updated),
                ("deleted", self.deleted),
                ("forgot", self.forgotten),
            ],
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub closure: Closure,
    pub nodes: BTreeSet<NodeId>,
}

impl Scope {
    pub fn dependencies(nodes: impl IntoIterator<Item = NodeId>) -> Scope {
        return Scope {
            closure: Closure::Dependencies,
            ..Scope::exact(nodes)
        };
    }

    pub fn dependents(nodes: impl IntoIterator<Item = NodeId>) -> Scope {
        return Scope {
            closure: Closure::Dependents,
            ..Scope::exact(nodes)
        };
    }

    pub fn exact(nodes: impl IntoIterator<Item = NodeId>) -> Scope {
        return Scope {
            nodes: nodes.into_iter().map(Into::into).collect(),
            closure: Closure::Exact,
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UpdateAction {
    pub changes: Vec<Change>,
    pub descriptor: String,
    pub inputs: Value,
    pub instance: InstanceId,
    pub node: NodeId,
    pub type_id: TypeId,
}
