use crate::error::ApplyError;
use crate::graph::Graph;
use crate::node::NodeId;
use crate::observe::{
    Event,
    Observer,
};
use crate::resource::{
    OpContext,
    Registry,
};
use crate::state::{
    HeldRef,
    Instance,
    InstanceId,
    NodeState,
    State,
};
use crate::value::{
    Json,
    json_set,
};

pub fn import(
    graph: &Graph,
    state: &mut State,
    registry: &Registry,
    node: &NodeId,
    id: &Json,
    observer: &mut dyn Observer,
) -> Result<InstanceId, ApplyError> {
    if state.is_sanitized() {
        return Err(ApplyError::Sanitized);
    }
    let valid = graph.validate(registry)?;
    let Some(def) = valid.nodes.get(node) else {
        return Err(ApplyError::Invalid(format!("cannot import {node}: not in graph")));
    };
    if state.current(node).is_some() {
        return Err(ApplyError::Invalid(format!("cannot import {node}: it has a current instance")));
    }
    let ty = registry.get(&def.type_id)?;
    let ctx = OpContext {
        node: node.clone(),
        descriptor: def.descriptor.clone(),
    };
    let observed = ty.import(&ctx, id).map_err(|e| ApplyError::Op {
        node: node.to_string(),
        descriptor: def.descriptor.clone(),
        action: "import",
        source: e,
    })?;
    let schema = ty.schema();
    let mut inputs = observed.inputs;
    for (p, r) in def.inputs.refs() {
        let target = &valid.nodes[&r.node];
        if registry.get(&target.type_id)?.schema().output_expiring(&r.path) {
            json_set(&mut inputs, &p, Json::Null);
        }
    }
    let mut refs: Vec<HeldRef> = Vec::new();
    for (_, r) in def.inputs.refs() {
        let h = HeldRef {
            node: r.node.clone(),
            instance: state.current(&r.node).map(|c| c.id),
            strong: !r.weak,
        };
        if !refs.contains(&h) {
            refs.push(h);
        }
    }
    for (_, r) in def.delete_params.refs() {
        let instance = if r.weak {
            None
        } else {
            state.current(&r.node).map(|c| c.id)
        };
        let h = HeldRef {
            node: r.node.clone(),
            instance: instance,
            strong: !r.weak,
        };
        if !refs.contains(&h) {
            refs.push(h);
        }
    }
    let iid = state.alloc();
    let inst = Instance {
        id: iid,
        def: def.clone(),
        inputs: inputs.clone(),
        outputs: schema.strip_expiring(observed.outputs),
        provider_state: observed.provider_state,
        refs: refs,
    };
    let ns = state.nodes.entry(node.clone()).or_insert_with(|| NodeState::new(def.clone()));
    ns.def = def.clone();
    ns.last_inputs = Some(inputs);
    ns.current = Some(inst);
    observer.event(Event::Imported {
        node: node.clone(),
        descriptor: def.descriptor.clone(),
        instance: iid,
    });
    return Ok(iid);
}
