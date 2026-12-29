use {
    crate::{
        error::{
            ApplyError,
            Failures,
            LoopingError,
            Op,
            OpError,
            OpFailure,
        },
        graph::ValidGraph,
        node::{
            ChangePolicy,
            Edge,
            EventRef,
            NodeDef,
            NodeId,
            TypeId,
        },
        observe::{
            CreatedEvent,
            DeletedEvent,
            Event,
            FailedEvent,
            ForgotEvent,
            Intent,
            Log,
            PlannedEvent,
            RefreshedEvent,
            ReplaceIntent,
            RestoredEvent,
            StartedEvent,
            UpdatedEvent,
            VanishedEvent,
        },
        resource::{
            Created,
            InstanceView,
            Kind,
            Observed,
            OpContext,
            Prior,
            Registry,
            Schema,
        },
        sanitize::salted_hash,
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
            Json,
            Path,
            Seg,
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
        CreateAction,
        DeleteAction,
        ForgetAction,
        Mode,
        Options,
        RefreshReport,
        Report,
        UpdateAction,
        diff::Partial,
        ready::{
            Item,
            Stall,
        },
    },
};

pub(super) struct Engine<'a> {
    pub actions: Vec<Action>,
    pub demands: u64,
    dirty: BTreeSet<Item>,
    pub(super) failed: BTreeMap<NodeId, ApplyError>,
    pub graph: &'a ValidGraph,
    held: Vec<(NodeId, Json)>,
    pub(super) in_flight: BTreeSet<Item>,
    in_progress: usize,
    pub live: HashMap<InstanceId, Value>,
    log: Log,
    pub mode: &'a dyn Mode,
    pub options: &'a Options,
    ready: BTreeMap<(NodeId, u8, u64), Item>,
    pub(super) redaction: Option<Redaction>,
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
        if let Some(hold) = &created.hold {
            self.held.push((n.clone(), hold.clone()));
        }
        let id = self.state.alloc();
        let stored_inputs = self.strip_ephemeral_inputs(def, inputs.clone());
        let refs = self.instance_refs(def, None);
        let outputs = self.schema_for(&def.type_id).strip_ephemeral(created.outputs.clone());
        let inst = Instance {
            created_at: self.options.now_secs(),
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
        self.actions.push(Action::Create(CreateAction {
            node: n.clone(),
            descriptor: def.descriptor.clone(),
            type_id: def.type_id.clone(),
            inputs: shown.clone(),
            changes: changes,
            replaces: replaces,
            forced: forced,
        }));
        self.log(Event::Created(CreatedEvent {
            node: n.clone(),
            descriptor: def.descriptor.clone(),
            type_id: def.type_id.clone(),
            instance: id,
            inputs: shown,
        }));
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
        let stored_inputs = self.strip_ephemeral_inputs(def, inputs);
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
            created_at: old.as_ref().map(|o| o.created_at).unwrap_or_else(|| self.options.now_secs()),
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
        let stored_outputs = self.schema_for(&self.work[node].def.type_id).strip_ephemeral(outputs);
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
        if let Some(hold) = &created.hold {
            self.held.push((n.clone(), hold.clone()));
        }
        let schema = self.schema_for(&def.type_id).clone();
        let stored_inputs = if partial {
            cur.inputs.clone()
        } else {
            self.strip_ephemeral_inputs(def, inputs.clone())
        };
        let refs = self.instance_refs(def, None);
        let outputs = schema.strip_ephemeral(created.outputs.clone());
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
        self.actions.push(Action::Update(UpdateAction {
            node: n.clone(),
            descriptor: def.descriptor.clone(),
            type_id: def.type_id.clone(),
            instance: cur.id,
            inputs: shown.clone(),
            changes: changes,
        }));
        self.log(Event::Updated(UpdatedEvent {
            node: n.clone(),
            descriptor: def.descriptor.clone(),
            type_id: def.type_id.clone(),
            instance: cur.id,
            inputs: shown,
        }));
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
        let type_id = w.def.type_id.clone();
        self.log(Event::Planned(PlannedEvent {
            node: n.clone(),
            descriptor: descriptor,
            type_id: type_id,
            plan: Intent::Replace(ReplaceIntent {
                forced: false,
                reason: Some(why.to_string()),
            }),
        }));
        self.ensure_deposed(n);
        self.touch(n);
        return Ok(());
    }

    fn failures(&mut self, blocked: Vec<NodeId>, stalled: Option<ApplyError>) -> Result<(), ApplyError> {
        let mut errors: Vec<ApplyError> = std::mem::take(&mut self.failed).into_values().collect();
        errors.extend(stalled);
        if errors.len() == 1 && blocked.is_empty() {
            return Err(errors.pop().unwrap());
        }
        if errors.is_empty() {
            return Ok(());
        }
        return Err(ApplyError::Failures(Failures {
            errors: errors,
            blocked: blocked,
        }));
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
            self.actions.push(Action::Forget(ForgetAction {
                node: id.clone(),
                descriptor: ns.def.descriptor.clone(),
                type_id: ns.def.type_id.clone(),
            }));
            self.log(Event::Forgot(ForgotEvent {
                node: id,
                descriptor: ns.def.descriptor,
                type_id: ns.def.type_id,
            }));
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
                    for p in self.ephemeral_input_paths(&def, &cur.inputs) {
                        let Some(stored) = cur.inputs.at(&p).filter(|v| v.ephemeral().is_some()).cloned() else {
                            continue;
                        };
                        let v = inputs.at(&p).cloned().unwrap_or(Value::Null);
                        let gone = v.leaves().iter().any(|(_, l)| *l == Value::Gone);
                        if gone ||
                            (!v.contains_marker() && stored.ephemeral() == Some(&salted_hash(&self.salt, &v))) {
                            inputs.set(&p, stored);
                        }
                    }
                    let schema = self.schema_for(&def.type_id).clone();
                    let mut ephemeral: Vec<Path> =
                        self.ephemeral_refs(&def).into_iter().map(|(p, _)| p).collect();
                    ephemeral.extend(self.ephemeral_input_paths(&def, &inputs));
                    for (p, _) in inputs.leaves() {
                        if schema.input_policy(&def.id, &p, &def.overrides)? == ChangePolicy::Inert &&
                            !ephemeral.iter().any(|q| p.starts_with(q)) &&
                            let Some(v) = cur.inputs.at(&p) {
                            inputs.set(&p, v.clone());
                        }
                    }
                    let prior = self.prior(&cur, Some(&inputs)).await?;
                    Prepared::Update(PreparedUpdate {
                        n: n.clone(),
                        def: def,
                        cur: cur,
                        inputs: inputs,
                        prior: prior,
                    })
                },
                Some(Plan::Fresh(_)) | Some(Plan::Replace) => {
                    const MAX_CREATIONS: u32 = 8;
                    let def = self.work[n].def.clone();
                    if self.work[n].creations >= MAX_CREATIONS {
                        return Err(ApplyError::Looping(LoopingError {
                            node: n.clone(),
                            count: MAX_CREATIONS,
                        }));
                    }
                    let inputs = self.resolve_live(&def.inputs).await?;
                    Prepared::Create(PreparedCreate {
                        n: n.clone(),
                        def: def,
                        inputs: inputs,
                    })
                },
                other => return Err(ApplyError::Corrupt(format!("act on {n} with plan {other:?}"))),
            },
            Item::Delete(del) => {
                if self.options.protect.contains(&del.node) {
                    return Err(ApplyError::Protected(del.node.clone()));
                }
                let inst =
                    self
                        .state
                        .nodes
                        .get(&del.node)
                        .and_then(|ns| ns.instance(del.instance))
                        .cloned()
                        .ok_or_else(
                            || ApplyError::Corrupt(format!("delete of unknown instance {}{}", del.node, del.instance)),
                        )?;
                let params = self.resolve_live(&inst.def.delete_params).await?;
                let view = if self.dry() || inst.expansion.is_some() {
                    None
                } else {
                    self.instance_view(&inst).await?
                };
                Prepared::Delete(PreparedDelete {
                    n: del.node.clone(),
                    i: del.instance,
                    inst: inst,
                    params: params,
                    view: view,
                })
            },
            Item::Refresh(refresh) => {
                let inst =
                    self
                        .state
                        .nodes
                        .get(&refresh.node)
                        .and_then(|ns| ns.instance(refresh.instance))
                        .cloned()
                        .ok_or_else(
                            || ApplyError::Corrupt(
                                format!("refresh of unknown instance {}{}", refresh.node, refresh.instance),
                            ),
                        )?;
                if inst.expansion.is_some() {
                    self.refreshed.insert(refresh.instance);
                    self.touch(&refresh.node);
                    return Ok(false);
                }
                let Some(view) = self.instance_view(&inst).await? else {
                    return Err(
                        ApplyError::Corrupt(format!("{}{} holds unresolved values", refresh.node, refresh.instance)),
                    );
                };
                Prepared::Refresh(PreparedRefresh {
                    n: refresh.node.clone(),
                    i: refresh.instance,
                    inst: inst,
                    view: view,
                })
            },
        };
        let def = p.def();
        let ty = match self.registry.kind(&def.type_id)? {
            Kind::Resource(r) => Some(r.clone()),
            Kind::Expander(_) => None,
        };
        let provider_config = self.resolve_live(&def.provider_config).await?;
        let ctx = self.ctx(p.node(), provider_config);
        self.in_progress += 1;
        let (action, instance) = p.action();
        let n = p.node().clone();
        self.log(Event::Started(StartedEvent {
            node: n,
            descriptor: def.descriptor.clone(),
            type_id: def.type_id.clone(),
            action: action,
            instance: instance,
        }));
        let item = item.clone();
        let job: Job = Box::pin(async move {
            let dry = ctx.dry;
            let op = async {
                fn unresolved() -> OpError {
                    return OpError::Failed("inputs hold unresolved values".into());
                }

                return match (&p, ty) {
                    (Prepared::Create(create), Some(ty)) => {
                        if dry {
                            return ty.plan(&ctx, None, &create.inputs).await.map(Outcome::Created);
                        }
                        let Some(json) = create.inputs.to_json() else {
                            return Err(unresolved());
                        };
                        ty.create(&ctx, &json).await.map(Outcome::Created)
                    },
                    (Prepared::Update(update), Some(ty)) => {
                        let planned = if dry {
                            ty.plan(&ctx, Some(&update.prior), &update.inputs).await
                        } else {
                            let (Some(json), Some(view)) = (update.inputs.to_json(), update.prior.view()) else {
                                return Err(unresolved());
                            };
                            ty.update(&ctx, &view, &json).await
                        };
                        match planned {
                            Ok(c) => Ok(Outcome::Updated(c)),
                            Err(OpError::RequiresReplace(why)) => Ok(Outcome::Escalate(why)),
                            Err(e) => Err(e),
                        }
                    },
                    (Prepared::Delete(del), ty) => {
                        if let (Some(view), Some(ty)) = (&del.view, ty) {
                            ty.delete(&ctx, view, &del.params.to_json().ok_or_else(unresolved)?).await?;
                        }
                        Ok(Outcome::Deleted)
                    },
                    (Prepared::Refresh(refresh), Some(ty)) => ty
                        .refresh(&ctx, &refresh.view)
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
            held: Vec::new(),
            in_flight: BTreeSet::new(),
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
            failed: BTreeMap::new(),
        };
        engine.recompute_wanted();
        return Ok(engine);
    }

    pub(super) fn op_err(&self, n: &NodeId, action: Op, source: OpError) -> ApplyError {
        return ApplyError::Op(OpFailure {
            node: n.clone(),
            descriptor: self.descriptor(n),
            action: action,
            source: source,
        });
    }

    fn park(&mut self, item: Item, blockers: Vec<Item>) {
        for x in blockers {
            self.waiters.entry(x.node().clone()).or_default().insert(item.clone());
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
            let expansion =
                w.expansion.as_ref().or_else(|| self.state.current(&id).and_then(|c| c.expansion.as_ref()));
            if let Some(x) = expansion {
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

    fn record(&mut self, n: &NodeId, e: ApplyError) -> Option<ApplyError> {
        if !self.dry() {
            return Some(e);
        }
        let n = match &e {
            ApplyError::Op(f) => f.node.clone(),
            _ => n.clone(),
        };
        self.failed.entry(n).or_insert(e);
        return None;
    }

    pub(super) async fn release_held(&mut self) -> Result<(), ApplyError> {
        let mut first = None;
        for (n, hold) in std::mem::take(&mut self.held) {
            let released: Result<(), ApplyError> = async {
                let def = self.work[&n].def.clone();
                let Kind::Resource(ty) = self.registry.kind(&def.type_id)? else {
                    return Ok(());
                };
                let ty = ty.clone();
                let provider_config = self.resolve_live(&def.provider_config).await?;
                let ctx = self.ctx(&n, provider_config);
                return ty.release(&ctx, &hold).await.map_err(|e| self.op_err(&n, Op::Release, e));
            }.await;
            if let Err(e) = released {
                first.get_or_insert(e);
            }
        }
        return match first {
            Some(e) => Err(e),
            None => Ok(()),
        };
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
                let def = &self.work[&n].def;
                let (descriptor, type_id) = (def.descriptor.clone(), def.type_id.clone());
                self.log(Event::Restored(RestoredEvent {
                    node: n,
                    descriptor: descriptor,
                    type_id: type_id,
                    instance: i,
                }));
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
                if !self.is_pending(&item) || self.in_flight.contains(&item) {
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
                        fn partial_value(p: &Partial) -> Value {
                            return match p {
                                Partial::Known(v) => v.clone(),
                                Partial::Unknown | Partial::Skip => Value::Unknown,
                                Partial::List(items) => Value::Array(items.iter().map(partial_value).collect()),
                                Partial::Map(m) => Value::Object(
                                    m.iter().map(|(k, v)| (k.clone(), partial_value(v))).collect(),
                                ),
                            };
                        }

                        struct Salts<'a> {
                            red: Option<&'a Redaction>,
                            salt: &'a str,
                            schema: &'a Schema,
                        }

                        impl Salts<'_> {
                            fn same_ephemeral(&self, marker: &Value, v: &Value) -> bool {
                                let Some(h) = marker.ephemeral() else {
                                    return false;
                                };
                                return v.ephemeral() == Some(h) || salted_hash(self.salt, v) == *h;
                            }

                            fn same_redacted(&self, marker: &Value, v: &Value) -> bool {
                                if let Some(h) = v.redacted() {
                                    return h.is_none() || marker.redacted() == Some(h);
                                }
                                return self.red.is_some_and(|r| marker.redacted() == Some(Some(&r.hash(v))));
                            }

                            fn same_set(&self, path: &Path, a: &Value, b: &Value) -> bool {
                                let (Value::Array(x), Value::Array(y)) = (a, b) else {
                                    return false;
                                };
                                let sorted = |items: &[Value]| {
                                    let mut keys: Vec<String> =
                                        items
                                            .iter()
                                            .map(|i| serde_json::to_string(i).expect("a value serializes"))
                                            .collect();
                                    keys.sort();
                                    return keys;
                                };
                                return self.schema.input_unordered(path) && sorted(x) == sorted(y);
                            }
                        }

                        fn diff(
                            salts: &Salts,
                            stored: Option<&Value>,
                            new: &Partial,
                            path: &mut Path,
                            out: &mut Vec<Change>,
                        ) {
                            struct Align(Option<usize>, Option<usize>);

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
                                let flush =
                                    |removed: &mut Vec<usize>, inserted: &mut Vec<usize>, out: &mut Vec<Align>| {
                                        let pairs = removed.len().min(inserted.len());
                                        for k in 0 .. pairs {
                                            out.push(Align(Some(removed[k]), Some(inserted[k])));
                                        }
                                        for &i in &removed[pairs..] {
                                            out.push(Align(Some(i), None));
                                        }
                                        for &j in &inserted[pairs..] {
                                            out.push(Align(None, Some(j)));
                                        }
                                        removed.clear();
                                        inserted.clear();
                                    };
                                let (mut i, mut j) = (0, 0);
                                while i < n && j < m {
                                    if eq(i, j) {
                                        flush(&mut removed, &mut inserted, &mut out);
                                        out.push(Align(Some(i), Some(j)));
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

                            fn change(path: &Path, before: Option<&Value>, after: Option<Value>) -> Change {
                                return Change {
                                    path: path.clone(),
                                    before: before.cloned(),
                                    after: after,
                                    sensitive: false,
                                };
                            }

                            fn diff_json(
                                salts: &Salts,
                                a: &Value,
                                b: &Value,
                                path: &mut Path,
                                out: &mut Vec<Change>,
                            ) {
                                if b.redacted() == Some(None) {
                                    return;
                                }
                                if a.redacted().is_some() {
                                    if !salts.same_redacted(a, b) {
                                        out.push(change(path, Some(a), Some(b.clone())));
                                    }
                                    return;
                                }
                                if a.ephemeral().is_some() {
                                    if !salts.same_ephemeral(a, b) {
                                        out.push(change(path, Some(a), Some(b.clone())));
                                    }
                                    return;
                                }
                                if b.is_unknown() {
                                    out.push(change(path, Some(a), Some(b.clone())));
                                    return;
                                }
                                if salts.same_set(path, a, b) {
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
                                                Align(Some(i), Some(j)) => {
                                                    path.0.push(Seg::Index(j));
                                                    diff_json(salts, &x[i], &y[j], path, out);
                                                    path.0.pop();
                                                },
                                                Align(Some(i), None) => {
                                                    path.0.push(Seg::Index(i));
                                                    out.push(change(path, Some(&x[i]), None));
                                                    path.0.pop();
                                                },
                                                Align(None, Some(j)) => {
                                                    path.0.push(Seg::Index(j));
                                                    out.push(change(path, None, Some(y[j].clone())));
                                                    path.0.pop();
                                                },
                                                Align(None, None) => { },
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

                            fn fully_known(p: &Partial) -> Option<Value> {
                                return match p {
                                    Partial::Known(v) => Some(v.clone()),
                                    Partial::Unknown | Partial::Skip => None,
                                    Partial::List(items) => items
                                        .iter()
                                        .map(fully_known)
                                        .collect::<Option<Vec<_>>>()
                                        .map(Value::Array),
                                    Partial::Map(m) => {
                                        let mut out = BTreeMap::new();
                                        for (k, v) in m {
                                            out.insert(k.clone(), fully_known(v)?);
                                        }
                                        Some(Value::Object(out))
                                    },
                                };
                            }

                            if stored.is_some() && matches!(new, Partial:: Known(v) if v.redacted() == Some(None)) {
                                return;
                            }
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
                            if let Some(s) = stored && s.ephemeral().is_some() {
                                if matches!(new, Partial::Skip) {
                                    return;
                                }
                                let same = match fully_known(new) {
                                    Some(v) => salts.same_ephemeral(s, &v),
                                    None => false,
                                };
                                if !same {
                                    out.push(change(path, stored, Some(partial_value(new))));
                                }
                                return;
                            }
                            if let (Some(s), Partial::List(_)) = (stored, new) &&
                                salts.schema.input_unordered(path) &&
                                fully_known(new).is_some_and(|v| salts.same_set(path, s, &v)) {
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
                                        for al in align(
                                            a.len(),
                                            items.len(),
                                            |i, j| known[j].as_ref() == Some(&a[i]),
                                        ) {
                                            match al {
                                                Align(Some(i), Some(j)) => {
                                                    path.0.push(Seg::Index(j));
                                                    diff(salts, Some(&a[i]), &items[j], path, out);
                                                    path.0.pop();
                                                },
                                                Align(Some(i), None) => {
                                                    path.0.push(Seg::Index(i));
                                                    out.push(change(path, Some(&a[i]), None));
                                                    path.0.pop();
                                                },
                                                Align(None, Some(j)) => {
                                                    path.0.push(Seg::Index(j));
                                                    out.push(change(path, None, Some(partial_value(&items[j]))));
                                                    path.0.pop();
                                                },
                                                Align(None, None) => { },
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
                                Plan::Fresh(Fresh { dirty: false })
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
                                self.log(Event::Planned(PlannedEvent {
                                    node: n.clone(),
                                    descriptor: def.descriptor.clone(),
                                    type_id: def.type_id.clone(),
                                    plan: intent,
                                }));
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
                        let mut unresolved: Vec<(NodeId, ApplyError)> = Vec::new();
                        for (p, r) in self.ephemeral_refs(&def) {
                            if !active || pre.contains_key(&p) ||
                                schema.input_policy(&def.id, &p, &def.overrides)? == ChangePolicy::Inert {
                                continue;
                            }
                            let t = &self.work[&r.node];
                            let mid_change = t.plan.is_some_and(|pl| pl.acts()) && !t.acted;
                            if mid_change || !self.recomputable(&r.node) {
                                continue;
                            }
                            match self.resolve_live(&Expr::Ref(r.clone())).await {
                                Ok(v) => {
                                    pre.insert(p, Some(v));
                                },
                                Err(e) if self.dry() => unresolved.push((r.node.clone(), e)),
                                Err(e) => return Err(e),
                            }
                        }
                        if !unresolved.is_empty() {
                            let (_, first) = unresolved.remove(0);
                            for (t, e) in unresolved {
                                self.failed.entry(t).or_insert(e);
                            }
                            return Err(first);
                        }
                        let partial = self.partial(&def.inputs, &mut Path::root(), &pre)?;
                        let ns = self.state.nodes.get(n);
                        let salts = Salts {
                            red: self.redaction.as_ref(),
                            salt: &self.salt,
                            schema: &schema,
                        };
                        let mut effective: Vec<Change> = Vec::new();
                        let forced = self.options.replace.contains(n);
                        let mut expired = false;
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
                                } else if let Some(lifetime) = def.expire_after &&
                                    cur.created_at.saturating_add(lifetime.as_secs()) <= self.options.now_secs() {
                                    effective.push(Change {
                                        path: Path::root(),
                                        before: Some(Value::String(format!("created at {}", cur.created_at))),
                                        after: Some(Value::String(format!("expired after {}s", lifetime.as_secs()))),
                                        sensitive: false,
                                    });
                                    expired = true;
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
                                                    *v = Value::Redacted(None);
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
                                Plan::Fresh(Fresh { dirty: dirty })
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
                        if let Some(mut intent) = plan.intent(forced) {
                            if let Intent::Replace(r) = &mut intent && expired && !forced {
                                r.reason = Some("expired".to_string());
                            }
                            self.log(Event::Planned(PlannedEvent {
                                node: n.clone(),
                                descriptor: def.descriptor.clone(),
                                type_id: def.type_id.clone(),
                                plan: intent,
                            }));
                        }
                        self.ensure_deposed(n);
                        self.touch(n);
                        return Ok(());
                    }.await;
                    if let Err(e) = planned && let Some(e) = self.record(n, e) {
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
                    if let Err(e) = expanded && let Some(e) = self.record(n, e) {
                        errors.push((launched, e));
                        halted = true;
                    }
                    progress = true;
                    continue 'outer;
                }
                match self.launch(&item, &mut running, launched).await {
                    Ok(true) => {
                        self.in_flight.insert(item);
                        launched += 1;
                        progress = true;
                    },
                    Ok(false) => progress = true,
                    Err(e) => {
                        if let Some(e) = self.record(item.node(), e) {
                            errors.push((launched, e));
                            halted = true;
                        }
                        progress = true;
                    },
                }
            }
            if !halted && running.is_empty() && self.ready.is_empty() && self.dirty.is_empty() {
                for item in self.gc_candidates() {
                    if running.len() >= limit {
                        break;
                    }
                    if self.in_flight.contains(&item) {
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
                            self.in_flight.insert(item);
                            launched += 1;
                            progress = true;
                        },
                        Ok(false) => progress = true,
                        Err(e) => {
                            if let Some(e) = self.record(item.node(), e) {
                                errors.push((launched, e));
                                halted = true;
                                break;
                            }
                            progress = true;
                        },
                    }
                }
            }
            if !running.is_empty() {
                let (seq, item, p, r) = match &mut running {
                    Running::Ordered(running) => running.next().await,
                    Running::Unordered(running) => running.next().await,
                }.expect("running is not empty");
                self.in_flight.remove(&item);
                progress = true;
                self.in_progress -= 1;
                let node = p.node().clone();
                let fail = |engine: &Self, p: &Prepared, e: OpError| -> ApplyError {
                    let (action, instance) = p.action();
                    let n = p.node().clone();
                    engine.log(Event::Failed(FailedEvent {
                        node: n.clone(),
                        descriptor: p.def().descriptor.clone(),
                        type_id: p.def().type_id.clone(),
                        action: action,
                        instance: instance,
                        error: e.to_string(),
                    }));
                    return engine.op_err(&n, action, e);
                };
                let completed: Result<Option<ApplyError>, ApplyError> = 'complete: {
                    match r {
                        Ok(o) => match (p, o) {
                            (Prepared::Create(create), Outcome::Created(created)) => {
                                self.commit_create(&create.n, &create.def, create.inputs, created, false);
                            },
                            (Prepared::Update(update), Outcome::Updated(created)) => {
                                self.commit_update(
                                    &update.n,
                                    &update.def,
                                    &update.cur,
                                    update.inputs,
                                    created,
                                    false,
                                );
                            },
                            (Prepared::Update(update), Outcome::Escalate(why)) => {
                                if let Err(e) = self.escalate(&update.n, &format!("provider: {why}")) {
                                    break 'complete Ok(Some(e));
                                }
                            },
                            (Prepared::Delete(del), Outcome::Deleted) => {
                                self.index(&del.n, &del.inst, false);
                                let ns = self.state.nodes.get_mut(&del.n).unwrap();
                                let was_current = ns.current.as_ref().is_some_and(|c| c.id == del.i);
                                ns.take_instance(del.i);
                                self.live.remove(&del.i);
                                let w = self.work.get_mut(&del.n).unwrap();
                                if was_current && w.demanded && !w.wanted {
                                    w.plan = None;
                                    w.acted = false;
                                    w.demanded = false;
                                }
                                if del.inst.expansion.is_none() {
                                    self.report.deleted += 1;
                                    self.actions.push(Action::Delete(DeleteAction {
                                        node: del.n.clone(),
                                        descriptor: del.inst.def.descriptor.clone(),
                                        type_id: del.inst.def.type_id.clone(),
                                        instance: del.i,
                                    }));
                                }
                                self.removed.insert(del.n.clone());
                                self.log(Event::Deleted(DeletedEvent {
                                    node: del.n.clone(),
                                    descriptor: del.inst.def.descriptor.clone(),
                                    type_id: del.inst.def.type_id.clone(),
                                    instance: del.i,
                                }));
                                self.touch(&del.n);
                            },
                            (Prepared::Refresh(refresh), Outcome::Refreshed(observed)) => {
                                self.refreshed.insert(refresh.i);
                                let Some(obs) = observed else {
                                    self.index(&refresh.n, &refresh.inst, false);
                                    self.state.nodes.get_mut(&refresh.n).unwrap().take_instance(refresh.i);
                                    self.refresh_report.vanished += 1;
                                    self.removed.insert(refresh.n.clone());
                                    self.log(Event::Vanished(VanishedEvent {
                                        node: refresh.n.clone(),
                                        descriptor: refresh.inst.def.descriptor.clone(),
                                        type_id: refresh.inst.def.type_id.clone(),
                                        instance: refresh.i,
                                    }));
                                    self.touch(&refresh.n);
                                    break 'complete Ok(None);
                                };
                                let schema = self.schema_for(&refresh.inst.def.type_id).clone();
                                let mut inputs = Value::from(obs.inputs);
                                for p in self.ephemeral_input_paths(&refresh.inst.def, &refresh.inst.inputs) {
                                    if let Some(kept) = refresh.inst.inputs.at(&p) {
                                        inputs.set(&p, kept.clone());
                                    }
                                }
                                let inputs = self.strip_ephemeral_inputs(&refresh.inst.def, inputs);
                                let live = Value::from(obs.outputs);
                                let outputs = schema.strip_ephemeral(live.clone());
                                let drifted =
                                    self.blank_ephemeral(&refresh.inst.def, inputs.clone()) !=
                                        self.blank_ephemeral(&refresh.inst.def, refresh.inst.inputs.clone());
                                if !schema.has_ephemeral_outputs() {
                                    self.live.insert(refresh.i, live);
                                }
                                let ns = self.state.nodes.get_mut(&refresh.n).unwrap();
                                let is_current = ns.current.as_ref().is_some_and(|c| c.id == refresh.i);
                                if is_current {
                                    ns.last_inputs = Some(inputs.clone());
                                }
                                let stored = ns.instance_mut(refresh.i).unwrap();
                                stored.inputs = inputs;
                                stored.outputs = outputs;
                                stored.provider_state = Value::from(obs.provider_state);
                                self.refresh_report.refreshed += 1;
                                if drifted {
                                    self.refresh_report.drifted += 1;
                                }
                                self.log(Event::Refreshed(RefreshedEvent {
                                    node: refresh.n.clone(),
                                    descriptor: refresh.inst.def.descriptor.clone(),
                                    type_id: refresh.inst.def.type_id.clone(),
                                    instance: refresh.i,
                                    drifted: drifted,
                                }));
                                self.touch(&refresh.n);
                            },
                            (p, o) => {
                                break 'complete Err(
                                    ApplyError::Corrupt(
                                        format!("{} returned an outcome of another kind: {o:?}", p.node()),
                                    ),
                                );
                            },
                        },
                        Err(OpError::Partial(partial)) if !self.dry() => {
                            let e = fail(self, &p, OpError::Failed(partial.error));
                            match p {
                                Prepared::Create(create) => {
                                    self.commit_create(
                                        &create.n,
                                        &create.def,
                                        create.inputs,
                                        *partial.created,
                                        true,
                                    );
                                },
                                Prepared::Update(update) => {
                                    self.commit_update(
                                        &update.n,
                                        &update.def,
                                        &update.cur,
                                        update.inputs,
                                        *partial.created,
                                        true,
                                    );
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
                        Err(OpError::Partial(partial)) => {
                            break 'complete Ok(Some(fail(self, &p, OpError::Failed(partial.error))));
                        },
                        Err(e) => {
                            break 'complete Ok(Some(fail(self, &p, e)));
                        },
                    }
                    Ok(None)
                };
                match completed {
                    Ok(None) => { },
                    Ok(Some(e)) | Err(e) => {
                        if let Some(e) = self.record(&node, e) {
                            errors.push((seq, e));
                            halted = true;
                        }
                    },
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
                Some(Stall::Blocked(blocked)) => return self.failures(blocked, None),
                Some(Stall::Error(e)) => return self.failures(Vec::new(), Some(e)),
                None => return self.failures(Vec::new(), None),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Fresh {
    pub dirty: bool,
}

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
    Fresh(Fresh),
    Replace,
    Update,
}

impl Plan {
    pub(super) fn acts(&self) -> bool {
        return !matches!(self, Plan::Clean | Plan::Fresh(Fresh { dirty: false }));
    }

    fn intent(&self, forced: bool) -> Option<Intent> {
        return match self {
            Plan::Clean | Plan::Fresh(Fresh { dirty: false }) => None,
            Plan::Fresh(Fresh { dirty: true }) => Some(Intent::Create),
            Plan::Update => Some(Intent::Update),
            Plan::Expand => Some(Intent::Expand),
            Plan::Replace => Some(Intent::Replace(ReplaceIntent {
                forced: forced,
                reason: None,
            })),
        };
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return match self {
            Plan::Fresh(Fresh { dirty: true }) => f.write_str("fresh"),
            Plan::Fresh(Fresh { dirty: false }) => f.write_str("fresh, unchanged"),
            Plan::Clean => f.write_str("clean"),
            Plan::Update => f.write_str("update"),
            Plan::Replace => f.write_str("replace"),
            Plan::Expand => f.write_str("expand"),
        };
    }
}

#[allow(clippy::large_enum_variant)]
enum Prepared {
    Create(PreparedCreate),
    Delete(PreparedDelete),
    Refresh(PreparedRefresh),
    Update(PreparedUpdate),
}

impl Prepared {
    fn action(&self) -> (Op, Option<InstanceId>) {
        return match self {
            Prepared::Create(_) => (Op::Create, None),
            Prepared::Update(update) => (Op::Update, Some(update.cur.id)),
            Prepared::Delete(del) => (Op::Delete, Some(del.i)),
            Prepared::Refresh(refresh) => (Op::Refresh, Some(refresh.i)),
        };
    }

    fn def(&self) -> &NodeDef {
        return match self {
            Prepared::Create(create) => &create.def,
            Prepared::Update(update) => &update.def,
            Prepared::Delete(del) => &del.inst.def,
            Prepared::Refresh(refresh) => &refresh.inst.def,
        };
    }

    fn node(&self) -> &NodeId {
        return match self {
            Prepared::Create(create) => &create.n,
            Prepared::Update(update) => &update.n,
            Prepared::Delete(del) => &del.n,
            Prepared::Refresh(refresh) => &refresh.n,
        };
    }
}

struct PreparedCreate {
    def: Arc<NodeDef>,
    inputs: Value,
    n: NodeId,
}

struct PreparedDelete {
    i: InstanceId,
    inst: Instance,
    n: NodeId,
    params: Value,
    view: Option<InstanceView>,
}

struct PreparedRefresh {
    i: InstanceId,
    inst: Instance,
    n: NodeId,
    view: InstanceView,
}

struct PreparedUpdate {
    cur: Instance,
    def: Arc<NodeDef>,
    inputs: Value,
    n: NodeId,
    prior: Prior,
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
