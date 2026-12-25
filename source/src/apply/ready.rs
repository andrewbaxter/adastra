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
        },
        state::InstanceId,
    },
    std::{
        collections::{
            BTreeSet,
            HashMap,
        },
        fmt,
    },
    super::engine::{
        Engine,
        Plan,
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

    fn chain_items(&self, t: &NodeId, out: &mut Vec<Item>) {
        let w = &self.work[t];
        if self.failed.contains_key(t) {
            out.push(Item::Act(t.clone()));
            return;
        }
        if !w.active() {
            out.push(Item::Plan(t.clone()));
            return;
        }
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
        if !self.settled_with_ephemeral(t) {
            return;
        }
        let Some(cur) = self.state.current(t) else {
            return;
        };
        let def = cur.def.clone();
        for (_, r) in self.ephemeral_refs(&def) {
            self.chain_items(&r.node, out);
        }
    }

    pub(super) fn demand(&mut self, item: &Item) -> bool {
        let before = self.demands;
        let d = self.deps(item);
        for t in &d.chains {
            self.demand_chain(t);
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
            self.log(Event::Demanded(DemandedEvent {
                node: t.clone(),
                descriptor: d,
            }));
            self.ensure_deposed(t);
            self.touch(t);
        }
        if !self.settled_with_ephemeral(t) {
            return;
        }
        let Some(cur) = self.state.current(t) else {
            return;
        };
        let def = cur.def.clone();
        for (_, r) in self.ephemeral_refs(&def) {
            self.demand_chain(&r.node);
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
                        d.chains.push(r.node.clone());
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
                    for (_, r) in self.ephemeral_refs(&inst.def) {
                        d.chains.push(r.node);
                    }
                }
            },
            Item::Refresh(refresh) => {
                if let Some(inst) = self.state.nodes[&refresh.node].instance(refresh.instance) {
                    for (_, r) in self.ephemeral_refs(&inst.def) {
                        d.chains.push(r.node);
                    }
                    for (_, r) in inst.def.provider_config.refs() {
                        d.chains.push(r.node.clone());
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
            self.work.get_mut(n).unwrap().deposed_now = Some(id);
            self.log(Event::Deposed(DeposedEvent {
                node: n.clone(),
                descriptor: d,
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

    fn settled_with_ephemeral(&self, t: &NodeId) -> bool {
        let w = &self.work[t];
        let settled = match w.plan {
            None => false,
            Some(Plan::Clean) => true,
            Some(_) => w.acted,
        };
        if !settled {
            return false;
        }
        let Some(cur) = self.state.current(t) else {
            return false;
        };
        return !self.live.contains_key(&cur.id) && self.node_has_ephemeral(t);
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
