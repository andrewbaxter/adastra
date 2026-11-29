use std::collections::{
    BTreeMap,
    BTreeSet,
    HashMap,
};
use std::fmt;
use std::panic::{
    self,
    AssertUnwindSafe,
};
use std::sync::Arc;
use std::sync::atomic::{
    AtomicBool,
    Ordering,
};
use std::sync::mpsc;
use crate::error::{
    ApplyError,
    Op,
    OpError,
};
use crate::graph::{
    Graph,
    ValidGraph,
};
use crate::node::{
    ChangePolicy,
    EventRef,
    NodeDef,
    NodeId,
    TypeId,
};
use crate::observe::{
    Event,
    Log,
};
use crate::resource::{
    Created,
    InstanceView,
    Observed,
    OpContext,
    Registry,
    ResourceType,
    Schema,
};
use crate::sanitize::salted_hash;
use crate::state::{
    HeldRef,
    Instance,
    InstanceId,
    NodeState,
    Redaction,
    State,
};
use crate::value::{
    Expr,
    Path,
    Reference,
    Seg,
    Target,
    Value,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub created: usize,
    pub updated: usize,
    pub deleted: usize,
    pub forgotten: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closure {
    Exact,
    Dependents,
    Dependencies,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub nodes: BTreeSet<NodeId>,
    pub closure: Closure,
}

impl Scope {
    pub fn exact<I: IntoIterator<Item = T>, T: Into<NodeId>>(nodes: I) -> Scope {
        return Scope {
            nodes: nodes.into_iter().map(Into::into).collect(),
            closure: Closure::Exact,
        };
    }

    pub fn dependents<I: IntoIterator<Item = T>, T: Into<NodeId>>(nodes: I) -> Scope {
        return Scope {
            closure: Closure::Dependents,
            ..Scope::exact(nodes)
        };
    }

    pub fn dependencies<I: IntoIterator<Item = T>, T: Into<NodeId>>(nodes: I) -> Scope {
        return Scope {
            closure: Closure::Dependencies,
            ..Scope::exact(nodes)
        };
    }
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub parallelism: usize,
    pub replace: BTreeSet<NodeId>,
    pub protect: BTreeSet<NodeId>,
    pub log: Log,
    pub cancel: Option<Arc<AtomicBool>>,
    pub scope: Option<Scope>,
}

impl Options {
    pub fn log(mut self, log: Log) -> Options {
        self.log = log;
        return self;
    }

    pub fn parallelism(mut self, n: usize) -> Options {
        self.parallelism = n;
        return self;
    }

    pub fn replace(mut self, node: impl Into<NodeId>) -> Options {
        self.replace.insert(node.into());
        return self;
    }

    pub fn protect(mut self, node: impl Into<NodeId>) -> Options {
        self.protect.insert(node.into());
        return self;
    }

    pub fn cancel(mut self, flag: Arc<AtomicBool>) -> Options {
        self.cancel = Some(flag);
        return self;
    }

    pub fn scope(mut self, scope: Scope) -> Options {
        self.scope = Some(scope);
        return self;
    }

    fn validate(&self, graph: Option<&ValidGraph>, state: &State) -> Result<(), ApplyError> {
        for n in &self.replace {
            if !graph.is_some_and(|g| g.nodes.contains_key(n)) {
                return Err(ApplyError::Invalid(format!("replace names {n}, which is not in the graph")));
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefreshReport {
    pub refreshed: usize,
    pub drifted: usize,
    pub vanished: usize,
    pub forgotten: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: Path,
    pub before: Option<Value>,
    pub after: Option<Value>,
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
    Update {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
        inputs: Value,
        changes: Vec<Change>,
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanReport {
    pub actions: Vec<Action>,
}

impl PlanReport {
    pub fn is_empty(&self) -> bool {
        return self.actions.is_empty();
    }
}

impl fmt::Display for PlanReport {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Apply,
    Plan,
    Refresh,
}

pub fn apply(graph: &Graph, state: &mut State, registry: &Registry) -> Result<Report, ApplyError> {
    return apply_with(graph, state, registry, &Options::default());
}

pub fn apply_with(
    graph: &Graph,
    state: &mut State,
    registry: &Registry,
    options: &Options,
) -> Result<Report, ApplyError> {
    let valid = graph.validate(registry)?;
    return apply_valid(&valid, state, registry, options);
}

pub fn apply_valid(
    graph: &ValidGraph,
    state: &mut State,
    registry: &Registry,
    options: &Options,
) -> Result<Report, ApplyError> {
    if state.is_sanitized() {
        return Err(ApplyError::Sanitized);
    }
    options.validate(Some(graph), state)?;
    let mut engine = Engine::new(Mode::Apply, graph, state, registry, options)?;
    return match engine.run() {
        Ok(()) => {
            engine.finalize()?;
            Ok(engine.report)
        },
        Err(e) => {
            engine.rollback_deposed();
            Err(e)
        },
    };
}

pub fn plan(graph: &Graph, state: &State, registry: &Registry) -> Result<PlanReport, ApplyError> {
    return plan_with(graph, state, registry, &Options::default());
}

pub fn plan_with(
    graph: &Graph,
    state: &State,
    registry: &Registry,
    options: &Options,
) -> Result<PlanReport, ApplyError> {
    let valid = graph.validate(registry)?;
    return plan_valid(&valid, state, registry, options);
}

pub fn plan_valid(
    graph: &ValidGraph,
    state: &State,
    registry: &Registry,
    options: &Options,
) -> Result<PlanReport, ApplyError> {
    options.validate(Some(graph), state)?;
    let mut scratch = state.clone();
    let mut engine = Engine::new(Mode::Plan, graph, &mut scratch, registry, options)?;
    engine.run()?;
    engine.finalize()?;
    return Ok(PlanReport { actions: engine.actions });
}

pub fn refresh(state: &mut State, registry: &Registry) -> Result<RefreshReport, ApplyError> {
    return refresh_with(state, registry, &Options::default());
}

pub fn refresh_with(state: &mut State, registry: &Registry, options: &Options) -> Result<RefreshReport, ApplyError> {
    if state.is_sanitized() {
        return Err(ApplyError::Sanitized);
    }
    options.validate(None, state)?;
    let mut in_scope: Option<BTreeSet<NodeId>> = None;
    if let Some(scope) = &options.scope {
        for n in &scope.nodes {
            if !state.nodes.contains_key(n) {
                return Err(ApplyError::Invalid(format!("scope names {n}, which is not in state")));
            }
        }
        let mut forward: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
        let mut reverse: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
        for (id, ns) in &state.nodes {
            for d in std::iter::once(&ns.def).chain(ns.instances().map(|i| &i.def)) {
                for expr in [&d.inputs, &d.delete_params] {
                    for t in expr.ref_nodes() {
                        forward.entry(id.clone()).or_default().insert(t.clone());
                        reverse.entry(t).or_default().insert(id.clone());
                    }
                }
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
    let mut engine = Engine::new(Mode::Refresh, &empty, state, registry, options)?;
    if let Some(scope) = in_scope {
        for (id, inst) in engine.state.instances() {
            if !scope.contains(id) {
                engine.refreshed.insert(inst.id);
            }
        }
    }
    return match engine.run() {
        Ok(()) => {
            engine.finalize()?;
            Ok(RefreshReport {
                refreshed: engine.refresh_report.refreshed,
                drifted: engine.refresh_report.drifted,
                vanished: engine.refresh_report.vanished,
                forgotten: engine.report.forgotten,
            })
        },
        Err(e) => {
            engine.rollback_deposed();
            Err(e)
        },
    };
}

const MAX_CREATIONS: u32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    Fresh {
        dirty: bool,
    },
    Clean,
    Update,
    Replace,
}

impl Plan {
    fn acts(&self) -> bool {
        return !matches!(self, Plan::Clean | Plan::Fresh { dirty: false });
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return match self {
            Plan::Fresh { dirty: true } => f.write_str("fresh"),
            Plan::Fresh { dirty: false } => f.write_str("fresh, unchanged"),
            Plan::Clean => f.write_str("clean"),
            Plan::Update => f.write_str("update"),
            Plan::Replace => f.write_str("replace"),
        };
    }
}

struct Work {
    def: Arc<NodeDef>,
    wanted: bool,
    demanded: bool,
    plan: Option<Plan>,
    changed: Vec<Change>,
    forced: bool,
    start_current: Option<InstanceId>,
    deposed_now: Option<InstanceId>,
    acted: bool,
    creations: u32,
}

impl Work {
    fn active(&self) -> bool {
        return self.wanted || self.demanded;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Item {
    Plan(NodeId),
    Act(NodeId),
    Delete(NodeId, InstanceId),
    Refresh(NodeId, InstanceId),
}

impl Item {
    fn node(&self) -> &NodeId {
        return match self {
            Item::Plan(n) | Item::Act(n) | Item::Delete(n, _) | Item::Refresh(n, _) => n,
        };
    }

    fn key(&self) -> (NodeId, u8, u64) {
        return match self {
            Item::Plan(n) => (n.clone(), 0, 0),
            Item::Act(n) => (n.clone(), 1, 0),
            Item::Delete(n, i) => (n.clone(), 2, i.0),
            Item::Refresh(n, i) => (n.clone(), 3, i.0),
        };
    }
}

impl fmt::Display for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return match self {
            Item::Plan(n) => write!(f, "plan {n}"),
            Item::Act(n) => write!(f, "{n}"),
            Item::Delete(n, i) => write!(f, "{n}.delete{i}"),
            Item::Refresh(n, i) => write!(f, "refresh {n}{i}"),
        };
    }
}

enum Partial {
    Known(Value),
    Unknown,
    Skip,
    List(Vec<Partial>),
    Map(BTreeMap<String, Partial>),
}

struct Engine<'a> {
    mode: Mode,
    options: &'a Options,
    graph: &'a ValidGraph,
    state: &'a mut State,
    registry: &'a Registry,
    in_progress: usize,
    schemas: HashMap<TypeId, Schema>,
    work: BTreeMap<NodeId, Work>,
    live: HashMap<InstanceId, Value>,
    demands: u64,
    redaction: Option<Redaction>,
    salt: String,
    refreshed: BTreeSet<InstanceId>,
    report: Report,
    refresh_report: RefreshReport,
    actions: Vec<Action>,
    held: HashMap<(NodeId, InstanceId), BTreeSet<(NodeId, InstanceId)>>,
    ready: BTreeMap<(NodeId, u8, u64), Item>,
    waiters: HashMap<NodeId, BTreeSet<Item>>,
    dirty: BTreeSet<Item>,
}

impl<'a> Engine<'a> {
    fn new(
        mode: Mode,
        graph: &'a ValidGraph,
        state: &'a mut State,
        registry: &'a Registry,
        options: &'a Options,
    ) -> Result<Engine<'a>, ApplyError> {
        let mut schemas: HashMap<TypeId, Schema> = HashMap::new();
        let mut want_schema = |type_id: &TypeId| -> Result<(), ApplyError> {
            if !schemas.contains_key(type_id) {
                schemas.insert(type_id.clone(), registry.get(type_id)?.schema());
            }
            return Ok(());
        };
        let mut work = BTreeMap::new();
        for (id, def) in &graph.nodes {
            want_schema(&def.type_id)?;
            let ns = state.nodes.get(id);
            work.insert(id.clone(), Work {
                def: Arc::new(def.clone()),
                wanted: graph.wanted.contains(id),
                demanded: false,
                plan: None,
                changed: Vec::new(),
                forced: false,
                start_current: ns.and_then(|n| n.current.as_ref().map(|c| c.id)),
                deposed_now: None,
                acted: false,
                creations: 0,
            });
        }
        for (id, ns) in &state.nodes {
            for inst in ns.instances() {
                want_schema(&inst.def.type_id)?;
            }
            if work.contains_key(id) {
                continue;
            }
            want_schema(&ns.def.type_id)?;
            work.insert(id.clone(), Work {
                def: Arc::new(ns.def.clone()),
                wanted: false,
                demanded: false,
                plan: None,
                changed: Vec::new(),
                forced: false,
                start_current: ns.current.as_ref().map(|c| c.id),
                deposed_now: None,
                acted: false,
                creations: 0,
            });
        }
        let check = |owner: &NodeId, def: &NodeDef| -> Result<(), ApplyError> {
            for expr in [&def.inputs, &def.delete_params] {
                for (_, r) in expr.refs() {
                    if !work.contains_key(&r.node) {
                        return Err(
                            ApplyError::Corrupt(
                                format!("{owner} references {} which is in neither code nor state", r.node),
                            ),
                        );
                    }
                }
            }
            return Ok(());
        };
        let mut held: HashMap<(NodeId, InstanceId), BTreeSet<(NodeId, InstanceId)>> = HashMap::new();
        for (id, ns) in &state.nodes {
            check(id, &ns.def)?;
            for inst in ns.instances() {
                check(id, &inst.def)?;
                for r in &inst.refs {
                    if r.strong && let Some(i) = r.instance {
                        held.entry((r.node.clone(), i)).or_default().insert((id.clone(), inst.id));
                    }
                }
            }
        }
        let redaction = state.redaction.clone();
        let salt = state.salt().to_string();
        return Ok(Engine {
            mode: mode,
            options: options,
            graph: graph,
            state: state,
            registry: registry,
            in_progress: 0,
            schemas: schemas,
            work: work,
            live: HashMap::new(),
            demands: 0,
            redaction: redaction,
            salt: salt,
            refreshed: BTreeSet::new(),
            report: Report::default(),
            refresh_report: RefreshReport::default(),
            actions: Vec::new(),
            held: held,
            ready: BTreeMap::new(),
            waiters: HashMap::new(),
            dirty: BTreeSet::new(),
        });
    }

    fn schema_for(&self, type_id: &TypeId) -> &Schema {
        return self.schemas.get(type_id).expect("schemas are collected at start");
    }

    fn descriptor(&self, n: &NodeId) -> String {
        return self.work.get(n).map(|w| w.def.descriptor.clone()).unwrap_or_default();
    }

    fn ctx(&self, n: &NodeId) -> OpContext {
        return OpContext {
            node: n.clone(),
            descriptor: self.descriptor(n),
            dry: self.dry(),
        };
    }

    fn log(&self, event: Event) {
        if !self.dry() {
            self.options.log.event(&event, self.in_progress);
        }
    }

    fn dry(&self) -> bool {
        return self.mode == Mode::Plan;
    }

    fn index(&mut self, n: &NodeId, inst: &Instance, add: bool) {
        for r in &inst.refs {
            if !r.strong {
                continue;
            }
            let Some(i) = r.instance else {
                continue;
            };
            let key = (r.node.clone(), i);
            if add {
                self.held.entry(key).or_default().insert((n.clone(), inst.id));
            } else if let Some(set) = self.held.get_mut(&key) {
                set.remove(&(n.clone(), inst.id));
                if set.is_empty() {
                    self.held.remove(&key);
                }
            }
        }
    }

    fn touch(&mut self, n: &NodeId) {
        self.dirty.insert(Item::Plan(n.clone()));
        self.dirty.insert(Item::Act(n.clone()));
        if let Some(ns) = self.state.nodes.get(n) {
            for i in ns.instances() {
                self.dirty.insert(match self.mode {
                    Mode::Refresh => Item::Refresh(n.clone(), i.id),
                    _ => Item::Delete(n.clone(), i.id),
                });
            }
        }
        if let Some(ws) = self.waiters.remove(n) {
            self.dirty.extend(ws);
        }
    }

    fn is_pending(&self, item: &Item) -> bool {
        return match item {
            Item::Plan(n) => self.work[n].plan.is_none(),
            Item::Act(n) => {
                let w = &self.work[n];
                return matches!(w.plan, Some(p) if p != Plan:: Clean) && w.active() && !w.acted;
            },
            Item::Delete(n, i) => {
                if self.mode == Mode::Refresh {
                    return false;
                }
                let Some(ns) = self.state.nodes.get(n) else {
                    return false;
                };
                if ns.instance(*i).is_none() {
                    return false;
                }
                let is_current = ns.current.as_ref().is_some_and(|c| c.id == *i);
                return !is_current || !self.work[n].active();
            },
            Item::Refresh(n, i) => {
                if self.mode != Mode::Refresh {
                    return false;
                }
                let exists = self.state.nodes.get(n).is_some_and(|ns| ns.instance(*i).is_some());
                return exists && !self.refreshed.contains(i) && !self.live.contains_key(i);
            },
        };
    }

    fn gc_candidates(&self) -> Vec<Item> {
        let mut out = Vec::new();
        for (n, w) in &self.work {
            if w.wanted || !w.demanded {
                continue;
            }
            let settled = match w.plan {
                None => false,
                Some(Plan::Clean) => true,
                Some(_) => w.acted,
            };
            if !settled {
                continue;
            }
            if let Some(c) = self.state.current(n) {
                out.push(Item::Delete(n.clone(), c.id));
            }
        }
        return out;
    }

    fn run(&mut self) -> Result<(), ApplyError> {
        let ids: Vec<NodeId> = self.work.keys().cloned().collect();
        for n in &ids {
            self.touch(n);
        }
        let mut progress = true;
        loop {
            if self.options.cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
                return Err(ApplyError::Cancelled);
            }
            while let Some(item) = self.dirty.pop_first() {
                if !self.is_pending(&item) {
                    continue;
                }
                let b = self.blockers(&item);
                if b.is_empty() {
                    self.ready.insert(item.key(), item);
                } else {
                    for x in b {
                        self.waiters.entry(x.node().clone()).or_default().insert(item.clone());
                    }
                }
            }
            let scan = 'take: {
                let demands = self.demands;
                let limit = self.options.parallelism.max(1);
                let mut batch: Vec<Item> = Vec::new();
                while let Some((_, item)) = self.ready.pop_first() {
                    if !self.is_pending(&item) {
                        continue;
                    }
                    let b = self.blockers(&item);
                    if self.demands != demands {
                        self.dirty.insert(item);
                        self.dirty.extend(batch);
                        break 'take Scan::Rescan;
                    }
                    if !b.is_empty() {
                        for x in b {
                            self.waiters.entry(x.node().clone()).or_default().insert(item.clone());
                        }
                        continue;
                    }
                    if matches!(item, Item::Plan(_)) {
                        for x in batch {
                            self.ready.insert(x.key(), x);
                        }
                        break 'take Scan::Run(vec![item]);
                    }
                    batch.push(item);
                    if batch.len() >= limit {
                        break;
                    }
                }
                if batch.is_empty() {
                    Scan::Nothing
                } else {
                    Scan::Run(batch)
                }
            };
            match scan {
                Scan::Run(batch) => {
                    self.run_batch(&batch)?;
                    progress = true;
                    continue;
                },
                Scan::Rescan => continue,
                Scan::Nothing => { },
            }
            let scan = 'gc: {
                let demands = self.demands;
                let limit = self.options.parallelism.max(1);
                let mut batch = Vec::new();
                for item in self.gc_candidates() {
                    let b = self.blockers(&item);
                    if self.demands != demands {
                        break 'gc Scan::Rescan;
                    }
                    if b.is_empty() {
                        batch.push(item);
                        if batch.len() >= limit {
                            break;
                        }
                    }
                }
                if batch.is_empty() {
                    Scan::Nothing
                } else {
                    Scan::Run(batch)
                }
            };
            match scan {
                Scan::Run(batch) => {
                    self.run_batch(&batch)?;
                    progress = true;
                    continue;
                },
                Scan::Rescan => continue,
                Scan::Nothing => { },
            }
            if progress {
                progress = false;
                for n in &ids {
                    self.touch(n);
                }
                continue;
            }
            let mut all = Vec::new();
            for (n, w) in &self.work {
                match w.plan {
                    None => all.push(Item::Plan(n.clone())),
                    Some(Plan::Clean) => { },
                    Some(_) if w.active() && !w.acted => all.push(Item::Act(n.clone())),
                    Some(_) => { },
                }
                let Some(ns) = self.state.nodes.get(n) else {
                    continue;
                };
                for i in ns.instances() {
                    let item = match self.mode {
                        Mode::Refresh => Item::Refresh(n.clone(), i.id),
                        _ => Item::Delete(n.clone(), i.id),
                    };
                    if self.is_pending(&item) {
                        all.push(item);
                    }
                }
            }
            all.extend(self.gc_candidates());
            if all.is_empty() {
                return Ok(());
            }
            let index: HashMap<Item, usize> = all.iter().cloned().enumerate().map(|(i, it)| (it, i)).collect();
            let mut adj: Vec<Vec<usize>> = vec![
                Vec::new();
                all.len()
            ];
            let mut waits: Vec<Vec<Item>> = vec![
                Vec::new();
                all.len()
            ];
            for (i, item) in all.iter().enumerate() {
                let b = self.blockers(item);
                for other in &b {
                    if let Some(&j) = index.get(other) {
                        adj[i].push(j);
                    }
                }
                waits[i] = b;
            }
            let cycles: Vec<Vec<usize>> = {
                struct T<'a> {
                    adj: &'a [Vec<usize>],
                    index: Vec<Option<usize>>,
                    low: Vec<usize>,
                    on_stack: Vec<bool>,
                    stack: Vec<usize>,
                    next: usize,
                    out: Vec<Vec<usize>>,
                }

                fn strong(t: &mut T, v: usize) {
                    t.index[v] = Some(t.next);
                    t.low[v] = t.next;
                    t.next += 1;
                    t.stack.push(v);
                    t.on_stack[v] = true;
                    for &w in t.adj[v].iter() {
                        match t.index[w] {
                            None => {
                                strong(t, w);
                                t.low[v] = t.low[v].min(t.low[w]);
                            },
                            Some(iw) if t.on_stack[w] => t.low[v] = t.low[v].min(iw),
                            _ => { },
                        }
                    }
                    if Some(t.low[v]) == t.index[v] {
                        let mut comp = Vec::new();
                        loop {
                            let w = t.stack.pop().unwrap();
                            t.on_stack[w] = false;
                            comp.push(w);
                            if w == v {
                                break;
                            }
                        }
                        t.out.push(comp);
                    }
                }

                let n = adj.len();
                let mut t = T {
                    adj: &adj,
                    index: vec![
                        None;
                        n
                    ],
                    low: vec![
                        0;
                        n
                    ],
                    on_stack: vec![
                        false;
                        n
                    ],
                    stack: Vec::new(),
                    next: 0,
                    out: Vec::new(),
                };
                for v in 0 .. n {
                    if t.index[v].is_none() {
                        strong(&mut t, v);
                    }
                }
                t.out
            }.into_iter().filter(|c| c.len() > 1 || adj[c[0]].contains(&c[0])).collect();
            let describe = |i: usize| -> String {
                return match &all[i] {
                    Item::Act(n) => match self.work[n].plan {
                        Some(Plan::Update) => format!("update {n}"),
                        _ => format!("create {n}"),
                    },
                    other => other.to_string(),
                };
            };
            if !cycles.is_empty() {
                let mut out = Vec::new();
                for c in cycles {
                    let mut members: Vec<usize> = c;
                    members.sort();
                    for i in members {
                        let on: Vec<String> = adj[i].iter().map(|&j| describe(j)).collect();
                        out.push(format!("{} waits on [{}]", describe(i), on.join(", ")));
                    }
                }
                return Err(ApplyError::Cycle(out));
            }
            let out = all.iter().enumerate().map(|(i, _)| {
                let on: Vec<String> = waits[i].iter().map(|w| w.to_string()).collect();
                format!("{} waits on [{}]", describe(i), on.join(", "))
            }).collect();
            return Err(ApplyError::Stalled(out));
        }
    }

    fn run_batch(&mut self, items: &[Item]) -> Result<(), ApplyError> {
        if let [Item::Plan(n)] = items {
            let def = self.work[n].def.clone();
            let schema = self.schema_for(&def.type_id).clone();
            let mut pre: BTreeMap<Path, Option<Value>> = BTreeMap::new();
            let active = self.work[n].active();
            for (p, r) in def.inputs.refs() {
                if self.holds_deposed(n, &r.node) {
                    pre.insert(p, None);
                }
            }
            for (p, r) in self.expiring_refs(&def) {
                if !active || pre.contains_key(&p) ||
                    schema.input_policy(&p, &def.overrides) == ChangePolicy::Inert {
                    continue;
                }
                let t = &self.work[&r.node];
                let mid_change = t.plan.is_some_and(|pl| pl.acts()) && !t.acted;
                if mid_change || self.state.current(&r.node).is_none() {
                    continue;
                }
                let v = self.resolve_live(&Expr::Ref(r.clone()))?;
                pre.insert(p, Some(v));
            }
            let partial = self.partial(&def.inputs, &mut Path::root(), &pre)?;
            let ns = self.state.nodes.get(n);
            let salts = Salts {
                red: self.redaction.as_ref(),
                salt: &self.salt,
            };
            let mut effective: Vec<Change> = Vec::new();
            let forced = self.options.replace.contains(n) && self.mode != Mode::Refresh;
            let plan = match ns.and_then(|s| s.current.as_ref()) {
                Some(cur) => {
                    if cur.def.type_id != def.type_id {
                        let before = self.redact(&cur.def, &cur.inputs);
                        let after_raw = partial_value(&partial);
                        let after = self.redact(&def, &after_raw);
                        effective.push(Change {
                            path: Path::root(),
                            sensitive: before != cur.inputs || after != after_raw,
                            before: Some(before),
                            after: Some(after),
                        });
                        Plan::Replace
                    } else {
                        let mut changed = Vec::new();
                        diff(&salts, Some(&cur.inputs), &partial, &mut Path::root(), &mut changed);
                        effective =
                            changed
                                .into_iter()
                                .filter(|c| schema.input_policy(&c.path, &def.overrides) != ChangePolicy::Inert)
                                .map(|mut c| {
                                    let base = c.path.clone();
                                    let touches = |v: &Option<Value>| {
                                        return v.as_ref().is_some_and(|v| {
                                            return v.leaves().into_iter().any(|(p, _)| {
                                                let mut full = base.clone();
                                                full.0.extend(p.0);
                                                return self.sensitive_at(&def, &full);
                                            });
                                        });
                                    };
                                    c.sensitive =
                                        self.sensitive_at(&def, &base) || touches(&c.before) || touches(&c.after);
                                    if c.sensitive {
                                        for v in [&mut c.before, &mut c.after].into_iter().flatten() {
                                            if !v.is_unknown() {
                                                *v = Value::String("<redacted>".into());
                                            }
                                        }
                                    }
                                    return c;
                                })
                                .collect();
                        if forced {
                            Plan::Replace
                        } else {
                            match self.classify(&def, &effective) {
                                None => Plan::Clean,
                                Some(ChangePolicy::Update) => Plan::Update,
                                Some(_) => Plan::Replace,
                            }
                        }
                    }
                },
                None => {
                    let dirty = match ns {
                        Some(s) if s.last_inputs.is_some() && s.def.type_id == def.type_id => {
                            let mut changed = Vec::new();
                            diff(&salts, s.last_inputs.as_ref(), &partial, &mut Path::root(), &mut changed);
                            self.classify(&def, &changed).is_some()
                        },
                        _ => true,
                    };
                    Plan::Fresh { dirty: dirty }
                },
            };
            let doomed = plan == Plan::Replace || (!active && ns.is_some_and(|s| s.current.is_some()));
            if doomed && self.options.protect.contains(n) {
                return Err(ApplyError::Protected(n.clone()));
            }
            let w = self.work.get_mut(n).unwrap();
            w.plan = Some(plan);
            w.changed = effective;
            w.forced = forced && plan == Plan::Replace;
            let shown = if forced && plan == Plan::Replace {
                format!("{plan} (forced)")
            } else {
                plan.to_string()
            };
            self.log(Event::Planned {
                node: n.clone(),
                descriptor: def.descriptor.clone(),
                plan: shown,
            });
            self.ensure_deposed(n);
            self.touch(n);
            return Ok(());
        }
        let mut prepared = Vec::new();
        for item in items {
            let p = match item {
                Item::Plan(n) => return Err(ApplyError::Corrupt(format!("plan {n} is not an operation"))),
                Item::Act(n) => match self.work[n].plan {
                    Some(Plan::Update) => {
                        let def = self.work[n].def.clone();
                        let cur = self.state.current(n).cloned().ok_or_else(|| {
                            return ApplyError::Corrupt(format!("update of {n} without a current instance"));
                        })?;
                        let mut inputs = self.resolve_live(&def.inputs)?;
                        let schema = self.schema_for(&def.type_id).clone();
                        let expiring = self.expiring_refs(&def);
                        for (p, _) in inputs.leaves() {
                            if schema.input_policy(&p, &def.overrides) == ChangePolicy::Inert &&
                                !expiring.iter().any(|(q, _)| p.starts_with(q)) &&
                                let Some(v) = cur.inputs.at(&p) {
                                inputs.set(&p, v.clone());
                            }
                        }
                        let view = self.instance_view(&cur)?;
                        Prepared::Update {
                            n: n.clone(),
                            def: def,
                            cur: cur,
                            inputs: inputs,
                            view: view,
                        }
                    },
                    Some(Plan::Fresh { .. }) | Some(Plan::Replace) => {
                        let def = self.work[n].def.clone();
                        if self.work[n].creations >= MAX_CREATIONS {
                            return Err(ApplyError::Looping(n.clone(), MAX_CREATIONS));
                        }
                        let inputs = self.resolve_live(&def.inputs)?;
                        Prepared::Create {
                            n: n.clone(),
                            def: def,
                            inputs: inputs,
                        }
                    },
                    other => return Err(ApplyError::Corrupt(format!("act on {n} with plan {other:?}"))),
                },
                Item::Delete(n, i) => {
                    let i = *i;
                    if self.options.protect.contains(n) {
                        return Err(ApplyError::Protected(n.clone()));
                    }
                    let inst =
                        self
                            .state
                            .nodes
                            .get(n)
                            .and_then(|ns| ns.instance(i))
                            .cloned()
                            .ok_or_else(|| ApplyError::Corrupt(format!("delete of unknown instance {n}{i}")))?;
                    let params = self.resolve_live(&inst.def.delete_params)?;
                    let view = if self.dry() {
                        None
                    } else {
                        self.instance_view(&inst)?
                    };
                    Prepared::Delete {
                        n: n.clone(),
                        i: i,
                        inst: inst,
                        params: params,
                        view: view,
                    }
                },
                Item::Refresh(n, i) => {
                    let i = *i;
                    let inst =
                        self
                            .state
                            .nodes
                            .get(n)
                            .and_then(|ns| ns.instance(i))
                            .cloned()
                            .ok_or_else(|| ApplyError::Corrupt(format!("refresh of unknown instance {n}{i}")))?;
                    let Some(view) = self.instance_view(&inst)? else {
                        return Err(ApplyError::Corrupt(format!("{n}{i} holds unresolved values")));
                    };
                    Prepared::Refresh {
                        n: n.clone(),
                        i: i,
                        inst: inst,
                        view: view,
                    }
                },
            };
            prepared.push(p);
        }
        let registry = self.registry;
        let mut jobs: Vec<(Prepared, &dyn ResourceType, OpContext)> = Vec::new();
        for p in prepared {
            let type_id: &TypeId = match &p {
                Prepared::Create { def, .. } | Prepared::Update { def, .. } => &def.type_id,
                Prepared::Delete { inst, .. } | Prepared::Refresh { inst, .. } => &inst.def.type_id,
            };
            let ty = registry.get(type_id)?;
            let ctx = self.ctx(p.node());
            jobs.push((p, ty, ctx));
        }
        for (p, _, _) in &jobs {
            self.in_progress += 1;
            let (action, instance) = p.action();
            let n = p.node().clone();
            let d = self.descriptor(&n);
            self.log(Event::Started {
                node: n,
                descriptor: d,
                action: action,
                instance: instance,
            });
        }
        let dry = self.dry();
        let mut errors: Vec<(usize, ApplyError)> = Vec::new();
        if jobs.len() == 1 || self.options.parallelism <= 1 {
            for (i, (p, ty, ctx)) in jobs.into_iter().enumerate() {
                let r = call(&p, ty, &ctx, dry);
                if let Some(e) = self.complete(p, r)? {
                    errors.push((i, e));
                }
            }
        } else {
            std::thread::scope(|scope| -> Result<(), ApplyError> {
                let (tx, rx) = mpsc::channel();
                for (i, (p, ty, ctx)) in jobs.into_iter().enumerate() {
                    let tx = tx.clone();
                    scope.spawn(move || {
                        let r =
                            panic::catch_unwind(
                                AssertUnwindSafe(|| call(&p, ty, &ctx, dry)),
                            ).unwrap_or_else(|_| Err(OpError::Failed("operation panicked".into())));
                        _ = tx.send((i, p, r));
                    });
                }
                drop(tx);
                let mut held = Vec::new();
                for (i, p, r) in rx {
                    if dry {
                        held.push((i, p, r));
                    } else if let Some(e) = self.complete(p, r)? {
                        errors.push((i, e));
                    }
                }
                held.sort_by_key(|(i, _, _)| *i);
                for (i, p, r) in held {
                    if let Some(e) = self.complete(p, r)? {
                        errors.push((i, e));
                    }
                }
                return Ok(());
            })?;
        }
        return match errors.into_iter().min_by_key(|(i, _)| *i) {
            Some((_, e)) => Err(e),
            None => Ok(()),
        };
    }

    fn complete(&mut self, p: Prepared, r: Result<Outcome, OpError>) -> Result<Option<ApplyError>, ApplyError> {
        self.in_progress -= 1;
        match r {
            Ok(o) => match (p, o) {
                (Prepared::Create { n, def, inputs }, Outcome::Created(created)) => {
                    let n = &n;
                    let id = self.state.alloc();
                    let stored_inputs = self.strip_expiring_inputs(&def, inputs.clone());
                    let refs = self.held_refs(&def);
                    let outputs = self.schema_for(&def.type_id).strip_expiring(created.outputs.clone());
                    let inst = Instance {
                        id: id,
                        def: (*def).clone(),
                        inputs: stored_inputs.clone(),
                        outputs: outputs,
                        provider_state: created.provider_state,
                        refs: refs,
                        generation: 1,
                    };
                    self.live.insert(id, created.outputs);
                    self.index(n, &inst, true);
                    let ns = self.state.nodes.entry(n.clone()).or_insert_with(|| NodeState::new((*def).clone()));
                    ns.def = (*def).clone();
                    ns.last_inputs = Some(stored_inputs);
                    if let Some(stale) = ns.current.take() {
                        ns.previous.push(stale);
                    }
                    ns.current = Some(inst);
                    let w = self.work.get_mut(n).unwrap();
                    w.acted = true;
                    w.creations += 1;
                    let changes = w.changed.clone();
                    let replaces = w.deposed_now;
                    let forced = w.forced;
                    self.report.created += 1;
                    let shown = self.redact(&def, &inputs);
                    if self.dry() {
                        self.actions.push(Action::Create {
                            node: n.clone(),
                            descriptor: def.descriptor.clone(),
                            inputs: shown.clone(),
                            changes: changes,
                            replaces: replaces,
                            forced: forced,
                        });
                    }
                    self.log(Event::Created {
                        node: n.clone(),
                        descriptor: def.descriptor.clone(),
                        instance: id,
                        inputs: shown,
                    });
                    self.touch(n);
                },
                (Prepared::Update { n, def, cur, inputs, .. }, Outcome::Updated(created)) => {
                    let n = &n;
                    let schema = self.schema_for(&def.type_id).clone();
                    let stored_inputs = self.strip_expiring_inputs(&def, inputs.clone());
                    let refs = self.held_refs(&def);
                    let outputs = schema.strip_expiring(created.outputs.clone());
                    self.live.insert(cur.id, created.outputs);
                    self.index(n, &cur, false);
                    let ns = self.state.nodes.get_mut(n).unwrap();
                    ns.def = (*def).clone();
                    ns.last_inputs = Some(stored_inputs.clone());
                    let inst = ns.current.as_mut().unwrap();
                    inst.def = (*def).clone();
                    inst.inputs = stored_inputs;
                    inst.outputs = outputs;
                    inst.provider_state = created.provider_state;
                    inst.refs = refs;
                    inst.generation += 1;
                    let updated = inst.clone();
                    self.index(n, &updated, true);
                    let w = self.work.get_mut(n).unwrap();
                    w.acted = true;
                    let changes = w.changed.clone();
                    self.report.updated += 1;
                    let shown = self.redact(&def, &inputs);
                    if self.dry() {
                        self.actions.push(Action::Update {
                            node: n.clone(),
                            descriptor: def.descriptor.clone(),
                            instance: cur.id,
                            inputs: shown.clone(),
                            changes: changes,
                        });
                    }
                    self.log(Event::Updated {
                        node: n.clone(),
                        descriptor: def.descriptor.clone(),
                        instance: cur.id,
                        inputs: shown,
                    });
                    self.touch(n);
                },
                (Prepared::Update { n, def, .. }, Outcome::Escalate(why)) => {
                    if self.options.protect.contains(&n) {
                        return Ok(Some(ApplyError::Protected(n.clone())));
                    }
                    let w = self.work.get_mut(&n).unwrap();
                    w.plan = Some(Plan::Replace);
                    self.log(Event::Planned {
                        node: n.clone(),
                        descriptor: def.descriptor.clone(),
                        plan: format!("replace (provider: {why})"),
                    });
                    self.ensure_deposed(&n);
                    self.touch(&n);
                },
                (Prepared::Delete { n, i, inst, .. }, Outcome::Deleted) => {
                    let n = &n;
                    self.index(n, &inst, false);
                    let ns = self.state.nodes.get_mut(n).unwrap();
                    let was_current = ns.current.as_ref().is_some_and(|c| c.id == i);
                    ns.take_instance(i);
                    self.live.remove(&i);
                    self.report.deleted += 1;
                    let w = self.work.get_mut(n).unwrap();
                    if was_current && w.demanded && !w.wanted {
                        w.plan = None;
                        w.acted = false;
                        w.demanded = false;
                    }
                    let d = self.descriptor(n);
                    if self.dry() {
                        self.actions.push(Action::Delete {
                            node: n.clone(),
                            descriptor: d.clone(),
                            instance: i,
                        });
                    }
                    self.log(Event::Deleted {
                        node: n.clone(),
                        descriptor: d,
                        instance: i,
                    });
                    self.touch(n);
                },
                (Prepared::Refresh { n, i, inst, .. }, Outcome::Refreshed(observed)) => {
                    let n = &n;
                    self.refreshed.insert(i);
                    let d = self.descriptor(n);
                    let Some(obs) = observed else {
                        self.index(n, &inst, false);
                        self.state.nodes.get_mut(n).unwrap().take_instance(i);
                        self.refresh_report.vanished += 1;
                        self.log(Event::Vanished {
                            node: n.clone(),
                            descriptor: d,
                            instance: i,
                        });
                        self.touch(n);
                        return Ok(None);
                    };
                    let schema = self.schema_for(&inst.def.type_id).clone();
                    let inputs = self.strip_expiring_inputs(&inst.def, Value::from(obs.inputs));
                    let live = Value::from(obs.outputs);
                    let outputs = schema.strip_expiring(live.clone());
                    let drifted =
                        self.blank_expiring(&inst.def, inputs.clone()) !=
                            self.blank_expiring(&inst.def, inst.inputs.clone()) ||
                            outputs != inst.outputs;
                    self.live.insert(i, live);
                    let ns = self.state.nodes.get_mut(n).unwrap();
                    let is_current = ns.current.as_ref().is_some_and(|c| c.id == i);
                    if is_current {
                        ns.last_inputs = Some(inputs.clone());
                    }
                    let stored = ns.instance_mut(i).unwrap();
                    stored.inputs = inputs;
                    stored.outputs = outputs;
                    stored.provider_state = Value::from(obs.provider_state);
                    self.refresh_report.refreshed += 1;
                    if drifted {
                        self.refresh_report.drifted += 1;
                    }
                    self.log(Event::Refreshed {
                        node: n.clone(),
                        descriptor: d,
                        instance: i,
                        drifted: drifted,
                    });
                    self.touch(n);
                },
                (p, o) => {
                    return Err(
                        ApplyError::Corrupt(format!("{} returned an outcome of another kind: {o:?}", p.node())),
                    );
                },
            },
            Err(e) => {
                let (action, instance) = p.action();
                let n = p.node().clone();
                self.log(Event::Failed {
                    node: n.clone(),
                    descriptor: self.descriptor(&n),
                    action: action,
                    instance: instance,
                    error: e.to_string(),
                });
                return Ok(Some(self.op_err(&n, action, e)));
            },
        }
        return Ok(None);
    }

    fn holds_deposed(&self, reader: &NodeId, target: &NodeId) -> bool {
        let Some(deposed) = self.work[target].deposed_now else {
            return false;
        };
        return self.state.current(reader).is_some_and(|cur| {
            return cur.refs.iter().any(|r| r.strong && &r.node == target && r.instance == Some(deposed));
        });
    }

    fn blockers(&mut self, item: &Item) -> Vec<Item> {
        let mut out = Vec::new();
        match item {
            Item::Plan(n) => {
                let def = self.work[n].def.clone();
                let active = self.work[n].active();
                let schema = self.schema_for(&def.type_id).clone();
                for (path, r) in def.inputs.refs() {
                    let t = &self.work[&r.node];
                    let (t_plan, t_acted) = (t.plan, t.acted);
                    let inert = schema.input_policy(&path, &def.overrides) == ChangePolicy::Inert;
                    let expiring = self.schema_for(&t.def.type_id).target_expiring(&r.target);
                    let Some(t_plan) = t_plan else {
                        out.push(Item::Plan(r.node.clone()));
                        continue;
                    };
                    if !active || inert {
                        continue;
                    }
                    if t_plan.acts() && !t_acted {
                        if !self.holds_deposed(n, &r.node) {
                            self.ref_blockers(&r.node, &mut out);
                        }
                    } else if expiring {
                        self.ref_blockers(&r.node, &mut out);
                    }
                }
            },
            Item::Act(n) => {
                let def = self.work[n].def.clone();
                for (_, r) in def.inputs.refs() {
                    self.ref_blockers(&r.node, &mut out);
                }
                for (_, r) in def.delete_params.refs() {
                    if !r.weak {
                        self.ref_blockers(&r.node, &mut out);
                    }
                }
                for e in &def.edges {
                    if e.after == EventRef::Node(n.clone()) {
                        self.before_blockers(&e.before, &mut out);
                    }
                }
            },
            Item::Delete(n, i) => {
                let dbc = self.work[n].def.is_delete_before_create();
                let holders: Vec<(NodeId, InstanceId)> =
                    self.held.get(&(n.clone(), *i)).map(|s| s.iter().cloned().collect()).unwrap_or_default();
                for (hn, hi) in holders {
                    let hw = &self.work[&hn];
                    match hw.plan {
                        None => out.push(Item::Plan(hn.clone())),
                        Some(plan) => {
                            let is_current = self.state.current(&hn).is_some_and(|c| c.id == hi);
                            if !is_current || !hw.wanted {
                                out.push(Item::Delete(hn.clone(), hi));
                            } else if plan == Plan::Update && !hw.acted && !dbc {
                                out.push(Item::Act(hn.clone()));
                            }
                        },
                    }
                }
                let w = &self.work[n];
                let is_start = w.start_current == Some(*i);
                let ns = &self.state.nodes[n];
                let is_prev = ns.previous.iter().any(|p| p.id == *i);
                let def = w.def.clone();
                for e in &def.edges {
                    let matches = match &e.after {
                        EventRef::Delete(_) => is_start,
                        EventRef::PreviousDelete(_) => is_prev,
                        EventRef::Node(_) => false,
                    };
                    if matches {
                        self.before_blockers(&e.before, &mut out);
                    }
                }
                let inst_def = self.state.nodes[n].instance(*i).map(|x| x.def.clone());
                if let Some(d) = inst_def {
                    for (_, r) in d.delete_params.refs() {
                        self.ref_blockers(&r.node, &mut out);
                    }
                    for (_, r) in self.expiring_refs(&d) {
                        self.ref_blockers(&r.node, &mut out);
                    }
                }
            },
            Item::Refresh(n, i) => {
                let inst_def = self.state.nodes[n].instance(*i).map(|x| x.def.clone());
                if let Some(d) = inst_def {
                    for (_, r) in self.expiring_refs(&d) {
                        self.ref_blockers(&r.node, &mut out);
                    }
                }
            },
        }
        out.sort();
        out.dedup();
        return out;
    }

    fn ref_blockers(&mut self, t: &NodeId, out: &mut Vec<Item>) {
        let w = self.work.get_mut(t).expect("referenced nodes are known");
        if !w.active() {
            w.demanded = true;
            if !w.acted {
                w.plan = None;
                w.changed.clear();
                w.forced = false;
            }
            self.demands += 1;
            let d = w.def.descriptor.clone();
            self.log(Event::Demanded {
                node: t.clone(),
                descriptor: d,
            });
            self.ensure_deposed(t);
            self.touch(t);
        }
        let w = &self.work[t];
        match w.plan {
            None => {
                out.push(Item::Plan(t.clone()));
                return;
            },
            Some(Plan::Clean) => { },
            Some(_) if !w.acted => {
                out.push(Item::Act(t.clone()));
                return;
            },
            Some(_) => { },
        }
        let Some(cur) = self.state.current(t) else {
            return;
        };
        if self.live.contains_key(&cur.id) || !self.schema_for(&cur.def.type_id).has_expiring_outputs() {
            return;
        }
        let def = cur.def.clone();
        for (_, r) in self.expiring_refs(&def) {
            self.ref_blockers(&r.node, out);
        }
    }

    fn before_blockers(&mut self, ev: &EventRef, out: &mut Vec<Item>) {
        let m = ev.node().clone();
        let Some(w) = self.work.get(&m) else {
            return
        };
        if w.plan.is_none() {
            out.push(Item::Plan(m));
            return;
        }
        match ev {
            EventRef::Node(_) => {
                if w.plan != Some(Plan::Clean) && w.active() && !w.acted {
                    out.push(Item::Act(m));
                }
            },
            EventRef::Delete(_) => {
                if let Some(sc) = w.start_current {
                    let live = self.state.nodes.get(&m).is_some_and(|ns| ns.instance(sc).is_some());
                    if live && (w.deposed_now == Some(sc) || !w.wanted) {
                        out.push(Item::Delete(m, sc));
                    }
                }
            },
            EventRef::PreviousDelete(_) => {
                if let Some(ns) = self.state.nodes.get(&m) {
                    for p in &ns.previous {
                        out.push(Item::Delete(m.clone(), p.id));
                    }
                }
            },
        }
    }

    fn ensure_deposed(&mut self, n: &NodeId) {
        let w = &self.work[n];
        if !w.active() || w.plan != Some(Plan::Replace) || w.deposed_now.is_some() || w.acted {
            return;
        }
        let Some(ns) = self.state.nodes.get_mut(n) else {
            return;
        };
        if let Some(id) = ns.depose() {
            let d = w.def.descriptor.clone();
            self.work.get_mut(n).unwrap().deposed_now = Some(id);
            self.log(Event::Deposed {
                node: n.clone(),
                descriptor: d,
                instance: id,
            });
            self.touch(n);
        }
    }

    fn partial(
        &self,
        expr: &Expr,
        prefix: &mut Path,
        pre: &BTreeMap<Path, Option<Value>>,
    ) -> Result<Partial, ApplyError> {
        return Ok(match expr {
            Expr::Lit(v) => Partial::Known(v.clone()),
            Expr::List(items) => Partial::List(items.iter().enumerate().map(|(i, e)| {
                prefix.0.push(Seg::Index(i));
                let p = self.partial(e, prefix, pre);
                prefix.0.pop();
                return p;
            }).collect::<Result<_, _>>()?),
            Expr::Map(m) => Partial::Map(m.iter().map(|(k, e)| {
                prefix.0.push(Seg::Key(k.clone()));
                let p = self.partial(e, prefix, pre);
                prefix.0.pop();
                return p.map(|p| (k.clone(), p));
            }).collect::<Result<_, _>>()?),
            Expr::Ref(r) => {
                match pre.get(prefix) {
                    Some(Some(v)) => return Ok(Partial::Known(v.clone())),
                    Some(None) => return Ok(Partial::Unknown),
                    None => { },
                }
                let Some(w) = self.work.get(&r.node) else {
                    return Ok(Partial::Unknown);
                };
                if self.schema_for(&w.def.type_id).target_expiring(&r.target) {
                    return Ok(match w.plan {
                        Some(Plan::Fresh { dirty: false }) if !w.acted => Partial::Skip,
                        _ => Partial::Unknown,
                    });
                }
                let settled = || -> Result<Partial, ApplyError> {
                    let Some(c) = self.state.current(&r.node) else {
                        return Ok(Partial::Unknown);
                    };
                    let path = match &r.target {
                        Target::Generation => return Ok(Partial::Known(Value::from(c.generation))),
                        Target::Output(p) => p,
                    };
                    return match c.outputs.marker_on_path(path) {
                        Some(m) if m.is_unknown() => Ok(Partial::Unknown),
                        Some(m) if c.outputs.at(path) == Some(m) => Ok(Partial::Known(m.clone())),
                        Some(_) => Ok(Partial::Unknown),
                        None => match c.outputs.at(path) {
                            Some(v) => Ok(Partial::Known(v.clone())),
                            None => Err(ApplyError::OutputMissing {
                                node: r.node.clone(),
                                path: path.clone(),
                            }),
                        },
                    };
                };
                match w.plan {
                    None => Partial::Unknown,
                    Some(Plan::Clean) => settled()?,
                    Some(Plan::Fresh { dirty }) => {
                        if w.acted {
                            settled()?
                        } else if dirty {
                            Partial::Unknown
                        } else {
                            Partial::Skip
                        }
                    },
                    Some(Plan::Update) | Some(Plan::Replace) => {
                        if w.acted {
                            settled()?
                        } else {
                            Partial::Unknown
                        }
                    },
                }
            },
        });
    }

    fn classify(&self, def: &NodeDef, changed: &[Change]) -> Option<ChangePolicy> {
        let schema = self.schema_for(&def.type_id);
        return changed
            .iter()
            .map(|c| schema.input_policy(&c.path, &def.overrides))
            .filter(|p| *p != ChangePolicy::Inert)
            .max();
    }

    fn expiring_refs(&self, def: &NodeDef) -> Vec<(Path, Reference)> {
        return def.inputs.refs().into_iter().filter(|(_, r)| {
            return self
                .work
                .get(&r.node)
                .is_some_and(|w| self.schema_for(&w.def.type_id).target_expiring(&r.target));
        }).map(|(p, r)| (p, r.clone())).collect();
    }

    fn strip_expiring_inputs(&self, def: &NodeDef, mut inputs: Value) -> Value {
        for (p, _) in self.expiring_refs(def) {
            let marker = match inputs.at(&p) {
                Some(v) if v.is_marker() => v.clone(),
                Some(v) => Value::Expired(salted_hash(&self.salt, v)),
                None => Value::Expired(salted_hash(&self.salt, &Value::Null)),
            };
            inputs.set(&p, marker);
        }
        return inputs;
    }

    fn blank_expiring(&self, def: &NodeDef, mut inputs: Value) -> Value {
        for (p, _) in self.expiring_refs(def) {
            inputs.set(&p, Value::Null);
        }
        return inputs;
    }

    fn resolve_live(&mut self, expr: &Expr) -> Result<Value, ApplyError> {
        return Ok(match expr {
            Expr::Lit(v) => v.clone(),
            Expr::List(items) => Value::Array(
                items.iter().map(|e| self.resolve_live(e)).collect::<Result<_, _>>()?,
            ),
            Expr::Map(m) => {
                let mut out = BTreeMap::new();
                for (k, e) in m {
                    out.insert(k.clone(), self.resolve_live(e)?);
                }
                Value::Object(out)
            },
            Expr::Ref(r) => {
                let t = &r.node;
                let cur = self.state.current(t).cloned().ok_or_else(|| {
                    return ApplyError::Corrupt(format!("{t} has no current instance to read"));
                })?;
                let path = match &r.target {
                    Target::Generation => return Ok(Value::from(cur.generation)),
                    Target::Output(p) => p,
                };
                let outs = match self.live.get(&cur.id) {
                    Some(v) => v.clone(),
                    None => {
                        let expiring = self.schema_for(&cur.def.type_id).has_expiring_outputs();
                        let v = match self.instance_view(&cur)? {
                            Some(view) if expiring => {
                                let ty = self.registry.get(&cur.def.type_id)?;
                                Value::from(
                                    ty.fetch(&self.ctx(t), &view).map_err(|e| self.op_err(t, Op::Fetch, e))?,
                                )
                            },
                            _ => cur.outputs.clone(),
                        };
                        self.live.insert(cur.id, v.clone());
                        v
                    },
                };
                if self.dry() && outs.marker_on_path(path).is_some() {
                    return Ok(Value::Unknown);
                }
                match outs.at(path).cloned() {
                    Some(v) => v,
                    None if self.dry() => Value::Unknown,
                    None => {
                        return Err(ApplyError::OutputMissing {
                            node: r.node.clone(),
                            path: path.clone(),
                        });
                    },
                }
            },
        });
    }

    fn instance_view(&mut self, inst: &Instance) -> Result<Option<InstanceView>, ApplyError> {
        let mut inputs = inst.inputs.clone();
        for (p, r) in self.expiring_refs(&inst.def) {
            let v = self.resolve_live(&Expr::Ref(r))?;
            inputs.set(&p, v);
        }
        let view = inputs.to_json().zip(inst.outputs.to_json()).zip(inst.provider_state.to_json());
        return match view {
            Some(((inputs, outputs), provider_state)) => Ok(Some(InstanceView {
                id: inst.id,
                inputs: inputs,
                outputs: outputs,
                provider_state: provider_state,
            })),
            None if self.dry() => Ok(None),
            None => Err(ApplyError::Corrupt(format!("{}{} holds unresolved values", inst.def.id, inst.id))),
        };
    }

    fn held_refs(&self, def: &NodeDef) -> Vec<HeldRef> {
        let mut out: Vec<HeldRef> = Vec::new();
        let mut push = |h: HeldRef| {
            if !out.contains(&h) {
                out.push(h);
            }
        };
        for (_, r) in def.inputs.refs() {
            push(HeldRef {
                node: r.node.clone(),
                instance: self.state.current(&r.node).map(|c| c.id),
                strong: !r.weak,
            });
        }
        for (_, r) in def.delete_params.refs() {
            let instance = if r.weak {
                None
            } else {
                self.state.current(&r.node).map(|c| c.id)
            };
            push(HeldRef {
                node: r.node.clone(),
                instance: instance,
                strong: !r.weak,
            });
        }
        return out;
    }

    fn redact(&self, def: &NodeDef, inputs: &Value) -> Value {
        let mut out = inputs.clone();
        for (p, v) in inputs.leaves() {
            if self.sensitive_at(def, &p) && !v.is_marker() {
                out.set(&p, Value::String("<redacted>".into()));
            }
        }
        return out;
    }

    fn sensitive_at(&self, def: &NodeDef, p: &Path) -> bool {
        if self.schema_for(&def.type_id).input_sensitive(p, &def.overrides) {
            return true;
        }
        return def.inputs.refs().iter().any(|(rp, r)| {
            return (p.starts_with(rp) || rp.starts_with(p)) && self.work.get(&r.node).is_some_and(|w| {
                return self.schema_for(&w.def.type_id).target_sensitive(&r.target);
            });
        });
    }

    fn op_err(&self, n: &NodeId, action: Op, source: OpError) -> ApplyError {
        return ApplyError::Op {
            node: n.clone(),
            descriptor: self.descriptor(n),
            action: action,
            source: source,
        };
    }

    fn rollback_deposed(&mut self) {
        let candidates: Vec<(NodeId, InstanceId)> =
            self
                .work
                .iter()
                .filter(|(_, w)| !w.acted)
                .filter_map(|(n, w)| w.deposed_now.map(|i| (n.clone(), i)))
                .collect();
        for (n, i) in candidates {
            let Some(ns) = self.state.nodes.get_mut(&n) else {
                continue;
            };
            if ns.current.is_some() {
                continue;
            }
            if let Some(inst) = ns.take_instance(i) {
                ns.current = Some(inst);
                self.work.get_mut(&n).unwrap().deposed_now = None;
                let d = self.descriptor(&n);
                self.log(Event::Restored {
                    node: n,
                    descriptor: d,
                    instance: i,
                });
            }
        }
    }

    fn finalize(&mut self) -> Result<(), ApplyError> {
        for (id, def) in &self.graph.nodes {
            let plan = self.work[id].plan;
            let refs = self.held_refs(def);
            if let Some(ns) = self.state.nodes.get_mut(id) {
                ns.def = def.clone();
                if plan == Some(Plan::Clean) && let Some(cur) = ns.current.as_mut() {
                    cur.def = def.clone();
                    cur.refs = refs;
                }
            }
        }
        let mut live: BTreeSet<NodeId> =
            self
                .state
                .nodes
                .iter()
                .filter(|(id, ns)| ns.has_instances() || self.graph.nodes.contains_key(*id))
                .map(|(id, _)| id.clone())
                .collect();
        let mut stack: Vec<NodeId> = live.iter().cloned().collect();
        while let Some(id) = stack.pop() {
            let Some(ns) = self.state.nodes.get(&id) else {
                continue;
            };
            let mut defs: Vec<&NodeDef> = vec![&ns.def];
            defs.extend(ns.instances().map(|i| &i.def));
            for d in defs {
                for expr in [&d.inputs, &d.delete_params] {
                    for t in expr.ref_nodes() {
                        if live.insert(t.clone()) {
                            stack.push(t);
                        }
                    }
                }
            }
        }
        let dead: Vec<NodeId> = self.state.nodes.keys().filter(|id| !live.contains(id)).cloned().collect();
        for id in dead {
            let ns = self.state.nodes.remove(&id).unwrap();
            self.report.forgotten += 1;
            if self.dry() {
                self.actions.push(Action::Forget {
                    node: id.clone(),
                    descriptor: ns.def.descriptor.clone(),
                });
            }
            self.log(Event::Forgot {
                node: id,
                descriptor: ns.def.descriptor,
            });
        }
        return Ok(());
    }
}

enum Scan {
    Run(Vec<Item>),
    Rescan,
    Nothing,
}

#[allow(clippy::large_enum_variant)]
enum Prepared {
    Create {
        n: NodeId,
        def: Arc<NodeDef>,
        inputs: Value,
    },
    Update {
        n: NodeId,
        def: Arc<NodeDef>,
        cur: Instance,
        inputs: Value,
        view: Option<InstanceView>,
    },
    Delete {
        n: NodeId,
        i: InstanceId,
        inst: Instance,
        params: Value,
        view: Option<InstanceView>,
    },
    Refresh {
        n: NodeId,
        i: InstanceId,
        inst: Instance,
        view: InstanceView,
    },
}

impl Prepared {
    fn node(&self) -> &NodeId {
        return match self {
            Prepared::Create { n, .. } |
            Prepared::Update { n, .. } |
            Prepared::Delete { n, .. } |
            Prepared::Refresh { n, .. } => n,
        };
    }

    fn action(&self) -> (Op, Option<InstanceId>) {
        return match self {
            Prepared::Create { .. } => (Op::Create, None),
            Prepared::Update { cur, .. } => (Op::Update, Some(cur.id)),
            Prepared::Delete { i, .. } => (Op::Delete, Some(*i)),
            Prepared::Refresh { i, .. } => (Op::Refresh, Some(*i)),
        };
    }
}

#[derive(Debug)]
enum Outcome {
    Created(Created),
    Updated(Created),
    Escalate(String),
    Deleted,
    Refreshed(Option<Observed>),
}

pub fn mirror_outputs(prior: &Value, inputs: &Value) -> Value {
    let mut outs = prior.clone();
    for (p, v) in inputs.leaves() {
        if prior.at(&p).is_some() {
            outs.set(&p, v);
        }
    }
    return outs;
}

fn unresolved() -> OpError {
    return OpError::Failed("inputs hold unresolved values".into());
}

fn call(p: &Prepared, ty: &dyn ResourceType, ctx: &OpContext, dry: bool) -> Result<Outcome, OpError> {
    return match p {
        Prepared::Create { inputs, .. } => {
            let Some(json) = inputs.to_json() else {
                if dry {
                    return Ok(Outcome::Created(Created {
                        outputs: Value::Unknown,
                        provider_state: Value::Null,
                    }));
                }
                return Err(unresolved());
            };
            ty.create(ctx, &json).map(Outcome::Created)
        },
        Prepared::Update { cur, inputs, view, .. } => {
            let (Some(json), Some(view)) = (inputs.to_json(), view) else {
                if dry {
                    return Ok(Outcome::Updated(Created {
                        outputs: mirror_outputs(&cur.outputs, inputs),
                        provider_state: cur.provider_state.clone(),
                    }));
                }
                return Err(unresolved());
            };
            match ty.update(ctx, view, &json) {
                Ok(c) => Ok(Outcome::Updated(c)),
                Err(OpError::RequiresReplace(why)) => Ok(Outcome::Escalate(why)),
                Err(e) => Err(e),
            }
        },
        Prepared::Delete { params, view, .. } => {
            if let Some(view) = view {
                ty.delete(ctx, view, &params.to_json().ok_or_else(unresolved)?)?;
            }
            Ok(Outcome::Deleted)
        },
        Prepared::Refresh { view, .. } => ty.refresh(ctx, view).map(Outcome::Refreshed),
    };
}

fn change(path: &Path, before: Option<&Value>, after: Option<Value>) -> Change {
    return Change {
        path: path.clone(),
        before: before.cloned(),
        after: after,
        sensitive: false,
    };
}

fn partial_value(p: &Partial) -> Value {
    return match p {
        Partial::Known(v) => v.clone(),
        Partial::Unknown | Partial::Skip => Value::Unknown,
        Partial::List(items) => Value::Array(items.iter().map(partial_value).collect()),
        Partial::Map(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), partial_value(v))).collect()),
    };
}

