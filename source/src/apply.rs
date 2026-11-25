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
use std::sync::mpsc;
use crate::error::{
    ApplyError,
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
    Json,
    Path,
    Reference,
    contains_unknown,
    is_unknown,
    json_get,
    json_leaves,
    json_set,
    json_set_pattern,
    marker_on_path,
    path_str,
    redacted_hash,
    unknown,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub created: usize,
    pub updated: usize,
    pub deleted: usize,
    pub forgotten: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub parallelism: usize,
    pub replace: BTreeSet<NodeId>,
    pub log: Log,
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

    fn validate(&self, graph: &ValidGraph) -> Result<(), ApplyError> {
        for n in &self.replace {
            if !graph.nodes.contains_key(n) {
                return Err(ApplyError::Invalid(format!("replace names {n}, which is not in the graph")));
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

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Seg {
    Key(String),
    Index(usize),
}

impl fmt::Display for Seg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return match self {
            Seg::Key(k) => f.write_str(k),
            Seg::Index(i) => write!(f, "{i}"),
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: Vec<Seg>,
    pub before: Option<Json>,
    pub after: Option<Json>,
    pub sensitive: bool,
}

impl Change {
    pub fn field(&self) -> Path {
        return self.path.iter().map(Seg::to_string).collect();
    }
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn side(v: &Option<Json>) -> String {
            return match v {
                Some(v) => v.to_string(),
                None => "(none)".to_string(),
            };
        }

        if self.path.is_empty() {
            f.write_str("<root>")?;
        } else {
            f.write_str(&path_str(&self.field()))?;
        }
        return write!(f, ": {} -> {}", side(&self.before), side(&self.after));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Create {
        node: NodeId,
        descriptor: String,
        inputs: Json,
        changes: Vec<Change>,
        replaces: Option<InstanceId>,
        forced: bool,
    },
    Update {
        node: NodeId,
        descriptor: String,
        instance: InstanceId,
        inputs: Json,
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
    options.validate(graph)?;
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
    options.validate(graph)?;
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
    let empty = ValidGraph {
        root: Vec::new(),
        nodes: BTreeMap::new(),
        wanted: BTreeSet::new(),
    };
    let mut engine = Engine::new(Mode::Refresh, &empty, state, registry, options)?;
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
    def: NodeDef,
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
    Known(Json),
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
    schemas: HashMap<String, Schema>,
    work: BTreeMap<NodeId, Work>,
    live: HashMap<InstanceId, Json>,
    demands: u64,
    redaction: Option<Redaction>,
    refreshed: BTreeSet<InstanceId>,
    report: Report,
    refresh_report: RefreshReport,
    actions: Vec<Action>,
}

impl<'a> Engine<'a> {
    fn new(
        mode: Mode,
        graph: &'a ValidGraph,
        state: &'a mut State,
        registry: &'a Registry,
        options: &'a Options,
    ) -> Result<Engine<'a>, ApplyError> {
        let mut schemas: HashMap<String, Schema> = HashMap::new();
        let mut want_schema = |type_id: &str| -> Result<(), ApplyError> {
            if !schemas.contains_key(type_id) {
                schemas.insert(type_id.to_string(), registry.get(type_id)?.schema());
            }
            return Ok(());
        };
        let mut work = BTreeMap::new();
        for (id, def) in &graph.nodes {
            want_schema(&def.type_id)?;
            let ns = state.nodes.get(id);
            work.insert(id.clone(), Work {
                def: def.clone(),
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
                def: ns.def.clone(),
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
        for (id, ns) in &state.nodes {
            check(id, &ns.def)?;
            for inst in ns.instances() {
                check(id, &inst.def)?;
            }
        }
        let redaction = state.redaction.clone();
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
            refreshed: BTreeSet::new(),
            report: Report::default(),
            refresh_report: RefreshReport::default(),
            actions: Vec::new(),
        });
    }

    fn schema_for(&self, type_id: &str) -> &Schema {
        return self.schemas.get(type_id).expect("schemas are collected at start");
    }

    fn descriptor(&self, n: &NodeId) -> String {
        return self.work.get(n).map(|w| w.def.descriptor.clone()).unwrap_or_default();
    }

    fn ctx(&self, n: &NodeId) -> OpContext {
        return OpContext {
            node: n.clone(),
            descriptor: self.descriptor(n),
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

    fn run(&mut self) -> Result<(), ApplyError> {
        loop {
            let pending = {
                let mut out = Vec::new();
                for (n, w) in &self.work {
                    match w.plan {
                        None => out.push(Item::Plan(n.clone())),
                        Some(Plan::Clean) => { },
                        Some(_) if w.active() && !w.acted => out.push(Item::Act(n.clone())),
                        Some(_) => { },
                    }
                    let Some(ns) = self.state.nodes.get(n) else {
                        continue;
                    };
                    if self.mode == Mode::Refresh {
                        for i in ns.instances() {
                            if !self.refreshed.contains(&i.id) && !self.live.contains_key(&i.id) {
                                out.push(Item::Refresh(n.clone(), i.id));
                            }
                        }
                        continue;
                    }
                    for p in &ns.previous {
                        out.push(Item::Delete(n.clone(), p.id));
                    }
                    if let Some(c) = &ns.current && !w.active() {
                        out.push(Item::Delete(n.clone(), c.id));
                    }
                }
                out
            };
            match self.ready_batch(&pending) {
                Scan::Run(batch) => {
                    self.run_batch(&batch)?;
                    continue;
                },
                Scan::Rescan => continue,
                Scan::Nothing => { },
            }
            let gc = {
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
                out
            };
            match self.ready_batch(&gc) {
                Scan::Run(batch) => {
                    self.run_batch(&batch)?;
                    continue;
                },
                Scan::Rescan => continue,
                Scan::Nothing => { },
            }
            if pending.is_empty() && gc.is_empty() {
                return Ok(());
            }
            let mut all = pending;
            all.extend(gc);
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
            let _ = self.mode;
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

    fn ready_batch(&mut self, items: &[Item]) -> Scan {
        let demands = self.demands;
        let limit = self.options.parallelism.max(1);
        let mut batch = Vec::new();
        for item in items {
            if !self.blockers(item).is_empty() {
                continue;
            }
            if self.demands != demands {
                return Scan::Rescan;
            }
            if matches!(item, Item::Plan(_)) {
                return Scan::Run(vec![item.clone()]);
            }
            batch.push(item.clone());
            if batch.len() >= limit {
                break;
            }
        }
        if self.demands != demands {
            return Scan::Rescan;
        }
        return if batch.is_empty() {
            Scan::Nothing
        } else {
            Scan::Run(batch)
        };
    }

    fn run_batch(&mut self, items: &[Item]) -> Result<(), ApplyError> {
        if let [Item::Plan(n)] = items {
            let def = self.work[n].def.clone();
            let partial = self.partial(&def.inputs);
            let ns = self.state.nodes.get(n);
            let red = self.redaction.as_ref();
            let mut effective: Vec<Change> = Vec::new();
            let forced = self.options.replace.contains(n) && self.mode != Mode::Refresh;
            let plan = match ns.and_then(|s| s.current.as_ref()) {
                Some(cur) => {
                    if cur.def.type_id != def.type_id {
                        effective.push(Change {
                            path: Vec::new(),
                            before: Some(cur.inputs.clone()),
                            after: Some(partial_json(&partial)),
                            sensitive: false,
                        });
                        Plan::Replace
                    } else {
                        let mut changed = Vec::new();
                        diff(red, Some(&cur.inputs), &partial, &mut Vec::new(), &mut changed);
                        let schema = self.schema_for(&def.type_id);
                        effective =
                            changed
                                .into_iter()
                                .filter(|c| schema.input_policy(&c.field(), &def.overrides) != ChangePolicy::Inert)
                                .map(|mut c| {
                                    let base = c.field();
                                    let touches = |v: &Option<Json>| {
                                        return v.as_ref().is_some_and(|v| {
                                            return json_leaves(v).into_iter().any(|(p, _)| {
                                                let mut full = base.clone();
                                                full.extend(p);
                                                return self.sensitive_at(&def, &full);
                                            });
                                        });
                                    };
                                    c.sensitive =
                                        self.sensitive_at(&def, &base) || touches(&c.before) || touches(&c.after);
                                    if c.sensitive {
                                        for v in [&mut c.before, &mut c.after].into_iter().flatten() {
                                            if !is_unknown(v) {
                                                *v = Json::String("<redacted>".into());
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
                            diff(red, s.last_inputs.as_ref(), &partial, &mut Vec::new(), &mut changed);
                            self.classify(&def, &changed).is_some()
                        },
                        _ => true,
                    };
                    Plan::Fresh { dirty: dirty }
                },
            };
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
                        for (p, _) in json_leaves(&inputs) {
                            if schema.input_policy(&p, &def.overrides) == ChangePolicy::Inert &&
                                !self.expiring_refs(&def).iter().any(|(q, _)| p.starts_with(q)) &&
                                let Some(v) = json_get(&cur.inputs, &p) {
                                json_set(&mut inputs, &p, v.clone());
                            }
                        }
                        let view = self.instance_view(&cur)?;
                        let predicted = if self.dry() {
                            Some(predict_outputs(&schema, &inputs, Some(&cur.outputs)))
                        } else {
                            None
                        };
                        let consult =
                            self.dry() && self.redaction.is_none() && !contains_unknown(&inputs) &&
                                !contains_unknown(&view.inputs) &&
                                !contains_unknown(&view.outputs);
                        Prepared::Update {
                            n: n.clone(),
                            def: def,
                            cur: cur,
                            inputs: inputs,
                            view: view,
                            predicted: predicted,
                            consult: consult,
                        }
                    },
                    Some(Plan::Fresh { .. }) | Some(Plan::Replace) => {
                        let def = self.work[n].def.clone();
                        if self.work[n].creations >= MAX_CREATIONS {
                            return Err(ApplyError::Looping(n.to_string(), MAX_CREATIONS));
                        }
                        let inputs = self.resolve_live(&def.inputs)?;
                        let predicted = if self.dry() {
                            Some(predict_outputs(self.schema_for(&def.type_id), &inputs, None))
                        } else {
                            None
                        };
                        Prepared::Create {
                            n: n.clone(),
                            def: def,
                            inputs: inputs,
                            predicted: predicted,
                        }
                    },
                    other => return Err(ApplyError::Corrupt(format!("act on {n} with plan {other:?}"))),
                },
                Item::Delete(n, i) => {
                    let i = *i;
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
                        Some(self.instance_view(&inst)?)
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
                    let view = self.instance_view(&inst)?;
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
            let type_id: &str = match &p {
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
                (Prepared::Create { n, def, inputs, .. }, Outcome::Created(created)) => {
                    let n = &n;
                    let id = self.state.alloc();
                    let stored_inputs = self.strip_expiring_inputs(&def, inputs.clone());
                    let refs = self.held_refs(&def);
                    let outputs = self.schema_for(&def.type_id).strip_expiring(created.outputs.clone());
                    let inst = Instance {
                        id: id,
                        def: def.clone(),
                        inputs: stored_inputs.clone(),
                        outputs: outputs,
                        provider_state: created.provider_state,
                        refs: refs,
                    };
                    self.live.insert(id, created.outputs);
                    let ns = self.state.nodes.entry(n.clone()).or_insert_with(|| NodeState::new(def.clone()));
                    ns.def = def.clone();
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
                        descriptor: def.descriptor,
                        instance: id,
                        inputs: shown,
                    });
                },
                (Prepared::Update { n, def, cur, inputs, .. }, Outcome::Updated(created)) => {
                    let n = &n;
                    let schema = self.schema_for(&def.type_id).clone();
                    let stored_inputs = self.strip_expiring_inputs(&def, inputs.clone());
                    let refs = self.held_refs(&def);
                    let outputs = schema.strip_expiring(created.outputs.clone());
                    self.live.insert(cur.id, created.outputs);
                    let ns = self.state.nodes.get_mut(n).unwrap();
                    ns.def = def.clone();
                    ns.last_inputs = Some(stored_inputs.clone());
                    let inst = ns.current.as_mut().unwrap();
                    inst.def = def.clone();
                    inst.inputs = stored_inputs;
                    inst.outputs = outputs;
                    inst.provider_state = created.provider_state;
                    inst.refs = refs;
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
                        descriptor: def.descriptor,
                        instance: cur.id,
                        inputs: shown,
                    });
                },
                (Prepared::Update { n, def, .. }, Outcome::Escalate(why)) => {
                    let w = self.work.get_mut(&n).unwrap();
                    w.plan = Some(Plan::Replace);
                    self.log(Event::Planned {
                        node: n.clone(),
                        descriptor: def.descriptor.clone(),
                        plan: format!("replace (provider: {why})"),
                    });
                    self.ensure_deposed(&n);
                },
                (Prepared::Delete { n, i, .. }, Outcome::Deleted) => {
                    let n = &n;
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
                },
                (Prepared::Refresh { n, i, inst, .. }, Outcome::Refreshed(observed)) => {
                    let n = &n;
                    self.refreshed.insert(i);
                    let d = self.descriptor(n);
                    let Some(obs) = observed else {
                        self.state.nodes.get_mut(n).unwrap().take_instance(i);
                        self.refresh_report.vanished += 1;
                        self.log(Event::Vanished {
                            node: n.clone(),
                            descriptor: d,
                            instance: i,
                        });
                        return Ok(None);
                    };
                    let schema = self.schema_for(&inst.def.type_id).clone();
                    let inputs = self.strip_expiring_inputs(&inst.def, obs.inputs);
                    let outputs = schema.strip_expiring(obs.outputs.clone());
                    let drifted = inputs != inst.inputs || outputs != inst.outputs;
                    self.live.insert(i, obs.outputs);
                    let ns = self.state.nodes.get_mut(n).unwrap();
                    let is_current = ns.current.as_ref().is_some_and(|c| c.id == i);
                    if is_current {
                        ns.last_inputs = Some(inputs.clone());
                    }
                    let stored = ns.instance_mut(i).unwrap();
                    stored.inputs = inputs;
                    stored.outputs = outputs;
                    stored.provider_state = obs.provider_state;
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

    fn blockers(&mut self, item: &Item) -> Vec<Item> {
        let mut out = Vec::new();
        match item {
            Item::Plan(n) => {
                let def = self.work[n].def.clone();
                for (_, r) in def.inputs.refs() {
                    let t = &self.work[&r.node];
                    match t.plan {
                        None => out.push(Item::Plan(r.node.clone())),
                        Some(Plan::Update) if t.active() && !t.acted => {
                            out.push(Item::Act(r.node.clone()))
                        },
                        _ => { },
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
                for (hn, hi) in self.state.holders(n, *i) {
                    let hw = &self.work[&hn];
                    match hw.plan {
                        None => out.push(Item::Plan(hn.clone())),
                        Some(_) => {
                            let is_current = self.state.current(&hn).is_some_and(|c| c.id == hi);
                            if !is_current || !hw.wanted {
                                out.push(Item::Delete(hn.clone(), hi));
                            }
                        },
                    }
                }
                let w = &self.work[n];
                let is_start = w.start_current == Some(*i);
                let ns = &self.state.nodes[n];
                let is_prev = ns.previous.iter().any(|p| p.id == *i);
                let edges = w.def.edges.clone();
                for e in &edges {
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
            self.demands += 1;
            let d = w.def.descriptor.clone();
            self.log(Event::Demanded {
                node: t.clone(),
                descriptor: d,
            });
            self.ensure_deposed(t);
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
        }
    }

    fn partial(&self, expr: &Expr) -> Partial {
        return match expr {
            Expr::Lit(v) => Partial::Known(v.clone()),
            Expr::List(items) => Partial::List(items.iter().map(|e| self.partial(e)).collect()),
            Expr::Map(m) => Partial::Map(m.iter().map(|(k, e)| (k.clone(), self.partial(e))).collect()),
            Expr::Ref(r) => {
                let Some(w) = self.work.get(&r.node) else {
                    return Partial::Unknown;
                };
                if self.schema_for(&w.def.type_id).output_expiring(&r.path) {
                    return Partial::Skip;
                }
                let settled = || {
                    let Some(c) = self.state.current(&r.node) else {
                        return Partial::Unknown;
                    };
                    return match marker_on_path(&c.outputs, &r.path) {
                        Some(m) if is_unknown(m) => Partial::Unknown,
                        Some(m) if json_get(&c.outputs, &r.path) == Some(m) => {
                            Partial::Known(m.clone())
                        },
                        Some(_) => Partial::Unknown,
                        None => json_get(&c.outputs, &r.path)
                            .cloned()
                            .map(Partial::Known)
                            .unwrap_or(Partial::Unknown),
                    };
                };
                match w.plan {
                    None => Partial::Unknown,
                    Some(Plan::Clean) => settled(),
                    Some(Plan::Fresh { dirty }) => {
                        if w.acted {
                            settled()
                        } else if dirty {
                            Partial::Unknown
                        } else {
                            Partial::Skip
                        }
                    },
                    Some(Plan::Update) | Some(Plan::Replace) => {
                        if w.acted {
                            settled()
                        } else {
                            Partial::Unknown
                        }
                    },
                }
            },
        };
    }

    fn classify(&self, def: &NodeDef, changed: &[Change]) -> Option<ChangePolicy> {
        let schema = self.schema_for(&def.type_id);
        return changed
            .iter()
            .map(|c| schema.input_policy(&c.field(), &def.overrides))
            .filter(|p| *p != ChangePolicy::Inert)
            .max();
    }

    fn expiring_refs(&self, def: &NodeDef) -> Vec<(Path, Reference)> {
        return def.inputs.refs().into_iter().filter(|(_, r)| {
            return self
                .work
                .get(&r.node)
                .is_some_and(|w| self.schema_for(&w.def.type_id).output_expiring(&r.path));
        }).map(|(p, r)| (p, r.clone())).collect();
    }

    fn strip_expiring_inputs(&self, def: &NodeDef, mut inputs: Json) -> Json {
        for (p, _) in self.expiring_refs(def) {
            json_set(&mut inputs, &p, Json::Null);
        }
        return inputs;
    }

    fn resolve_live(&mut self, expr: &Expr) -> Result<Json, ApplyError> {
        return Ok(match expr {
            Expr::Lit(v) => v.clone(),
            Expr::List(items) => Json::Array(
                items.iter().map(|e| self.resolve_live(e)).collect::<Result<_, _>>()?,
            ),
            Expr::Map(m) => {
                let mut out = serde_json::Map::new();
                for (k, e) in m {
                    out.insert(k.clone(), self.resolve_live(e)?);
                }
                Json::Object(out)
            },
            Expr::Ref(r) => {
                let t = &r.node;
                let cur = self.state.current(t).cloned().ok_or_else(|| {
                    return ApplyError::Corrupt(format!("{t} has no current instance to read"));
                })?;
                let outs = match self.live.get(&cur.id) {
                    Some(v) => v.clone(),
                    None => {
                        let v = if self.dry() {
                            cur.outputs.clone()
                        } else if self.schema_for(&cur.def.type_id).has_expiring_outputs() {
                            let view = self.instance_view(&cur)?;
                            let ty = self.registry.get(&cur.def.type_id)?;
                            ty.fetch(&self.ctx(t), &view).map_err(|e| self.op_err(t, "fetch", e))?
                        } else {
                            cur.outputs.clone()
                        };
                        self.live.insert(cur.id, v.clone());
                        v
                    },
                };
                if self.dry() && marker_on_path(&outs, &r.path).is_some() {
                    return Ok(unknown());
                }
                match json_get(&outs, &r.path).cloned() {
                    Some(v) => v,
                    None if self.dry() => unknown(),
                    None => {
                        return Err(ApplyError::OutputMissing {
                            node: r.node.to_string(),
                            path: path_str(&r.path),
                        });
                    },
                }
            },
        });
    }

    fn instance_view(&mut self, inst: &Instance) -> Result<InstanceView, ApplyError> {
        let mut inputs = inst.inputs.clone();
        for (p, r) in self.expiring_refs(&inst.def) {
            let v = self.resolve_live(&Expr::Ref(r))?;
            json_set(&mut inputs, &p, v);
        }
        return Ok(InstanceView {
            id: inst.id,
            inputs: inputs,
            outputs: inst.outputs.clone(),
            provider_state: inst.provider_state.clone(),
        });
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

    fn redact(&self, def: &NodeDef, inputs: &Json) -> Json {
        let mut out = inputs.clone();
        for (p, _) in json_leaves(inputs) {
            if self.sensitive_at(def, &p) {
                json_set(&mut out, &p, Json::String("<redacted>".into()));
            }
        }
        return out;
    }

    fn sensitive_at(&self, def: &NodeDef, p: &[String]) -> bool {
        if self.schema_for(&def.type_id).input_sensitive(p, &def.overrides) {
            return true;
        }
        return def.inputs.refs().iter().any(|(rp, r)| {
            return (p.starts_with(rp) || rp.starts_with(p)) && self.work.get(&r.node).is_some_and(|w| {
                return self.schema_for(&w.def.type_id).output_sensitive(&r.path);
            });
        });
    }

    fn op_err(&self, n: &NodeId, action: &'static str, source: crate::error::OpError) -> ApplyError {
        return ApplyError::Op {
            node: n.to_string(),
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
        def: NodeDef,
        inputs: Json,
        predicted: Option<Json>,
    },
    Update {
        n: NodeId,
        def: NodeDef,
        cur: Instance,
        inputs: Json,
        view: InstanceView,
        predicted: Option<Json>,
        consult: bool,
    },
    Delete {
        n: NodeId,
        i: InstanceId,
        inst: Instance,
        params: Json,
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

    fn action(&self) -> (&'static str, Option<InstanceId>) {
        return match self {
            Prepared::Create { .. } => ("create", None),
            Prepared::Update { cur, .. } => ("update", Some(cur.id)),
            Prepared::Delete { i, .. } => ("delete", Some(*i)),
            Prepared::Refresh { i, .. } => ("refresh", Some(*i)),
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

fn call(p: &Prepared, ty: &dyn ResourceType, ctx: &OpContext, dry: bool) -> Result<Outcome, OpError> {
    return match p {
        Prepared::Create { inputs, predicted, .. } => {
            if dry {
                return Ok(Outcome::Created(Created {
                    outputs: predicted.clone().unwrap_or_default(),
                    provider_state: Json::Null,
                }));
            }
            ty.create(ctx, inputs).map(Outcome::Created)
        },
        Prepared::Update { cur, inputs, view, predicted, consult, .. } => {
            if dry {
                if *consult && ty.check_update(ctx, view, inputs)? > ChangePolicy::Update {
                    return Ok(Outcome::Escalate("plan".into()));
                }
                return Ok(Outcome::Updated(Created {
                    outputs: predicted.clone().unwrap_or_default(),
                    provider_state: cur.provider_state.clone(),
                }));
            }
            match ty.update(ctx, view, inputs) {
                Ok(c) => Ok(Outcome::Updated(c)),
                Err(OpError::RequiresReplace(why)) => Ok(Outcome::Escalate(why)),
                Err(e) => Err(e),
            }
        },
        Prepared::Delete { params, view, .. } => {
            if let Some(view) = view {
                ty.delete(ctx, view, params)?;
            }
            Ok(Outcome::Deleted)
        },
        Prepared::Refresh { view, .. } => ty.refresh(ctx, view).map(Outcome::Refreshed),
    };
}

fn predict_outputs(schema: &Schema, inputs: &Json, prior: Option<&Json>) -> Json {
    let mut outs = match prior {
        Some(p) => p.clone(),
        None => Json::Object(Default::default()),
    };
    if let Some(prior) = prior {
        for (p, v) in json_leaves(inputs) {
            if json_get(prior, &p).is_some() {
                json_set(&mut outs, &p, v);
            }
        }
    }
    for (pattern, volatile) in schema.predictable_outputs() {
        if pattern.iter().any(|seg| seg == "*") {
            if volatile {
                json_set_pattern(&mut outs, pattern, &unknown());
            }
            continue;
        }
        match json_get(inputs, pattern) {
            Some(v) => {
                json_set(&mut outs, pattern, v.clone());
            },
            None => {
                if volatile || prior.is_none() {
                    json_set(&mut outs, pattern, unknown());
                }
            },
        }
    }
    return outs;
}

fn change(path: &[Seg], before: Option<&Json>, after: Option<Json>) -> Change {
    return Change {
        path: path.to_vec(),
        before: before.cloned(),
        after: after,
        sensitive: false,
    };
}

fn partial_json(p: &Partial) -> Json {
    return match p {
        Partial::Known(v) => v.clone(),
        Partial::Unknown | Partial::Skip => unknown(),
        Partial::List(items) => Json::Array(items.iter().map(partial_json).collect()),
        Partial::Map(m) => Json::Object(m.iter().map(|(k, v)| (k.clone(), partial_json(v))).collect()),
    };
}

fn diff(
    red: Option<&Redaction>,
    stored: Option<&Json>,
    new: &Partial,
    path: &mut Vec<Seg>,
    out: &mut Vec<Change>,
) {
    if let Some(s) = stored && redacted_hash(s).is_some() {
        let same = match (red, fully_known(new)) {
            (_, Some(v)) if redacted_hash(&v).is_some() => redacted_hash(s) == redacted_hash(&v),
            (Some(r), Some(v)) => r.matches(s, &v),
            _ => false,
        };
        if !same {
            out.push(change(path, stored, Some(partial_json(new))));
        }
        return;
    }
    match new {
        Partial::Skip => { },
        Partial::Unknown => out.push(change(path, stored, Some(unknown()))),
        Partial::Known(v) => match stored {
            Some(s) => diff_json(red, s, v, path, out),
            None => out.push(change(path, None, Some(v.clone()))),
        },
        Partial::List(items) => match stored {
            Some(Json::Array(a)) if a.len() == items.len() => {
                for (i, item) in items.iter().enumerate() {
                    path.push(Seg::Index(i));
                    diff(red, a.get(i), item, path, out);
                    path.pop();
                }
            },
            _ => out.push(change(path, stored, Some(partial_json(new)))),
        },
        Partial::Map(m) => match stored {
            Some(Json::Object(o)) => {
                for (k, item) in m {
                    path.push(Seg::Key(k.clone()));
                    diff(red, o.get(k), item, path, out);
                    path.pop();
                }
                for (k, v) in o.iter().filter(|(k, _)| !m.contains_key(*k)) {
                    path.push(Seg::Key(k.clone()));
                    out.push(change(path, Some(v), None));
                    path.pop();
                }
            },
            _ => out.push(change(path, stored, Some(partial_json(new)))),
        },
    }
}

fn fully_known(p: &Partial) -> Option<Json> {
    return match p {
        Partial::Known(v) => Some(v.clone()),
        Partial::Unknown | Partial::Skip => None,
        Partial::List(items) => items.iter().map(fully_known).collect::<Option<Vec<_>>>().map(Json::Array),
        Partial::Map(m) => {
            let mut out = serde_json::Map::new();
            for (k, v) in m {
                out.insert(k.clone(), fully_known(v)?);
            }
            Some(Json::Object(out))
        },
    };
}

fn diff_json(red: Option<&Redaction>, a: &Json, b: &Json, path: &mut Vec<Seg>, out: &mut Vec<Change>) {
    if redacted_hash(a).is_some() {
        let same = if redacted_hash(b).is_some() {
            redacted_hash(a) == redacted_hash(b)
        } else {
            red.is_some_and(|r| r.matches(a, b))
        };
        if !same {
            out.push(change(path, Some(a), Some(b.clone())));
        }
        return;
    }
    if is_unknown(b) {
        out.push(change(path, Some(a), Some(b.clone())));
        return;
    }
    match (a, b) {
        (Json::Object(x), Json::Object(y)) => {
            for (k, vb) in y {
                path.push(Seg::Key(k.clone()));
                match x.get(k) {
                    Some(va) => diff_json(red, va, vb, path, out),
                    None => out.push(change(path, None, Some(vb.clone()))),
                }
                path.pop();
            }
            for (k, va) in x.iter().filter(|(k, _)| !y.contains_key(*k)) {
                path.push(Seg::Key(k.clone()));
                out.push(change(path, Some(va), None));
                path.pop();
            }
        },
        (Json::Array(x), Json::Array(y)) if x.len() == y.len() => {
            for (i, (va, vb)) in x.iter().zip(y).enumerate() {
                path.push(Seg::Index(i));
                diff_json(red, va, vb, path, out);
                path.pop();
            }
        },
        _ => {
            if a != b {
                out.push(change(path, Some(a), Some(b.clone())));
            }
        },
    }
}
