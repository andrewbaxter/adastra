use crate::error::{
    ApplyError,
    Op,
};
use crate::graph::Graph;
use crate::node::NodeId;
use crate::apply::Options;
use crate::observe::Event;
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
    Value,
};

pub fn import(
    graph: &Graph,
    state: &mut State,
    registry: &Registry,
    node: &NodeId,
    id: &Json,
) -> Result<InstanceId, ApplyError> {
    return import_with(graph, state, registry, node, id, &Options::default());
}

pub fn import_with(
    graph: &Graph,
    state: &mut State,
    registry: &Registry,
    node: &NodeId,
    id: &Json,
    options: &Options,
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
        dry: false,
    };
    options.log.event(&Event::Started {
        node: node.clone(),
        descriptor: def.descriptor.clone(),
        action: Op::Import,
        instance: None,
    }, 1);
    let observed = match ty.import(&ctx, id) {
        Ok(o) => o,
        Err(e) => {
            options.log.event(&Event::Failed {
                node: node.clone(),
                descriptor: def.descriptor.clone(),
                action: Op::Import,
                instance: None,
                error: e.to_string(),
            }, 0);
            return Err(ApplyError::Op {
                node: node.clone(),
                descriptor: def.descriptor.clone(),
                action: Op::Import,
                source: e,
            });
        },
    };
    let schema = ty.schema();
    let mut inputs = Value::from(observed.inputs);
    let salt = state.salt().to_string();
    for (p, r) in def.inputs.refs() {
        let target = &valid.nodes[&r.node];
        if registry.get(&target.type_id)?.schema().target_expiring(&r.target) {
            let marker =
                Value::Expired(crate::sanitize::salted_hash(&salt, inputs.at(&p).unwrap_or(&Value::Null)));
            inputs.set(&p, marker);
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
        outputs: schema.strip_expiring(Value::from(observed.outputs)),
        provider_state: Value::from(observed.provider_state),
        refs: refs,
        generation: 1,
    };
    let ns = state.nodes.entry(node.clone()).or_insert_with(|| NodeState::new(def.clone()));
    ns.def = def.clone();
    ns.last_inputs = Some(inputs);
    ns.current = Some(inst);
    options.log.event(&Event::Imported {
        node: node.clone(),
        descriptor: def.descriptor.clone(),
        instance: iid,
    }, 0);
    return Ok(iid);
}
