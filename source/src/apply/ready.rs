use {
    crate::{
        error::ApplyError,
        node::{
            ChangePolicy,
            EventRef,
            NodeId,
        },
        observe::{
            DemandedEvent,
            DeposedEvent,
            Event,
            Intent,
            PlannedEvent,
        },
        state::InstanceId,
        value::{
            Path,
            Value,
        },
    },
    std::{
        collections::{
            BTreeSet,
            HashMap,
        },
        fmt,
    },
    super::{
        Change,
        engine::{
            Engine,
            Plan,
        },
    },
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeleteItem {
    pub instance: InstanceId,
    pub node: NodeId,
}

#[derive(Default)]
struct Deps {
    chains: Vec<NodeId>,
    events: Vec<EventRef>,
    items: Vec<Item>,
    needs: Vec<NodeId>,
    recomputes: Vec<NodeId>,
}

pub(super) enum Gone {
    Available,
    Lost,
    Sources(Vec<NodeId>),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Item {
    Act(NodeId),
    Delete(DeleteItem),
    Plan(NodeId),
    Refresh(RefreshItem),
}

impl Item {
    pub(super) fn key(&self) -> (NodeId, u8, u64) {
        return match self {
            Item::Plan(n) => (n.clone(), 0, 0),
            Item::Act(n) => (n.clone(), 1, 0),
            Item::Delete(del) => (del.node.clone(), 2, del.instance.0),
            Item::Refresh(refresh) => (refresh.node.clone(), 3, refresh.instance.0),
        };
    }

    pub(super) fn node(&self) -> &NodeId {
        return match self {
            Item::Plan(n) | Item::Act(n) => n,
            Item::Delete(del) => &del.node,
            Item::Refresh(refresh) => &refresh.node,
        };
    }
}

impl fmt::Display for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return match self {
            Item::Plan(n) => write!(f, "plan {n}"),
            Item::Act(n) => write!(f, "{n}"),
            Item::Delete(del) => write!(f, "{}.delete{}", del.node, del.instance),
            Item::Refresh(refresh) => write!(f, "refresh {}{}", refresh.node, refresh.instance),
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RefreshItem {
    pub instance: InstanceId,
    pub node: NodeId,
}

pub(super) enum Stall {
    Blocked(Vec<NodeId>),
    Error(ApplyError),
    Unfuse(NodeId),
}

impl Engine<'_> {
    pub(super) fn blockers(&self, item: &Item) -> Vec<Item> {
        return self.blockers_with(item, true);
    }

    fn blockers_with(&self, item: &Item, deposed_block: bool) -> Vec<Item> {
        let d = self.deps(item);
        let mut out = d.items;
        for t in &d.chains {
            self.chain_items(t, &mut out);
        }
        for t in &d.needs {
            self.need_items(t, &mut out);
        }
        for t in &d.recomputes {
            if self.recomputable(t) {
                self.need_items(t, &mut out);
            }
        }
        for ev in &d.events {
            let m = ev.node().clone();
            let Some(w) = self.work.get(&m) else {
                continue;
            };
            if w.plan.is_none() {
                out.push(Item::Plan(m));
                continue;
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
                            out.push(Item::Delete(DeleteItem {
                                node: m,
                                instance: sc,
                            }));
                        }
                    }
                },
                EventRef::PreviousDelete(_) => {
                    if let Some(ns) = self.state.nodes.get(&m) {
                        for p in &ns.previous {
                            out.push(Item::Delete(DeleteItem {
                                node: m.clone(),
                                instance: p.id,
                            }));
                        }
                    }
                },
            }
        }
        if deposed_block && let Item::Delete(del) = item {
            let w = &self.work[&del.node];
            if w.deposed_now == Some(del.instance) && !w.acted {
                let mut seen = BTreeSet::new();
                let mut stack = vec![Item::Act(del.node.clone())];
                let mut waits = false;
                while let Some(x) = stack.pop() {
                    if x == *item {
                        waits = true;
                        break;
                    }
                    if !seen.insert(x.clone()) {
                        continue;
                    }
                    stack.extend(self.blockers_with(&x, false));
                }
                if !waits {
                    out.push(Item::Act(del.node.clone()));
                }
            }
        }
        out.sort();
        out.dedup();
        return out;
    }

    fn chain_items(&self, t: &NodeId, out: &mut Vec<Item>) -> bool {
        let w = &self.work[t];
        if self.failed.contains_key(t) {
            out.push(Item::Act(t.clone()));
            return false;
        }
        if !w.active() {
            out.push(Item::Plan(t.clone()));
            return false;
        }
        match w.plan {
            None => {
                out.push(Item::Plan(t.clone()));
                return false;
            },
            Some(Plan::Clean) => { },
            Some(_) if !w.acted => {
                out.push(Item::Act(t.clone()));
                return false;
            },
            Some(_) => { },
        }
        return true;
    }

    pub(super) fn demand(&mut self, item: &Item) -> bool {
        let before = self.demands;
        let d = self.deps(item);
        for t in &d.chains {
            self.demand_chain(t);
        }
        for t in &d.needs {
            self.demand_need(t, item.node(), true);
        }
        for t in &d.recomputes {
            if self.recomputable(t) {
                self.demand_need(t, item.node(), false);
            }
        }
        return self.demands != before;
    }

    fn demand_chain(&mut self, t: &NodeId) {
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
            let type_id = w.def.type_id.clone();
            self.log(Event::Demanded(DemandedEvent {
                node: t.clone(),
                descriptor: d,
                type_id: type_id,
            }));
            self.ensure_deposed(t);
            self.touch(t);
        }
    }

    fn demand_need(&mut self, t: &NodeId, by: &NodeId, regenerate: bool) {
        self.demand_chain(t);
        let w = &self.work[t];
        let settled = match w.plan {
            None => false,
            Some(Plan::Clean) => w.active(),
            Some(_) => w.acted,
        };
        if !settled {
            return;
        }
        match self.gone_sources(t) {
            Gone::Available => { },
            Gone::Sources(sources) => {
                for s in sources {
                    self.demand_need(&s, by, regenerate);
                }
            },
            Gone::Lost if regenerate => {
                let w = self.work.get_mut(t).unwrap();
                if w.acted {
                    return;
                }
                w.plan = Some(Plan::Update);
                w.changed = vec![Change {
                    path: Path::root(),
                    before: Some(Value::String("ephemeral outputs no longer exist".into())),
                    after: Some(Value::String(format!("regenerated for {by}"))),
                    sensitive: false,
                }];
                w.forced = false;
                let d = w.def.descriptor.clone();
                let type_id = w.def.type_id.clone();
                self.demands += 1;
                self.log(Event::Planned(PlannedEvent {
                    node: t.clone(),
                    descriptor: d,
                    type_id: type_id,
                    plan: Intent::Update,
                }));
                let mut stale = BTreeSet::from([t.clone()]);
                let mut stack = vec![t.clone()];
                while let Some(m) = stack.pop() {
                    let readers: Vec<NodeId> = self.work.iter().filter(|(n, rw)| {
                        return !stale.contains(*n) && !rw.acted && rw.plan.is_some() &&
                            !self.in_flight.contains(&Item::Act((*n).clone())) &&
                            [&rw.def.inputs, &rw.def.provider_config, &rw.def.delete_params]
                                .into_iter()
                                .chain(rw.expansion.as_ref().map(|x| &x.outputs))
                                .any(|e| e.refs().iter().any(|(_, r)| r.node == m));
                    }).map(|(n, _)| n.clone()).collect();
                    for r in readers {
                        let rw = self.work.get_mut(&r).unwrap();
                        rw.plan = None;
                        rw.changed.clear();
                        rw.forced = false;
                        self.touch(&r);
                        stale.insert(r.clone());
                        stack.push(r);
                    }
                }
                self.touch(t);
            },
            Gone::Lost => { },
        }
    }

    fn deps(&self, item: &Item) -> Deps {
        let mut d = Deps::default();
        match item {
            Item::Plan(n) => {
                let w = &self.work[n];
                let def = &w.def;
                let active = w.active();
                let schema = self.schema_for(&def.type_id);
                for (path, r) in def.inputs.refs() {
                    let t = &self.work[&r.node];
                    let inert =
                        schema
                            .input_policy(&def.id, &path, &def.overrides)
                            .is_ok_and(|p| p == ChangePolicy::Inert);
                    let Some(t_plan) = t.plan else {
                        d.items.push(Item::Plan(r.node.clone()));
                        continue;
                    };
                    if !active || inert {
                        continue;
                    }
                    if t_plan.acts() && !t.acted {
                        if !self.strongly_depends_on_deposed(n, &r.node) {
                            d.chains.push(r.node.clone());
                        }
                    } else if self.target_ephemeral(&r.node, &r.target) {
                        d.recomputes.push(r.node.clone());
                    }
                }
            },
            Item::Act(n) => {
                let w = &self.work[n];
                let def = &w.def;
                for (_, r) in def.inputs.refs() {
                    d.chains.push(r.node.clone());
                }
                for (_, r) in def.provider_config.refs() {
                    d.chains.push(r.node.clone());
                }
                for (_, r) in def.delete_params.refs() {
                    if !r.weak {
                        d.chains.push(r.node.clone());
                    }
                }
                if let Some(x) = &w.expansion {
                    for (_, r) in x.outputs.refs() {
                        d.chains.push(r.node.clone());
                    }
                    for root in &x.roots {
                        d.chains.push(root.clone());
                    }
                }
                let updating = w.plan == Some(Plan::Update);
                let schema = self.schema_for(&def.type_id);
                for (p, r) in def.inputs.refs() {
                    if self.target_ephemeral(&r.node, &r.target) && !(updating && schema.input_ephemeral(&p)) {
                        d.needs.push(r.node.clone());
                    }
                }
                let mut read = vec![&def.provider_config];
                if let Some(x) = &w.expansion {
                    read.push(&x.outputs);
                }
                for expr in read {
                    for (_, r) in expr.refs() {
                        if self.target_ephemeral(&r.node, &r.target) {
                            d.needs.push(r.node.clone());
                        }
                    }
                }
                if updating && let Some(cur) = self.state.current(n) {
                    for (_, r) in self.plain_ephemeral_refs(&cur.def) {
                        d.needs.push(r.node);
                    }
                }
                for e in &def.edges {
                    if e.after == EventRef::Node(n.clone()) {
                        d.events.push(e.before.clone());
                    }
                }
            },
            Item::Delete(del) => {
                if let Some(dependents) = self.strong_dependents.get(&(del.node.clone(), del.instance)) {
                    for (dn, di) in dependents {
                        let dw = &self.work[dn];
                        match dw.plan {
                            None => d.items.push(Item::Plan(dn.clone())),
                            Some(plan) => {
                                let is_current = self.state.current(dn).is_some_and(|c| c.id == *di);
                                if !is_current || !dw.wanted {
                                    d.items.push(Item::Delete(DeleteItem {
                                        node: dn.clone(),
                                        instance: *di,
                                    }));
                                } else if matches!(plan, Plan::Update | Plan::Expand) && !dw.acted {
                                    d.items.push(Item::Act(dn.clone()));
                                }
                            },
                        }
                    }
                }
                let w = &self.work[&del.node];
                let is_start = w.start_current == Some(del.instance);
                let ns = &self.state.nodes[&del.node];
                let is_prev = ns.previous.iter().any(|p| p.id == del.instance);
                for e in &w.def.edges {
                    let matches = match &e.after {
                        EventRef::Delete(_) => is_start,
                        EventRef::PreviousDelete(_) => is_prev,
                        EventRef::Node(_) => false,
                    };
                    if matches {
                        d.events.push(e.before.clone());
                    }
                }
                if let Some(inst) = ns.instance(del.instance) {
                    for (_, r) in inst.def.delete_params.refs() {
                        d.chains.push(r.node.clone());
                    }
                    for (_, r) in inst.def.provider_config.refs() {
                        d.chains.push(r.node.clone());
                    }
                    for expr in [&inst.def.delete_params, &inst.def.provider_config] {
                        for (_, r) in expr.refs() {
                            if self.target_ephemeral(&r.node, &r.target) {
                                d.needs.push(r.node.clone());
                            }
                        }
                    }
                    if inst.expansion.is_none() {
                        for (_, r) in self.plain_ephemeral_refs(&inst.def) {
                            d.chains.push(r.node.clone());
                            d.needs.push(r.node);
                        }
                    }
                }
            },
            Item::Refresh(refresh) => {
                if let Some(inst) = self.state.nodes[&refresh.node].instance(refresh.instance) &&
                    inst.expansion.is_none() {
                    for (_, r) in self.plain_ephemeral_refs(&inst.def) {
                        d.chains.push(r.node.clone());
                        d.needs.push(r.node);
                    }
                    for (_, r) in inst.def.provider_config.refs() {
                        d.chains.push(r.node.clone());
                        if self.target_ephemeral(&r.node, &r.target) {
                            d.needs.push(r.node.clone());
                        }
                    }
                }
            },
        }
        return d;
    }

    pub(super) fn ensure_deposed(&mut self, n: &NodeId) {
        let w = &self.work[n];
        if !w.active() || w.plan != Some(Plan::Replace) || w.deposed_now.is_some() || w.acted {
            return;
        }
        let Some(ns) = self.state.nodes.get_mut(n) else {
            return;
        };
        if let Some(id) = ns.depose() {
            let d = w.def.descriptor.clone();
            let type_id = w.def.type_id.clone();
            self.work.get_mut(n).unwrap().deposed_now = Some(id);
            self.log(Event::Deposed(DeposedEvent {
                node: n.clone(),
                descriptor: d,
                type_id: type_id,
                instance: id,
            }));
            self.touch(n);
        }
    }

    pub(super) fn gc_candidates(&self) -> Vec<Item> {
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
            if let Some(c) = self.state.current(n) && (self.mode.deletes() || w.start_current != Some(c.id)) {
                out.push(Item::Delete(DeleteItem {
                    node: n.clone(),
                    instance: c.id,
                }));
            }
        }
        return out;
    }

    pub(super) fn gone_sources(&self, t: &NodeId) -> Gone {
        let Some(cur) = self.state.current(t) else {
            return Gone::Available;
        };
        if self.live.contains_key(&cur.id) {
            return Gone::Available;
        }
        if let Some(x) = &cur.expansion {
            if !self.node_has_ephemeral(t) {
                return Gone::Available;
            }
            return Gone::Sources(
                x
                    .outputs
                    .refs()
                    .into_iter()
                    .filter(|(_, r)| self.target_ephemeral(&r.node, &r.target))
                    .map(|(_, r)| r.node.clone())
                    .collect(),
            );
        }
        let schema = self.schema_for(&cur.def.type_id);
        if !schema.has_ephemeral_outputs() {
            return Gone::Available;
        }
        return Gone::Lost;
    }

    pub(super) fn is_pending(&self, item: &Item) -> bool {
        if self.failed.contains_key(item.node()) {
            return false;
        }
        return match item {
            Item::Plan(n) => self.work[n].plan.is_none(),
            Item::Act(n) => {
                let w = &self.work[n];
                return matches!(w.plan, Some(p) if p != Plan:: Clean) && w.active() && !w.acted;
            },
            Item::Delete(del) => {
                if !self.mode.deletes() {
                    return false;
                }
                let Some(ns) = self.state.nodes.get(&del.node) else {
                    return false;
                };
                if ns.instance(del.instance).is_none() {
                    return false;
                }
                let is_current = ns.current.as_ref().is_some_and(|c| c.id == del.instance);
                return !is_current || !self.work[&del.node].active();
            },
            Item::Refresh(refresh) => {
                let exists =
                    self.state.nodes.get(&refresh.node).is_some_and(|ns| ns.instance(refresh.instance).is_some());
                return exists && !self.refreshed.contains(&refresh.instance) &&
                    !self.live.contains_key(&refresh.instance);
            },
        };
    }

    fn need_items(&self, t: &NodeId, out: &mut Vec<Item>) {
        if !self.chain_items(t, out) {
            return;
        }
        match self.gone_sources(t) {
            Gone::Available => { },
            Gone::Sources(sources) => {
                for s in sources {
                    self.need_items(&s, out);
                }
            },
            Gone::Lost => out.push(Item::Act(t.clone())),
        }
    }

    pub(super) fn recomputable(&self, t: &NodeId) -> bool {
        if self.state.current(t).is_none() {
            return false;
        }
        return match self.gone_sources(t) {
            Gone::Available => true,
            Gone::Lost => false,
            Gone::Sources(sources) => sources.iter().all(|s| self.recomputable(s)),
        };
    }

    pub(super) fn stall_error(&self) -> Option<Stall> {
        let mut all = Vec::new();
        for (n, w) in &self.work {
            if self.failed.contains_key(n) {
                continue;
            }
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
                let item = self.mode.instance_item(n, i.id);
                if self.is_pending(&item) {
                    all.push(item);
                }
            }
        }
        all.extend(self.gc_candidates());
        if all.is_empty() {
            return None;
        }
        let mut waits: Vec<Vec<Item>> = all.iter().map(|item| self.blockers(item)).collect();
        if !self.failed.is_empty() {
            let index: HashMap<&Item, usize> = all.iter().enumerate().map(|(i, it)| (it, i)).collect();
            let mut blocked = vec![
                false;
                all.len()
            ];
            loop {
                let mut changed = false;
                for i in 0 .. all.len() {
                    if blocked[i] {
                        continue;
                    }
                    if waits[i].iter().any(|b| {
                        return self.failed.contains_key(b.node()) || index.get(b).is_some_and(|&j| blocked[j]);
                    }) {
                        blocked[i] = true;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            let mut nodes: Vec<NodeId> =
                all.iter().zip(&blocked).filter(|(_, b)| **b).map(|(it, _)| it.node().clone()).collect();
            nodes.sort();
            nodes.dedup();
            let keep: Vec<usize> = (0 .. all.len()).filter(|&i| !blocked[i]).collect();
            all = keep.iter().map(|&i| all[i].clone()).collect();
            waits = keep.iter().map(|&i| std::mem::take(&mut waits[i])).collect();
            if all.is_empty() {
                return Some(Stall::Blocked(nodes));
            }
        }
        let index: HashMap<Item, usize> = all.iter().cloned().enumerate().map(|(i, it)| (it, i)).collect();
        let adj: Vec<Vec<usize>> =
            waits.iter().map(|b| b.iter().filter_map(|other| index.get(other).copied()).collect()).collect();
        let cycles: Vec<Vec<usize>> = {
            struct T<'a> {
                adj: &'a [Vec<usize>],
                index: Vec<Option<usize>>,
                low: Vec<usize>,
                next: usize,
                on_stack: Vec<bool>,
                out: Vec<Vec<usize>>,
                stack: Vec<usize>,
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

                    strong(&mut t, v);
                }
            }
            t.out
        }.into_iter().filter(|c| c.len() > 1 || adj[c[0]].contains(&c[0])).collect();
        let describe = |i: usize| -> String {
            return match &all[i] {
                Item::Act(n) => match self.work[n].plan {
                    Some(Plan::Update) => format!("update {n}"),
                    Some(Plan::Expand) => format!("expand {n}"),
                    _ => format!("create {n}"),
                },
                other => other.to_string(),
            };
        };
        if !cycles.is_empty() {
            let unfuse = cycles.iter().flatten().filter_map(|&i| match &all[i] {
                Item::Act(n) if self.work[n].plan == Some(Plan::Update) => Some(n.clone()),
                _ => None,
            }).min();
            if let Some(n) = unfuse {
                return Some(Stall::Unfuse(n));
            }
            let mut out = Vec::new();
            for c in cycles {
                let mut members: Vec<usize> = c;
                members.sort();
                for i in members {
                    let on: Vec<String> = adj[i].iter().map(|&j| describe(j)).collect();
                    out.push(format!("{} waits on [{}]", describe(i), on.join(", ")));
                }
            }
            return Some(Stall::Error(ApplyError::Cycle(out)));
        }
        let out = all.iter().enumerate().map(|(i, _)| {
            let on: Vec<String> = waits[i].iter().map(|w| w.to_string()).collect();
            format!("{} waits on [{}]", describe(i), on.join(", "))
        }).collect();
        return Some(Stall::Error(ApplyError::Stalled(out)));
    }

    pub(super) fn strongly_depends_on_deposed(&self, reader: &NodeId, target: &NodeId) -> bool {
        let Some(deposed) = self.work[target].deposed_now else {
            return false;
        };
        return self.state.current(reader).is_some_and(|cur| {
            return cur.refs.iter().any(|r| r.strong && &r.node == target && r.instance == Some(deposed));
        });
    }
}
