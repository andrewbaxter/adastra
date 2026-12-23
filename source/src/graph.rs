use {
    crate::{
        error::ApplyError,
        node::{
            ChangePolicy,
            Edge,
            NodeDef,
            NodeId,
        },
        resource::Registry,
    },
    serde::{
        Deserialize,
        Serialize,
    },
    std::collections::{
        BTreeMap,
        BTreeSet,
    },
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Graph {
    pub edges: Vec<Edge>,
    pub nodes: Vec<NodeDef>,
    pub root: Vec<NodeId>,
}

impl Graph {
    pub fn add(&mut self, def: impl Into<NodeDef>) {
        self.nodes.push(def.into());
    }

    pub fn add_root(&mut self, def: impl Into<NodeDef>) {
        let def = def.into();
        self.root.push(def.id.clone());
        self.nodes.push(def);
    }

    pub fn edge(mut self, after: crate::node::EventRef, before: crate::node::EventRef) -> Graph {
        self.edges.push(Edge::new(after, before));
        return self;
    }

    pub fn new() -> Graph {
        return Graph::default();
    }

    pub fn node(mut self, def: impl Into<NodeDef>) -> Graph {
        self.nodes.push(def.into());
        return self;
    }

    pub fn root_node(mut self, def: impl Into<NodeDef>) -> Graph {
        self.add_root(def);
        return self;
    }

    pub(crate) fn validate(&self, registry: &Registry) -> Result<ValidGraph, ApplyError> {
        return self.validate_within(registry, &|_| false);
    }

    pub(crate) fn validate_within(
        &self,
        registry: &Registry,
        outer: &dyn Fn(&NodeId) -> bool,
    ) -> Result<ValidGraph, ApplyError> {
        let mut nodes: BTreeMap<NodeId, NodeDef> = BTreeMap::new();
        for def in &self.nodes {
            def.id.check().map_err(ApplyError::Invalid)?;
            if nodes.insert(def.id.clone(), def.clone()).is_some() {
                return Err(ApplyError::Invalid(format!("duplicate node id {}", def.id)));
            }
        }
        for id in &self.root {
            if !nodes.contains_key(id) {
                return Err(ApplyError::Invalid(format!("root references unknown node {id}")));
            }
        }
        for edge in &self.edges {
            let owner = edge.after.node().clone();
            match nodes.get_mut(&owner) {
                Some(def) => def.edges.push(edge.clone()),
                None => {
                    return Err(
                        ApplyError::Invalid(
                            format!("edge {} after {} names unknown node {owner}", edge.after, edge.before),
                        ),
                    );
                },
            }
        }
        for def in nodes.values() {
            if def.descriptor.trim().is_empty() {
                return Err(ApplyError::Invalid(format!("{}: a node needs a descriptor", def.id)));
            }
            match &def.inline {
                Some(inline) if inline.implementation.is_none() => {
                    return Err(ApplyError::Invalid(format!("{}: an inline node needs its implementation", def.id)));
                },
                Some(_) => { },
                None => {
                    registry.kind(&def.type_id)?;
                },
            }
            for o in &def.overrides {
                if o.policy == Some(ChangePolicy::Update) {
                    return Err(
                        ApplyError::Invalid(
                            format!(
                                "{}: override of {} to update is not allowed; only replace or inert",
                                def.id,
                                o.path
                            ),
                        ),
                    );
                }
            }
            for expr in [&def.inputs, &def.delete_params, &def.provider_config] {
                for (_, r) in expr.refs() {
                    if !nodes.contains_key(&r.node) && !outer(&r.node) {
                        return Err(ApplyError::Invalid(format!("{} references unknown node {}", def.id, r.node)));
                    }
                }
            }
            for edge in &def.edges {
                if edge.after.node() != &def.id {
                    return Err(
                        ApplyError::Invalid(
                            format!("{}: edge {} after {} belongs to another node", def.id, edge.after, edge.before),
                        ),
                    );
                }
                if !nodes.contains_key(edge.before.node()) && !outer(edge.before.node()) {
                    return Err(
                        ApplyError::Invalid(
                            format!("{}: edge references unknown node {}", def.id, edge.before.node()),
                        ),
                    );
                }
            }
        }
        let mut marks = BTreeMap::new();
        for id in nodes.keys() {
            #[derive(Clone, Copy, PartialEq)]
            enum Mark {
                Done,
                Open,
            }

            fn visit(
                id: &NodeId,
                nodes: &BTreeMap<NodeId, NodeDef>,
                marks: &mut BTreeMap<NodeId, Mark>,
                stack: &mut Vec<NodeId>,
            ) -> Result<(), ApplyError> {
                match marks.get(id) {
                    Some(Mark::Done) => return Ok(()),
                    Some(Mark::Open) => {
                        let start = stack.iter().position(|x| x == id).unwrap_or(0);
                        let mut cycle: Vec<NodeId> = stack[start..].to_vec();
                        cycle.push(id.clone());
                        return Err(ApplyError::ReferenceCycle(cycle));
                    },
                    None => { },
                }
                marks.insert(id.clone(), Mark::Open);
                stack.push(id.clone());
                if let Some(def) = nodes.get(id) {
                    for t in def.inputs.ref_nodes().into_iter().chain(def.provider_config.ref_nodes()) {
                        visit(&t, nodes, marks, stack)?;
                    }
                }
                stack.pop();
                marks.insert(id.clone(), Mark::Done);
                return Ok(());
            }

            visit(id, &nodes, &mut marks, &mut Vec::new())?;
        }
        for def in nodes.values() {
            for target in def.delete_params.ref_nodes() {
                let mut seen = BTreeSet::new();
                let mut stack = vec![target.clone()];
                while let Some(id) = stack.pop() {
                    if id == def.id {
                        return Err(ApplyError::ReferenceCycle(vec![def.id.clone(), target, def.id.clone()]));
                    }
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    if let Some(d) = nodes.get(&id) {
                        for expr in [&d.inputs, &d.delete_params, &d.provider_config] {
                            stack.extend(expr.strong_ref_nodes());
                        }
                    }
                }
            }
        }
        let mut wanted = BTreeSet::new();
        let mut stack: Vec<NodeId> = self.root.to_vec();
        while let Some(id) = stack.pop() {
            if !wanted.insert(id.clone()) {
                continue;
            }
            if let Some(def) = nodes.get(&id) {
                for expr in [&def.inputs, &def.delete_params, &def.provider_config] {
                    for t in expr.strong_ref_nodes() {
                        if !wanted.contains(&t) {
                            stack.push(t);
                        }
                    }
                }
            }
        }
        return Ok(ValidGraph {
            root: self.root.clone(),
            nodes: nodes,
            wanted: wanted,
        });
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValidGraph {
    pub(crate) nodes: BTreeMap<NodeId, NodeDef>,
    pub(crate) root: Vec<NodeId>,
    pub(crate) wanted: BTreeSet<NodeId>,
}
