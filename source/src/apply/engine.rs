use {
    crate::{
        error::{
            ApplyError,
            Op,
            OpError,
        },
        graph::ValidGraph,
        inline::Remnant,
        node::{
            ChangePolicy,
            Edge,
            EventRef,
            NodeDef,
            NodeId,
            TypeId,
        },
        observe::{
            Event,
            Intent,
            Log,
        },
        resource::{
            Created,
            InstanceView,
            Kind,
            Observed,
            OpContext,
            Registry,
            Schema,
        },
        state::{
            Expanded,
            Instance,
            InstanceId,
            NodeState,
            Redaction,
            State,
        },
        value::{
            Expr,
            Hash,
            Path,
            Pattern,
            Value,
        },
    },
    futures_util::{
        FutureExt,
        StreamExt,
        stream::{
            FuturesOrdered,
            FuturesUnordered,
        },
    },
    std::{
        collections::{
            BTreeMap,
            BTreeSet,
            HashMap,
        },
        fmt,
        panic::AssertUnwindSafe,
        pin::Pin,
        sync::{
            Arc,
            atomic::Ordering,
        },
    },
    super::{
        Action,
        Change,
        Mode,
        Options,
        RefreshReport,
        Report,
        diff::{
            Salts,
            diff,
            partial_value,
        },
        ready::{
            Item,
            Stall,
        },
    },
};

const MAX_CREATIONS: u32 = 8;

pub(super) struct Engine<'a> {
    pub actions: Vec<Action>,
    pub demands: u64,
    dirty: BTreeSet<Item>,
    pub graph: &'a ValidGraph,
    in_progress: usize,
    pub live: HashMap<InstanceId, Value>,
    log: Log,
    pub mode: &'a dyn Mode,
    pub options: &'a Options,
    ready: BTreeMap<(NodeId, u8, u64), Item>,
    redaction: Option<Redaction>,
    pub refresh_report: RefreshReport,
    pub refreshed: BTreeSet<InstanceId>,
    pub registry: &'a Registry,
    removed: BTreeSet<NodeId>,
    pub report: Report,
    pub salt: String,
    schemas: HashMap<TypeId, Schema>,
    pub state: &'a mut State,
    pub strong_dependents: HashMap<(NodeId, InstanceId), BTreeSet<(NodeId, InstanceId)>>,
    waiters: HashMap<NodeId, BTreeSet<Item>>,
    pub work: BTreeMap<NodeId, Work>,
}

impl<'a> Engine<'a> {
    fn checkpoint(&self) {
        if let Some(c) = &self.options.checkpoint && !self.dry() {
            c.record(self.state);
        }
    }

    fn commit_create(&mut self, n: &NodeId, def: &Arc<NodeDef>, inputs: Value, created: Created, partial: bool) {
        let id = self.state.alloc();
        let stored_inputs = self.strip_expiring_inputs(def, inputs.clone());
        let refs = self.instance_refs(def, None);
        let outputs = self.schema_for(&def.type_id).strip_expiring(created.outputs.clone());
        let inst = Instance {
            id: id,
            def: (**def).clone(),
            inputs: stored_inputs.clone(),
            outputs: outputs,
            provider_state: created.provider_state,
            refs: refs,
            generation: 1,
            partial: partial,
            expansion: None,
        };
        self.live.insert(id, created.outputs);
        self.index(n, &inst, true);
        let ns = self.state.nodes.entry(n.clone()).or_insert_with(|| NodeState::new((**def).clone()));
        ns.def = (**def).clone();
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
        let shown = self.redact(def, &inputs);
        self.actions.push(Action::Create {
            node: n.clone(),
            descriptor: def.descriptor.clone(),
            inputs: shown.clone(),
            changes: changes,
            replaces: replaces,
            forced: forced,
        });
        self.log(Event::Created {
            node: n.clone(),
            descriptor: def.descriptor.clone(),
            instance: id,
            inputs: shown,
        });
        self.touch(n);
    }