struct Salts<'a> {
    red: Option<&'a Redaction>,
    salt: &'a str,
}

impl Salts<'_> {
    fn same_expired(&self, marker: &Value, v: &Value) -> bool {
        let Some(h) = marker.expired() else {
            return false;
        };
        return v.expired() == Some(h) || salted_hash(self.salt, v) == *h;
    }

    fn same_redacted(&self, marker: &Value, v: &Value) -> bool {
        if v.redacted().is_some() {
            return marker.redacted() == v.redacted();
        }
        return self.red.is_some_and(|r| r.matches(marker, v));
    }
}

enum Align {
    Pair(Option<usize>, Option<usize>),
}

fn align(n: usize, m: usize, eq: impl Fn(usize, usize) -> bool) -> Vec<Align> {
    let mut lcs = vec![
        vec![
            0usize;
            m + 1
        ];
        n + 1
    ];
    for i in (0 .. n).rev() {
        for j in (0 .. m).rev() {
            lcs[i][j] = if eq(i, j) {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut out = Vec::new();
    let mut removed: Vec<usize> = Vec::new();
    let mut inserted: Vec<usize> = Vec::new();
    let flush = |removed: &mut Vec<usize>, inserted: &mut Vec<usize>, out: &mut Vec<Align>| {
        let pairs = removed.len().min(inserted.len());
        for k in 0 .. pairs {
            out.push(Align::Pair(Some(removed[k]), Some(inserted[k])));
        }
        for &i in &removed[pairs..] {
            out.push(Align::Pair(Some(i), None));
        }
        for &j in &inserted[pairs..] {
            out.push(Align::Pair(None, Some(j)));
        }
        removed.clear();
        inserted.clear();
    };
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if eq(i, j) {
            flush(&mut removed, &mut inserted, &mut out);
            out.push(Align::Pair(Some(i), Some(j)));
            i += 1;
            j += 1;
        } else if lcs[i + 1][j] >= lcs[i][j + 1] {
            removed.push(i);
            i += 1;
        } else {
            inserted.push(j);
            j += 1;
        }
    }
    removed.extend(i .. n);
    inserted.extend(j .. m);
    flush(&mut removed, &mut inserted, &mut out);
    return out;
}

fn diff(salts: &Salts, stored: Option<&Value>, new: &Partial, path: &mut Path, out: &mut Vec<Change>) {
    if let Some(s) = stored && s.redacted().is_some() {
        let same = match fully_known(new) {
            Some(v) => salts.same_redacted(s, &v),
            None => false,
        };
        if !same {
            out.push(change(path, stored, Some(partial_value(new))));
        }
        return;
    }
    if let Some(s) = stored && s.expired().is_some() {
        if matches!(new, Partial::Skip) {
            return;
        }
        let same = match fully_known(new) {
            Some(v) => salts.same_expired(s, &v),
            None => false,
        };
        if !same {
            out.push(change(path, stored, Some(partial_value(new))));
        }
        return;
    }
    match new {
        Partial::Skip => { },
        Partial::Unknown => out.push(change(path, stored, Some(Value::Unknown))),
        Partial::Known(v) => match stored {
            Some(s) => diff_json(salts, s, v, path, out),
            None => out.push(change(path, None, Some(v.clone()))),
        },
        Partial::List(items) => match stored {
            Some(Value::Array(a)) if a.len() == items.len() => {
                for (i, item) in items.iter().enumerate() {
                    path.0.push(Seg::Index(i));
                    diff(salts, a.get(i), item, path, out);
                    path.0.pop();
                }
            },
            Some(Value::Array(a)) => {
                let known: Vec<Option<Value>> = items.iter().map(fully_known).collect();
                for al in align(a.len(), items.len(), |i, j| known[j].as_ref() == Some(&a[i])) {
                    match al {
                        Align::Pair(Some(i), Some(j)) => {
                            path.0.push(Seg::Index(j));
                            diff(salts, Some(&a[i]), &items[j], path, out);
                            path.0.pop();
                        },
                        Align::Pair(Some(i), None) => {
                            path.0.push(Seg::Index(i));
                            out.push(change(path, Some(&a[i]), None));
                            path.0.pop();
                        },
                        Align::Pair(None, Some(j)) => {
                            path.0.push(Seg::Index(j));
                            out.push(change(path, None, Some(partial_value(&items[j]))));
                            path.0.pop();
                        },
                        Align::Pair(None, None) => { },
                    }
                }
            },
            _ => out.push(change(path, stored, Some(partial_value(new)))),
        },
        Partial::Map(m) => match stored {
            Some(Value::Object(o)) => {
                for (k, item) in m {
                    path.0.push(Seg::Key(k.clone()));
                    diff(salts, o.get(k), item, path, out);
                    path.0.pop();
                }
                for (k, v) in o.iter().filter(|(k, _)| !m.contains_key(*k)) {
                    path.0.push(Seg::Key(k.clone()));
                    out.push(change(path, Some(v), None));
                    path.0.pop();
                }
            },
            _ => out.push(change(path, stored, Some(partial_value(new)))),
        },
    }
}

fn fully_known(p: &Partial) -> Option<Value> {
    return match p {
        Partial::Known(v) => Some(v.clone()),
        Partial::Unknown | Partial::Skip => None,
        Partial::List(items) => items.iter().map(fully_known).collect::<Option<Vec<_>>>().map(Value::Array),
        Partial::Map(m) => {
            let mut out = BTreeMap::new();
            for (k, v) in m {
                out.insert(k.clone(), fully_known(v)?);
            }
            Some(Value::Object(out))
        },
    };
}

fn diff_json(salts: &Salts, a: &Value, b: &Value, path: &mut Path, out: &mut Vec<Change>) {
    if a.redacted().is_some() {
        if !salts.same_redacted(a, b) {
            out.push(change(path, Some(a), Some(b.clone())));
        }
        return;
    }
    if a.expired().is_some() {
        if !salts.same_expired(a, b) {
            out.push(change(path, Some(a), Some(b.clone())));
        }
        return;
    }
    if b.is_unknown() {
        out.push(change(path, Some(a), Some(b.clone())));
        return;
    }
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, vb) in y {
                path.0.push(Seg::Key(k.clone()));
                match x.get(k) {
                    Some(va) => diff_json(salts, va, vb, path, out),
                    None => out.push(change(path, None, Some(vb.clone()))),
                }
                path.0.pop();
            }
            for (k, va) in x.iter().filter(|(k, _)| !y.contains_key(*k)) {
                path.0.push(Seg::Key(k.clone()));
                out.push(change(path, Some(va), None));
                path.0.pop();
            }
        },
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (va, vb)) in x.iter().zip(y).enumerate() {
                path.0.push(Seg::Index(i));
                diff_json(salts, va, vb, path, out);
                path.0.pop();
            }
        },
        (Value::Array(x), Value::Array(y)) => {
            for al in align(x.len(), y.len(), |i, j| x[i] == y[j]) {
                match al {
                    Align::Pair(Some(i), Some(j)) => {
                        path.0.push(Seg::Index(j));
                        diff_json(salts, &x[i], &y[j], path, out);
                        path.0.pop();
                    },
                    Align::Pair(Some(i), None) => {
                        path.0.push(Seg::Index(i));
                        out.push(change(path, Some(&x[i]), None));
                        path.0.pop();
                    },
                    Align::Pair(None, Some(j)) => {
                        path.0.push(Seg::Index(j));
                        out.push(change(path, None, Some(y[j].clone())));
                        path.0.pop();
                    },
                    Align::Pair(None, None) => { },
                }
            }
        },
        _ => {
            if a != b {
                out.push(change(path, Some(a), Some(b.clone())));
            }
        },
    }
}
