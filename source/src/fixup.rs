use crate::{
    apply::{
        Options,
        Outcome,
    },
    error::{
        ApplyError,
        Op,
        OpFailure,
    },
    graph::Graph,
    node::NodeId,
    observe::{
        Event,
        FailedEvent,
        ImportedEvent,
        StartedEvent,
    },
    resource::{
        Kind,
        OpContext,
        Registry,
    },
    state::{
        InstanceRef,
        Instance,
        InstanceId,
        NodeState,
        State,
    },
    value::{
        Expr,
        Json,
        Target,
        Value,
    },
};

pub async fn import(
    graph: &Graph,
    state: State,
    registry: &Registry,
    node: &NodeId,
    id: &Json,
) -> Outcome<Option<InstanceId>> {
    return import_with(graph, state, registry, node, id, &Options::default()).await;
}

pub async fn import_with(
    graph: &Graph,
    mut state: State,
    registry: &Registry,
    node: &NodeId,
    id: &Json,
    options: &Options,
) -> Outcome<Option<InstanceId>> {
    let outcome: Result<InstanceId, ApplyError> = 'run: {
        let state = &mut state;
        if state.is_sanitized() {
            break 'run Err(ApplyError::Sanitized);
        }
        let valid = match graph.validate(registry) {
            Ok(v) => v,
            Err(e) => break 'run Err(e),
        };
        let Some(def) = valid.nodes.get(node) else {
            break 'run Err(ApplyError::Invalid(format!("cannot import {node}: not in graph")));
        };
        if state.current(node).is_some() {
            break 'run Err(ApplyError::Invalid(format!("cannot import {node}: it has a current instance")));
        }
        let ty = match registry.kind(&def.type_id) {
            Ok(Kind::Resource(r)) => r.as_ref(),
            Ok(Kind::Expander(_)) => break 'run Err(ApplyError::NotAResource(def.type_id.clone())),
            Err(e) => break 'run Err(e),
        };

        fn settled(state: &State, e: &Expr) -> Result<Value, String> {
            return match e {
                Expr::Lit(v) => Ok(v.clone()),
                Expr::List(items) => Ok(
                    Value::Array(items.iter().map(|i| settled(state, i)).collect::<Result<_, _>>()?),
                ),
                Expr::Map(m) => Ok(
                    Value::Object(
                        m
                            .iter()
                            .map(|(k, i)| Ok((k.clone(), settled(state, i)?)))
                            .collect::<Result<_, String>>()?,
                    ),
                ),
                Expr::Ref(r) => {
                    let Some(cur) = state.current(&r.node) else {
                        return Err(format!("{} has no current instance", r.node));
                    };
                    match &r.target {
                        Target::Generation => Ok(Value::from(cur.generation)),
                        Target::Output(p) => cur
                            .outputs
                            .at(p)
                            .cloned()
                            .ok_or_else(|| format!("{} has no stored output {p}", r.node)),
                    }
                },
            };
        }

        let provider_config = match settled(state, &def.provider_config) {
            Ok(v) => v,
            Err(e) => {
                break 'run Err(
                    ApplyError::Invalid(
                        format!("cannot import {node}: its provider configuration does not resolve: {e}"),
                    ),
                );
            },
        };
        let ctx = OpContext {
            node: node.clone(),
            descriptor: def.descriptor.clone(),
            dry: false,
            provider_config: provider_config,
        };
        options.log.event(&Event::Started(StartedEvent {
            node: node.clone(),
            descriptor: def.descriptor.clone(),
            type_id: def.type_id.clone(),
            action: Op::Import,
            instance: None,
        }), 1);
        let observed = match ty.import(&ctx, id).await {
            Ok(o) => o,
            Err(e) => {
                options.log.event(&Event::Failed(FailedEvent {
                    node: node.clone(),
                    descriptor: def.descriptor.clone(),
                    type_id: def.type_id.clone(),
                    action: Op::Import,
                    instance: None,
                    error: e.to_string(),
                }), 0);
                break 'run Err(ApplyError::Op(OpFailure {
                    node: node.clone(),
                    descriptor: def.descriptor.clone(),
                    action: Op::Import,
                    source: e,
                }));
            },
        };
        let schema = ty.schema();
        let mut inputs = Value::from(observed.inputs);
        let salt = state.salt().to_string();
        for (p, r) in def.inputs.refs() {
            let target = &valid.nodes[&r.node];
            let ephemeral = match registry.schema(target) {
                Ok(s) => s.target_ephemeral(&r.target),
                Err(e) => break 'run Err(e),
            };
            if ephemeral {
                let marker =
                    Value::Ephemeral(crate::sanitize::salted_hash(&salt, inputs.at(&p).unwrap_or(&Value::Null)));
                inputs.set(&p, marker);
            }
        }
        for (pattern, attrs) in &schema.inputs {
            if !attrs.ephemeral {
                continue;
            }
            for (leaf, _) in inputs.leaves() {
                if !pattern.covers(&leaf) || leaf.0.len() < pattern.len() {
                    continue;
                }
                let p = crate::value::Path(leaf.0[..pattern.len()].to_vec());
                if inputs.at(&p).is_some_and(Value::is_marker) {
                    continue;
                }
                let marker =
                    Value::Ephemeral(crate::sanitize::salted_hash(&salt, inputs.at(&p).unwrap_or(&Value::Null)));
                inputs.set(&p, marker);
            }
        }
        let mut refs: Vec<InstanceRef> = Vec::new();
        for (_, r) in def.inputs.refs() {
            let h = InstanceRef {
                node: r.node.clone(),
                instance: state.current(&r.node).map(|c| c.id),
                strong: !r.weak,
            };
            if !refs.contains(&h) {
                refs.push(h);
            }
        }
        for (_, r) in def.provider_config.refs() {
            let h = InstanceRef {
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
            let h = InstanceRef {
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
            created_at: options.now_secs(),
            id: iid,
            def: def.clone(),
            inputs: inputs.clone(),
            outputs: schema.strip_ephemeral(Value::from(observed.outputs)),
            provider_state: Value::from(observed.provider_state),
            refs: refs,
            generation: 1,
            partial: false,
            expansion: None,
        };
        let ns = state.nodes.entry(node.clone()).or_insert_with(|| NodeState::new(def.clone()));
        ns.def = def.clone();
        ns.last_inputs = Some(inputs);
        ns.current = Some(inst);
        options.log.event(&Event::Imported(ImportedEvent {
            node: node.clone(),
            descriptor: def.descriptor.clone(),
            type_id: def.type_id.clone(),
            instance: iid,
        }), 0);
        Ok(iid)
    };
    let (report, error) = match outcome {
        Ok(i) => (Some(i), None),
        Err(e) => (None, Some(e)),
    };
    return Outcome {
        state: state,
        report: report,
        error: error,
    };
}