    fn commit_expander(
        &mut self,
        n: &NodeId,
        def: &Arc<NodeDef>,
        inputs: Value,
        outputs: Value,
        expansion: Option<Expanded>,
    ) -> Result<(), ApplyError> {
        let stored_inputs = self.strip_expiring_inputs(def, inputs);
        let refs = self.instance_refs(def, expansion.as_ref());
        let live = outputs.clone();
        let ns = self.state.nodes.entry(n.clone()).or_insert_with(|| NodeState::new((**def).clone()));
        ns.def = (**def).clone();
        ns.last_inputs = Some(stored_inputs.clone());
        let (id, generation, old) = match ns.current.take() {
            Some(cur) => (cur.id, cur.generation + 1, Some(cur)),
            None => (self.state.alloc(), 1, None),
        };
        let ns = self.state.nodes.get_mut(n).unwrap();
        ns.current = Some(Instance {
            id: id,
            def: (**def).clone(),
            inputs: stored_inputs,
            outputs: Value::Null,
            provider_state: Value::Null,
            refs: refs,
            generation: generation,
            partial: false,
            expansion: expansion,
        });
        let node = n;
        let stored_outputs = 'stripped: {
            let Some(x) = self.expansion_of(node) else {
                break 'stripped self.schema_for(&self.work[node].def.type_id).strip_expiring(outputs);
            };
            let mut out = outputs;
            for (p, r) in x.outputs.refs() {
                if self.target_expiring(&r.node, &r.target) {
                    out.remove_pattern(&Pattern::from(p).0);
                }
            }
            out
        };
        let ns = self.state.nodes.get_mut(n).unwrap();
        ns.current.as_mut().unwrap().outputs = stored_outputs;
        let inst = ns.current.clone().unwrap();
        if let Some(old) = old {
            self.index(n, &old, false);
        }
        self.index(n, &inst, true);
        self.live.insert(id, live);
        let w = self.work.get_mut(n).unwrap();
        w.acted = true;
        self.touch(n);
        self.checkpoint();
        return Ok(());
    }

    fn commit_update(
        &mut self,
        n: &NodeId,
        def: &Arc<NodeDef>,
        cur: &Instance,
        inputs: Value,
        created: Created,
        partial: bool,
    ) {
        let schema = self.schema_for(&def.type_id).clone();
        let stored_inputs = if partial {
            cur.inputs.clone()
        } else {
            self.strip_expiring_inputs(def, inputs.clone())
        };
        let refs = self.instance_refs(def, None);
        let outputs = schema.strip_expiring(created.outputs.clone());
        self.live.insert(cur.id, created.outputs);
        self.index(n, cur, false);
        let ns = self.state.nodes.get_mut(n).unwrap();
        if !partial {
            ns.def = (**def).clone();
            ns.last_inputs = Some(stored_inputs.clone());
        }
        let inst = ns.current.as_mut().unwrap();
        if !partial {
            inst.def = (**def).clone();
            inst.refs = refs;
        }
        inst.inputs = stored_inputs;
        inst.outputs = outputs;
        inst.provider_state = created.provider_state;
        inst.generation += 1;
        let updated = inst.clone();
        self.index(n, &updated, true);
        let w = self.work.get_mut(n).unwrap();
        w.acted = true;
        let changes = w.changed.clone();
        self.report.updated += 1;
        let shown = self.redact(def, &inputs);
        self.actions.push(Action::Update {
            node: n.clone(),
            descriptor: def.descriptor.clone(),
            instance: cur.id,
            inputs: shown.clone(),
            changes: changes,
        });
        self.log(Event::Updated {
            node: n.clone(),
            descriptor: def.descriptor.clone(),
            instance: cur.id,
            inputs: shown,
        });
        self.touch(n);
    }

    pub(super) fn ctx(&self, n: &NodeId, provider_config: Value) -> OpContext {
        return OpContext {
            node: n.clone(),
            descriptor: self.descriptor(n),
            dry: self.dry(),
            provider_config: provider_config,
        };
    }

    pub(super) fn descriptor(&self, n: &NodeId) -> String {
        return self.work.get(n).map(|w| w.def.descriptor.clone()).unwrap_or_default();
    }

    pub(super) fn dry(&self) -> bool {
        return self.mode.dry();
    }

    fn escalate(&mut self, n: &NodeId, why: &str) -> Result<(), ApplyError> {
        if self.options.protect.contains(n) {
            return Err(ApplyError::Protected(n.clone()));
        }
        let w = self.work.get_mut(n).unwrap();
        w.plan = Some(Plan::Replace);
        let descriptor = w.def.descriptor.clone();
        self.log(Event::Planned {
            node: n.clone(),
            descriptor: descriptor,
            plan: Intent::Replace {
                forced: false,
                reason: Some(why.to_string()),
            },
        });
        self.ensure_deposed(n);
        self.touch(n);
        return Ok(());
    }

    pub(super) fn finalize(&mut self) -> Result<(), ApplyError> {
        let code: Vec<(NodeId, Arc<NodeDef>, Option<Plan>)> =
            self
                .work
                .iter()
                .filter(|(_, w)| w.code)
                .map(|(id, w)| (id.clone(), w.def.clone(), w.plan))
                .collect();
        for (id, def, plan) in code {
            let refs = self.instance_refs(&def, None);
            if let Some(ns) = self.state.nodes.get_mut(&id) {
                ns.def = (*def).clone();
                if plan == Some(Plan::Clean) && let Some(cur) = ns.current.as_mut() && cur.expansion.is_none() {
                    cur.def = (*def).clone();
                    cur.refs = refs;
                }
            }
        }
        let code: BTreeSet<NodeId> =
            self.work.iter().filter(|(_, w)| w.code).map(|(id, _)| id.clone()).collect();
        let mut live: BTreeSet<NodeId> =
            self
                .state
                .nodes
                .iter()
                .filter(|(id, ns)| ns.has_instances() || code.contains(*id))
                .map(|(id, _)| id.clone())
                .collect();
        let mut stack: Vec<NodeId> = live.iter().cloned().collect();
        while let Some(id) = stack.pop() {
            let Some(ns) = self.state.nodes.get(&id) else {
                continue;
            };
            for t in ns.ref_nodes() {
                if live.insert(t.clone()) {
                    stack.push(t);
                }
            }
        }
        let dead: Vec<NodeId> = self.state.nodes.keys().filter(|id| !live.contains(id)).cloned().collect();
        for id in dead {
            let ns = self.state.nodes.remove(&id).unwrap();
            if self.removed.contains(&id) {
                continue;
            }
            self.report.forgotten += 1;
            self.actions.push(Action::Forget {
                node: id.clone(),
                descriptor: ns.def.descriptor.clone(),
            });
            self.log(Event::Forgot {
                node: id,
                descriptor: ns.def.descriptor,
            });
        }
        return Ok(());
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
                self.strong_dependents.entry(key).or_default().insert((n.clone(), inst.id));
            } else if let Some(set) = self.strong_dependents.get_mut(&key) {
                set.remove(&(n.clone(), inst.id));
                if set.is_empty() {
                    self.strong_dependents.remove(&key);
                }
            }
        }
    }

    async fn launch(&mut self, item: &Item, running: &mut Running, seq: u64) -> Result<bool, ApplyError> {
        let p = match item {
            Item::Plan(n) => return Err(ApplyError::Corrupt(format!("plan {n} is not an operation"))),
            Item::Act(n) => match self.work[n].plan {
                Some(Plan::Update) => {
                    let def = self.work[n].def.clone();
                    let cur = self.state.current(n).cloned().ok_or_else(|| {
                        return ApplyError::Corrupt(format!("update of {n} without a current instance"));
                    })?;
                    let mut inputs = self.resolve_live(&def.inputs).await?;
                    let schema = self.schema_for(&def.type_id).clone();
                    let expiring = self.expiring_refs(&def);
                    for (p, _) in inputs.leaves() {
                        if schema.input_policy(&def.id, &p, &def.overrides)? == ChangePolicy::Inert &&
                            !expiring.iter().any(|(q, _)| p.starts_with(q)) &&
                            let Some(v) = cur.inputs.at(&p) {
                            inputs.set(&p, v.clone());
                        }
                    }
                    let view = self.instance_view(&cur).await?;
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
                    let inputs = self.resolve_live(&def.inputs).await?;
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
                let params = self.resolve_live(&inst.def.delete_params).await?;
                let view = if self.dry() || inst.expansion.is_some() {
                    None
                } else {
                    self.instance_view(&inst).await?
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
                if inst.expansion.is_some() {
                    self.refreshed.insert(i);
                    self.touch(n);
                    return Ok(false);
                }
                let Some(view) = self.instance_view(&inst).await? else {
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
        let def: &NodeDef = match &p {
            Prepared::Create { def, .. } | Prepared::Update { def, .. } => def,
            Prepared::Delete { inst, .. } | Prepared::Refresh { inst, .. } => &inst.def,
        };
        let ty = match &def.inline {
            Some(inline) => Some(inline.implementation.clone().unwrap_or_else(|| Arc::new(Remnant))),
            None => match self.registry.kind(&def.type_id)? {
                Kind::Resource(r) => Some(r.clone()),
                Kind::Expander(_) => None,
            },
        };
        let provider_config = self.resolve_live(&def.provider_config).await?;
        let ctx = self.ctx(p.node(), provider_config);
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
        let item = item.clone();
        let job: Job = Box::pin(async move {
            let dry = ctx.dry;
            let op = async {
                return match (&p, ty) {
                    (Prepared::Create { inputs, .. }, Some(ty)) => {
                        let Some(json) = inputs.to_json() else {
                            if dry {
                                return Ok(Outcome::Created(Created {
                                    outputs: Value::Unknown,
                                    provider_state: Value::Null,
                                }));
                            }
                            return Err(unresolved());
                        };
                        ty.create(&ctx, &json).await.map(Outcome::Created)
                    },
                    (Prepared::Update { cur, inputs, view, .. }, Some(ty)) => {
                        let (Some(json), Some(view)) = (inputs.to_json(), view) else {
                            if dry {
                                let mut outputs = cur.outputs.clone();
                                for (p, v) in inputs.leaves() {
                                    if cur.outputs.at(&p).is_some() {
                                        outputs.set(&p, v);
                                    }
                                }
                                return Ok(Outcome::Updated(Created {
                                    outputs: outputs,
                                    provider_state: cur.provider_state.clone(),
                                }));
                            }
                            return Err(unresolved());
                        };
                        match ty.update(&ctx, view, &json).await {
                            Ok(c) => Ok(Outcome::Updated(c)),
                            Err(OpError::RequiresReplace(why)) => Ok(Outcome::Escalate(why)),
                            Err(e) => Err(e),
                        }
                    },
                    (Prepared::Delete { params, view, .. }, ty) => {
                        if let (Some(view), Some(ty)) = (view, ty) {
                            ty.delete(&ctx, view, &params.to_json().ok_or_else(unresolved)?).await?;
                        }
                        Ok(Outcome::Deleted)
                    },
                    (Prepared::Refresh { view, .. }, Some(ty)) => ty
                        .refresh(&ctx, view)
                        .await
                        .map(Outcome::Refreshed),
                    (_, None) => Err(OpError::Failed("an expander has no resource operations".into())),
                };
            };
            let r =
                AssertUnwindSafe(op)
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| Err(OpError::Failed("operation panicked".into())));
            return (seq, item, p, r);
        });
        match running {
            Running::Ordered(running) => running.push_back(job),
            Running::Unordered(running) => running.push(job),
        }
        return Ok(true);
    }

    pub(super) fn log(&self, event: Event) {
        self.log.event(&event, self.in_progress);
    }

    pub(super) fn new(
        mode: &'a dyn Mode,
        graph: &'a ValidGraph,
        state: &'a mut State,
        registry: &'a Registry,
        options: &'a Options,
    ) -> Result<Engine<'a>, ApplyError> {
        let mut schemas: HashMap<TypeId, Schema> = HashMap::new();
        let mut want_schema = |def: &NodeDef| -> Result<(), ApplyError> {
            if !schemas.contains_key(&def.type_id) {
                schemas.insert(def.type_id.clone(), registry.schema(def)?);
            }
            return Ok(());
        };
        let mut work = BTreeMap::new();
        for (id, def) in &graph.nodes {
            want_schema(def)?;
            let current = state.current(id).map(|c| c.id);
            work.insert(id.clone(), Work::new(def.clone(), true, current));
        }
        for (id, ns) in &state.nodes {
            id.check().map_err(ApplyError::Corrupt)?;
            for inst in ns.instances() {
                want_schema(&inst.def)?;
            }
            if work.contains_key(id) {
                continue;
            }
            want_schema(&ns.def)?;
            work.insert(id.clone(), Work::new(ns.def.clone(), false, ns.current.as_ref().map(|c| c.id)));
        }
        for (id, ns) in &state.nodes {
            for t in ns.ref_nodes() {
                if !work.contains_key(&t) {
                    return Err(
                        ApplyError::Corrupt(format!("{id} references {t} which is in neither code nor state")),
                    );
                }
            }
            if let Some(x) = ns.current.as_ref().and_then(|c| c.expansion.as_ref()) {
                for root in &x.roots {
                    if let Some(w) = work.get_mut(root) {
                        w.owner = Some(id.clone());
                    }
                }
            }
        }
        let mut strong_dependents: HashMap<(NodeId, InstanceId), BTreeSet<(NodeId, InstanceId)>> = HashMap::new();
        for (id, ns) in &state.nodes {
            for inst in ns.instances() {
                for r in &inst.refs {
                    if r.strong && let Some(i) = r.instance {
                        strong_dependents.entry((r.node.clone(), i)).or_default().insert((id.clone(), inst.id));
                    }
                }
            }
        }
        let redaction = state.redaction.clone();
        let salt = state.salt().to_string();
        let mut engine = Engine {
            mode: mode,
            options: options,
            log: mode.log(options),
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
            removed: BTreeSet::new(),
            report: Report::default(),
            refresh_report: RefreshReport::default(),
            actions: Vec::new(),
            strong_dependents: strong_dependents,
            ready: BTreeMap::new(),
            waiters: HashMap::new(),
            dirty: BTreeSet::new(),
        };
        engine.recompute_wanted();
        return Ok(engine);
    }

    pub(super) fn op_err(&self, n: &NodeId, action: Op, source: OpError) -> ApplyError {
        return ApplyError::Op {
            node: n.clone(),
            descriptor: self.descriptor(n),
            action: action,
            source: source,
        };
    }

    fn park(&mut self, item: Item, blockers: Vec<Item>) {
        for x in blockers {
            let n = match &x {
                Item::Plan(n) | Item::Act(n) | Item::Delete(n, _) | Item::Refresh(n, _) => n.clone(),
            };
            self.waiters.entry(n).or_default().insert(item.clone());
        }
    }

    fn recompute_wanted(&mut self) {
        let mut wanted: BTreeSet<NodeId> = BTreeSet::new();
        let mut stack: Vec<NodeId> = self.graph.root.to_vec();
        while let Some(id) = stack.pop() {
            if !wanted.insert(id.clone()) {
                continue;
            }
            let Some(w) = self.work.get(&id) else {
                continue;
            };
            let provisional =
                w
                    .owner
                    .as_ref()
                    .is_some_and(|p| self.work.get(p).is_some_and(|pw| pw.code && pw.expansion.is_none()));
            if !w.code && !provisional {
                continue;
            }
            let mut next: Vec<NodeId> = Vec::new();
            for expr in [&w.def.inputs, &w.def.delete_params, &w.def.provider_config] {
                next.extend(expr.strong_ref_nodes());
            }
            if let Some(x) = self.expansion_of(&id) {
                next.extend(x.roots.iter().cloned());
                next.extend(x.outputs.strong_ref_nodes());
            }
            for t in next {
                if !wanted.contains(&t) {
                    stack.push(t);
                }
            }
        }
        let changed: Vec<NodeId> =
            self
                .work
                .iter()
                .filter(|(id, w)| w.wanted != wanted.contains(*id))
                .map(|(id, _)| id.clone())
                .collect();
        for id in changed {
            let w = self.work.get_mut(&id).unwrap();
            w.wanted = !w.wanted;
            if !w.acted {
                w.plan = None;
                w.changed.clear();
                w.forced = false;
            }
            self.touch(&id);
        }
    }

    pub(super) fn rollback_deposed(&mut self) {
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

    pub(super) async fn run(&mut self) -> Result<(), ApplyError> {
        let ids: Vec<NodeId> = self.work.keys().cloned().collect();
        for n in &ids {
            self.touch(n);
        }
        let limit = if self.options.parallelism == 0 {
            8
        } else {
            self.options.parallelism
        };
        let dry = self.dry();
        let mut progress = true;
        let mut running = if dry {
            Running::Ordered(FuturesOrdered::new())
        } else {
            Running::Unordered(FuturesUnordered::new())
        };
        let mut in_flight: BTreeSet<Item> = BTreeSet::new();
        let mut launched: u64 = 0;
        let mut errors: Vec<(u64, ApplyError)> = Vec::new();
        let mut halted = false;
        'outer : loop {
            if !halted && self.options.cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
                halted = true;
                errors.push((u64::MAX, ApplyError::Cancelled));
            }
            while let Some(item) = self.dirty.pop_first() {
                if !self.is_pending(&item) {
                    continue;
                }
                self.demand(&item);
                let b = self.blockers(&item);
                if b.is_empty() {
                    self.ready.insert(item.key(), item);
                } else {
                    self.park(item, b);
                }
            }
            while !halted && running.len() < limit {
                let Some((_, item)) = self.ready.pop_first() else {
                    break;
                };
                if !self.is_pending(&item) || in_flight.contains(&item) {
                    continue;
                }
                if self.demand(&item) {
                    self.dirty.insert(item);
                    continue 'outer;
                }
                let b = self.blockers(&item);
                if !b.is_empty() {
                    self.park(item, b);
                    continue;
                }
                if let Item::Plan(n) = &item {
                    let planned: Result<(), ApplyError> = async {
                        let def = self.work[n].def.clone();
                        let schema = self.schema_for(&def.type_id).clone();
                        let active = self.work[n].active();
                        let ns = self.state.nodes.get(n);
                        let current = ns.and_then(|s| s.current.as_ref());
                        if self.is_expander(n) {
                            let plan = if active {
                                Plan::Expand
                            } else if current.is_some() {
                                Plan::Clean
                            } else {
                                Plan::Fresh { dirty: false }
                            };
                            let doomed = !active && current.is_some();
                            if doomed && self.options.protect.contains(n) {
                                return Err(ApplyError::Protected(n.clone()));
                            }
                            let w = self.work.get_mut(n).unwrap();
                            w.plan = Some(plan);
                            w.changed = Vec::new();
                            w.forced = false;
                            if let Some(intent) = plan.intent(false) {
                                self.log(Event::Planned {
                                    node: n.clone(),
                                    descriptor: def.descriptor.clone(),
                                    plan: intent,
                                });
                            }
                            self.touch(n);
                            return Ok(());
                        }
                        let mut pre: BTreeMap<Path, Option<Value>> = BTreeMap::new();
                        for (p, r) in def.inputs.refs() {
                            if self.strongly_depends_on_deposed(n, &r.node) {
                                pre.insert(p, None);
                            }
                        }
                        for (p, r) in self.expiring_refs(&def) {
                            if !active || pre.contains_key(&p) ||
                                schema.input_policy(&def.id, &p, &def.overrides)? == ChangePolicy::Inert {
                                continue;
                            }
                            let t = &self.work[&r.node];
                            let mid_change = t.plan.is_some_and(|pl| pl.acts()) && !t.acted;
                            if mid_change || self.state.current(&r.node).is_none() {
                                continue;
                            }
                            let v = self.resolve_live(&Expr::Ref(r.clone())).await?;
                            pre.insert(p, Some(v));
                        }
                        let partial = self.partial(&def.inputs, &mut Path::root(), &pre)?;
                        let ns = self.state.nodes.get(n);
                        let salts = Salts {
                            red: self.redaction.as_ref(),
                            salt: &self.salt,
                        };
                        let mut effective: Vec<Change> = Vec::new();
                        let forced = self.options.replace.contains(n);
                        let plan = match ns.and_then(|s| s.current.as_ref()) {
                            Some(cur) if cur.partial => {
                                effective.push(Change {
                                    path: Path::root(),
                                    before: Some(Value::String("partially created instance".into())),
                                    after: None,
                                    sensitive: false,
                                });
                                Plan::Replace
                            },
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
                                    let mut acting = Vec::new();
                                    for c in changed {
                                        if schema.input_policy(&def.id, &c.path, &def.overrides)? !=
                                            ChangePolicy::Inert {
                                            acting.push(c);
                                        }
                                    }
                                    effective = acting.into_iter().map(|mut c| {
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
                                            self.sensitive_at(&def, &base) || touches(&c.before) ||
                                                touches(&c.after);
                                        if c.sensitive {
                                            for v in [&mut c.before, &mut c.after].into_iter().flatten() {
                                                if !v.is_unknown() {
                                                    *v = Value::Redacted(Hash(String::new()));
                                                }
                                            }
                                        }
                                        return c;
                                    }).collect();
                                    if forced {
                                        Plan::Replace
                                    } else {
                                        match self.classify(&def, &effective)? {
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
                                        diff(
                                            &salts,
                                            s.last_inputs.as_ref(),
                                            &partial,
                                            &mut Path::root(),
                                            &mut changed,
                                        );
                                        self.classify(&def, &changed)?.is_some()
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
                        if let Some(intent) = plan.intent(forced) {
                            self.log(Event::Planned {
                                node: n.clone(),
                                descriptor: def.descriptor.clone(),
                                plan: intent,
                            });
                        }
                        self.ensure_deposed(n);
                        self.touch(n);
                        return Ok(());
                    }.await;
                    if let Err(e) = planned {
                        errors.push((launched, e));
                        halted = true;
                    }
                    progress = true;
                    continue 'outer;
                }
                if let Item::Act(n) = &item && self.is_expander(n) {
                    if !running.is_empty() {
                        self.ready.insert(item.key(), item);
                        break;
                    }
                    let n = n.clone();
                    let n = &n;
                    let expanded: Result<(), ApplyError> = async {
                        let def = self.work[n].def.clone();
                        let inputs = self.resolve_live(&def.inputs).await?;
                        if self.work[n].expansion.is_none() {
                            let Some(json) = inputs.to_json() else {
                                let kept = self.state.current(n).and_then(|c| c.expansion.clone());
                                return self.commit_expander(n, &def, inputs, Value::Unknown, kept);
                            };
                            let Kind::Expander(ex) = self.registry.kind(&def.type_id)? else {
                                return Err(
                                    ApplyError::Corrupt(
                                        format!("{n} is planned as an expansion but is not an expander"),
                                    ),
                                );
                            };
                            let provider_config = self.resolve_live(&def.provider_config).await?;
                            let ctx = self.ctx(n, provider_config);
                            let expansion =
                                ex.expand(&ctx, &json).await.map_err(|e| self.op_err(n, Op::Expand, e))?;
                            let parent = n;
                            let (defs, expanded) = {
                                let local: BTreeSet<NodeId> =
                                    expansion.graph.nodes.iter().map(|d| d.id.clone()).collect();
                                let valid =
                                    expansion
                                        .graph
                                        .validate_within(self.registry, &|id| self.work.contains_key(id))?;
                                let place = |id: &NodeId| -> NodeId {
                                    return if local.contains(id) {
                                        id.segments().iter().fold(parent.clone(), |n, seg| n.child(seg.clone()))
                                    } else {
                                        id.clone()
                                    };
                                };

                                fn relocate(e: &mut Expr, place: &dyn Fn(&NodeId) -> NodeId) {
                                    match e {
                                        Expr::Lit(_) => { },
                                        Expr::Ref(r) => r.node = place(&r.node),
                                        Expr::List(items) => items.iter_mut().for_each(|i| relocate(i, place)),
                                        Expr::Map(m) => m.values_mut().for_each(|i| relocate(i, place)),
                                    }
                                }

                                let mut defs = BTreeMap::new();
                                for (id, mut def) in valid.nodes {
                                    let placed = place(&id);
                                    if let Some(w) = self.work.get(&placed) && w.code &&
                                        w.owner.as_ref() != Some(parent) {
                                        return Err(
                                            ApplyError::Invalid(
                                                format!(
                                                    "expansion of {parent} produces {placed}, which is already defined"
                                                ),
                                            ),
                                        );
                                    }
                                    def.id = placed.clone();
                                    relocate(&mut def.inputs, &place);
                                    relocate(&mut def.delete_params, &place);
                                    relocate(&mut def.provider_config, &place);
                                    def.edges = def.edges.into_iter().map(|e| {
                                        let move_ev = |ev: EventRef| -> EventRef {
                                            return match ev {
                                                EventRef::Node(n) => EventRef::Node(place(&n)),
                                                EventRef::Delete(n) => EventRef::Delete(place(&n)),
                                                EventRef::PreviousDelete(n) => EventRef::PreviousDelete(place(&n)),
                                            };
                                        };
                                        return Edge::new(move_ev(e.after), move_ev(e.before));
                                    }).collect();
                                    defs.insert(placed, def);
                                }
                                let mut outputs = expansion.outputs;
                                relocate(&mut outputs, &place);
                                for (_, r) in outputs.refs() {
                                    if !defs.contains_key(&r.node) && !self.work.contains_key(&r.node) {
                                        return Err(
                                            ApplyError::Invalid(
                                                format!(
                                                    "expansion of {parent} outputs reference unknown node {}",
                                                    r.node
                                                ),
                                            ),
                                        );
                                    }
                                }
                                (defs, Expanded {
                                    roots: valid.root.iter().map(place).collect(),
                                    outputs: outputs,
                                })
                            };
                            for d in defs.into_values() {
                                self.schemas.entry(d.type_id.clone()).or_insert(self.registry.schema(&d)?);
                                let current = self.state.current(&d.id).map(|c| c.id);
                                let id = d.id.clone();
                                match self.work.get_mut(&id) {
                                    Some(w) => {
                                        w.def = Arc::new(d);
                                        w.code = true;
                                        w.owner = Some(n.clone());
                                        if !w.acted {
                                            w.plan = None;
                                            w.changed.clear();
                                            w.forced = false;
                                        }
                                    },
                                    None => {
                                        let mut w = Work::new(d, true, current);
                                        w.owner = Some(n.clone());
                                        self.work.insert(id.clone(), w);
                                    },
                                }
                                self.touch(&id);
                            }
                            self.work.get_mut(n).unwrap().expansion = Some(expanded);
                            self.recompute_wanted();
                            self.touch(n);
                            return Ok(());
                        }
                        let expanded = self.work[n].expansion.clone();
                        let outputs_expr = expanded.as_ref().map(|x| x.outputs.clone()).unwrap_or_default();
                        let outputs = self.resolve_live(&outputs_expr).await?;
                        return self.commit_expander(n, &def, inputs, outputs, expanded);
                    }.await;
                    if let Err(e) = expanded {
                        errors.push((launched, e));
                        halted = true;
                    }
                    progress = true;
                    continue 'outer;
                }
                match self.launch(&item, &mut running, launched).await {
                    Ok(true) => {
                        in_flight.insert(item);
                        launched += 1;
                        progress = true;
                    },
                    Ok(false) => progress = true,
                    Err(e) => {
                        errors.push((launched, e));
                        halted = true;
                    },
                }
            }
            if !halted && running.is_empty() && self.ready.is_empty() && self.dirty.is_empty() {
                for item in self.gc_candidates() {
                    if running.len() >= limit {
                        break;
                    }
                    if in_flight.contains(&item) {
                        continue;
                    }
                    if self.demand(&item) {
                        continue 'outer;
                    }
                    if !self.blockers(&item).is_empty() {
                        continue;
                    }
                    match self.launch(&item, &mut running, launched).await {
                        Ok(true) => {
                            in_flight.insert(item);
                            launched += 1;
                            progress = true;
                        },
                        Ok(false) => progress = true,
                        Err(e) => {
                            errors.push((launched, e));
                            halted = true;
                            break;
                        },
                    }
                }
            }
            if !running.is_empty() {
                let (seq, item, p, r) = match &mut running {
                    Running::Ordered(running) => running.next().await,
                    Running::Unordered(running) => running.next().await,
                }.expect("running is not empty");
                in_flight.remove(&item);
                progress = true;
                self.in_progress -= 1;
                let fail = |engine: &Self, p: &Prepared, e: OpError| -> ApplyError {
                    let (action, instance) = p.action();
                    let n = p.node().clone();
                    engine.log(Event::Failed {
                        node: n.clone(),
                        descriptor: engine.descriptor(&n),
                        action: action,
                        instance: instance,
                        error: e.to_string(),
                    });
                    return engine.op_err(&n, action, e);
                };
                let completed: Result<Option<ApplyError>, ApplyError> = 'complete: {
                    match r {
                        Ok(o) => match (p, o) {
                            (Prepared::Create { n, def, inputs }, Outcome::Created(created)) => {
                                self.commit_create(&n, &def, inputs, created, false);
                            },
                            (Prepared::Update { n, def, cur, inputs, .. }, Outcome::Updated(created)) => {
                                self.commit_update(&n, &def, &cur, inputs, created, false);
                            },
                            (Prepared::Update { n, .. }, Outcome::Escalate(why)) => {
                                if let Err(e) = self.escalate(&n, &format!("provider: {why}")) {
                                    break 'complete Ok(Some(e));
                                }
                            },
                            (Prepared::Delete { n, i, inst, .. }, Outcome::Deleted) => {
                                let n = &n;
                                self.index(n, &inst, false);
                                let ns = self.state.nodes.get_mut(n).unwrap();
                                let was_current = ns.current.as_ref().is_some_and(|c| c.id == i);
                                ns.take_instance(i);
                                self.live.remove(&i);
                                let w = self.work.get_mut(n).unwrap();
                                if was_current && w.demanded && !w.wanted {
                                    w.plan = None;
                                    w.acted = false;
                                    w.demanded = false;
                                }
                                let d = self.descriptor(n);
                                if inst.expansion.is_none() {
                                    self.report.deleted += 1;
                                    self.actions.push(Action::Delete {
                                        node: n.clone(),
                                        descriptor: d.clone(),
                                        instance: i,
                                    });
                                }
                                self.removed.insert(n.clone());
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
                                    self.removed.insert(n.clone());
                                    self.log(Event::Vanished {
                                        node: n.clone(),
                                        descriptor: d,
                                        instance: i,
                                    });
                                    self.touch(n);
                                    break 'complete Ok(None);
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
                                break 'complete Err(
                                    ApplyError::Corrupt(
                                        format!("{} returned an outcome of another kind: {o:?}", p.node()),
                                    ),
                                );
                            },
                        },
                        Err(OpError::Partial(result, error)) if !self.dry() => {
                            let e = fail(self, &p, OpError::Failed(error));
                            match p {
                                Prepared::Create { n, def, inputs } => {
                                    self.commit_create(&n, &def, inputs, *result, true);
                                },
                                Prepared::Update { n, def, cur, inputs, .. } => {
                                    self.commit_update(&n, &def, &cur, inputs, *result, true);
                                },
                                other => {
                                    break 'complete Err(
                                        ApplyError::Corrupt(
                                            format!(
                                                "{} returned a partial result from a {}",
                                                other.node(),
                                                other.action().0,
                                            ),
                                        ),
                                    );
                                },
                            }
                            break 'complete Ok(Some(e));
                        },
                        Err(OpError::Partial(_, error)) => {
                            break 'complete Ok(Some(fail(self, &p, OpError::Failed(error))));
                        },
                        Err(e) => {
                            break 'complete Ok(Some(fail(self, &p, e)));
                        },
                    }
                    Ok(None)
                };
                if let Some(e) = completed? {
                    errors.push((seq, e));
                    halted = true;
                }
                if !dry {
                    self.checkpoint();
                }
                continue;
            }
            if halted {
                return match errors.into_iter().min_by_key(|(s, _)| *s) {
                    Some((_, e)) => Err(e),
                    None => Ok(()),
                };
            }
            if progress {
                progress = false;
                let ids: Vec<NodeId> = self.work.keys().cloned().collect();
                for n in &ids {
                    self.touch(n);
                }
                continue;
            }
            match self.stall_error() {
                Some(Stall::Unfuse(n)) => {
                    self.escalate(&n, "ordering")?;
                    progress = true;
                },
                Some(Stall::Error(e)) => return Err(e),
                None => return Ok(()),
            }
        }
    }

    pub(super) fn schema_for(&self, type_id: &TypeId) -> &Schema {
        return self.schemas.get(type_id).expect("schemas are collected at start");
    }

    pub(super) fn touch(&mut self, n: &NodeId) {
        self.dirty.insert(Item::Plan(n.clone()));
        self.dirty.insert(Item::Act(n.clone()));
        if let Some(ns) = self.state.nodes.get(n) {
            for i in ns.instances() {
                self.dirty.insert(self.mode.instance_item(n, i.id));
            }
        }
        if let Some(ws) = self.waiters.remove(n) {
            self.dirty.extend(ws);
        }
    }
}

pub(super) type EngineFuture<'s, T> = Pin<Box<dyn Future<Output = Result<T, ApplyError>> + Send + 's>>;
type Job = Pin<Box<dyn Future<Output = JobOutput> + Send>>;
type JobOutput = (u64, Item, Prepared, Result<Outcome, OpError>);

#[derive(Debug)]
enum Outcome {
    Created(Created),
    Deleted,
    Escalate(String),
    Refreshed(Option<Observed>),
    Updated(Created),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Plan {
    Clean,
    Expand,
    Fresh {
        dirty: bool,
    },
    Replace,
    Update,
}

impl Plan {
    pub(super) fn acts(&self) -> bool {
        return !matches!(self, Plan::Clean | Plan::Fresh { dirty: false });
    }

    fn intent(&self, forced: bool) -> Option<Intent> {
        return match self {
            Plan::Clean | Plan::Fresh { dirty: false } => None,
            Plan::Fresh { dirty: true } => Some(Intent::Create),
            Plan::Update => Some(Intent::Update),
            Plan::Expand => Some(Intent::Expand),
            Plan::Replace => Some(Intent::Replace {
                forced: forced,
                reason: None,
            }),
        };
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
            Plan::Expand => f.write_str("expand"),
        };
    }
}

#[allow(clippy::large_enum_variant)]
enum Prepared {
    Create {
        n: NodeId,
        def: Arc<NodeDef>,
        inputs: Value,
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
    Update {
        n: NodeId,
        def: Arc<NodeDef>,
        cur: Instance,
        inputs: Value,
        view: Option<InstanceView>,
    },
}

impl Prepared {
    fn action(&self) -> (Op, Option<InstanceId>) {
        return match self {
            Prepared::Create { .. } => (Op::Create, None),
            Prepared::Update { cur, .. } => (Op::Update, Some(cur.id)),
            Prepared::Delete { i, .. } => (Op::Delete, Some(*i)),
            Prepared::Refresh { i, .. } => (Op::Refresh, Some(*i)),
        };
    }

    fn node(&self) -> &NodeId {
        return match self {
            Prepared::Create { n, .. } |
            Prepared::Update { n, .. } |
            Prepared::Delete { n, .. } |
            Prepared::Refresh { n, .. } => n,
        };
    }
}

enum Running {
    Ordered(FuturesOrdered<Job>),
    Unordered(FuturesUnordered<Job>),
}

impl Running {
    fn is_empty(&self) -> bool {
        return self.len() == 0;
    }

    fn len(&self) -> usize {
        return match self {
            Running::Ordered(running) => running.len(),
            Running::Unordered(running) => running.len(),
        };
    }
}

fn unresolved() -> OpError {
    return OpError::Failed("inputs hold unresolved values".into());
}

pub(super) struct Work {
    pub acted: bool,
    pub changed: Vec<Change>,
    pub code: bool,
    pub creations: u32,
    pub def: Arc<NodeDef>,
    pub demanded: bool,
    pub deposed_now: Option<InstanceId>,
    pub expansion: Option<Expanded>,
    pub forced: bool,
    pub owner: Option<NodeId>,
    pub plan: Option<Plan>,
    pub start_current: Option<InstanceId>,
    pub wanted: bool,
}

impl Work {
    pub(super) fn active(&self) -> bool {
        return self.wanted || self.demanded;
    }

    fn new(def: NodeDef, code: bool, current: Option<InstanceId>) -> Work {
        return Work {
            def: Arc::new(def),
            code: code,
            owner: None,
            wanted: false,
            demanded: false,
            plan: None,
            changed: Vec::new(),
            forced: false,
            start_current: current,
            deposed_now: None,
            acted: false,
            creations: 0,
            expansion: None,
        };
    }
}
