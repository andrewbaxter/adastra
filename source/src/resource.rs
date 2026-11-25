use std::collections::HashMap;
use crate::error::{
    ApplyError,
    OpError,
};
use crate::node::{
    ChangePolicy,
    FieldOverride,
    NodeId,
};
use crate::state::InstanceId;
use crate::value::{
    Json,
    Path,
    path,
    path_leads_to,
    pattern_covers,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputAttrs {
    pub policy: Option<ChangePolicy>,
    pub sensitive: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputAttrs {
    pub expiring: bool,
    pub sensitive: bool,
    pub volatile: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    pub default_policy: ChangePolicy,
    pub inputs: Vec<(Path, InputAttrs)>,
    pub outputs: Vec<(Path, OutputAttrs)>,
}

impl Default for Schema {
    fn default() -> Self {
        return Schema {
            default_policy: ChangePolicy::Replace,
            inputs: Vec::new(),
            outputs: Vec::new(),
        };
    }
}

impl Schema {
    pub fn new(default_policy: ChangePolicy) -> Schema {
        return Schema {
            default_policy: default_policy,
            ..Default::default()
        };
    }

    pub fn input(mut self, pattern: &str, policy: ChangePolicy) -> Schema {
        self.inputs.push((path(pattern), InputAttrs {
            policy: Some(policy),
            sensitive: false,
        }));
        return self;
    }

    pub fn sensitive_input(mut self, pattern: &str) -> Schema {
        self.inputs.push((path(pattern), InputAttrs {
            policy: None,
            sensitive: true,
        }));
        return self;
    }

    pub fn output(mut self, pattern: &str) -> Schema {
        self.outputs.push((path(pattern), OutputAttrs::default()));
        return self;
    }

    pub fn volatile_output(mut self, pattern: &str) -> Schema {
        self.outputs.push((path(pattern), OutputAttrs {
            volatile: true,
            ..Default::default()
        }));
        return self;
    }

    pub fn expiring_output(mut self, pattern: &str) -> Schema {
        self.outputs.push((path(pattern), OutputAttrs {
            expiring: true,
            sensitive: true,
            volatile: true,
        }));
        return self;
    }

    pub fn sensitive_output(mut self, pattern: &str) -> Schema {
        self.outputs.push((path(pattern), OutputAttrs {
            sensitive: true,
            ..Default::default()
        }));
        return self;
    }

    pub fn predictable_outputs(&self) -> Vec<(&Path, bool)> {
        let mut out: Vec<(&Path, bool)> = Vec::new();
        for (p, a) in &self.outputs {
            if a.expiring {
                continue;
            }
            match out.iter_mut().find(|(q, _)| *q == p) {
                Some(e) => e.1 |= a.volatile,
                None => out.push((p, a.volatile)),
            }
        }
        return out;
    }

    pub fn has_expiring_outputs(&self) -> bool {
        return self.outputs.iter().any(|(_, a)| a.expiring);
    }

    pub fn output_expiring(&self, path: &[String]) -> bool {
        return self
            .outputs
            .iter()
            .any(|(p, a)| a.expiring && (pattern_covers(p, path) || path_leads_to(path, p)));
    }

    pub fn output_sensitive(&self, path: &[String]) -> bool {
        return self
            .outputs
            .iter()
            .any(|(p, a)| a.sensitive && (pattern_covers(p, path) || path_leads_to(path, p)));
    }

    pub fn input_policy(
        &self,
        path: &[String],
        overrides: &std::collections::BTreeMap<String, FieldOverride>,
    ) -> ChangePolicy {
        let user =
            overrides
                .iter()
                .filter_map(|(p, o)| o.policy.map(|pol| (crate::value::path(p), pol)))
                .filter(|(p, _)| pattern_covers(p, path))
                .max_by_key(|(p, _)| p.len());
        if let Some((_, pol)) = user {
            return pol;
        }
        return self
            .inputs
            .iter()
            .filter(|(p, a)| a.policy.is_some() && pattern_covers(p, path))
            .max_by_key(|(p, _)| p.len())
            .and_then(|(_, a)| a.policy)
            .unwrap_or(self.default_policy);
    }

    pub fn input_sensitive(
        &self,
        path: &[String],
        overrides: &std::collections::BTreeMap<String, FieldOverride>,
    ) -> bool {
        return overrides.iter().any(|(p, o)| {
            return o.sensitive == Some(true) && pattern_covers(&crate::value::path(p), path);
        }) || self.inputs.iter().any(|(p, a)| a.sensitive && pattern_covers(p, path));
    }

    pub fn strip_expiring(&self, mut outputs: Json) -> Json {
        for (p, a) in &self.outputs {
            if a.expiring {
                crate::value::json_remove_pattern(&mut outputs, p);
            }
        }
        return outputs;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Created {
    pub outputs: Json,
    pub provider_state: Json,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    pub inputs: Json,
    pub outputs: Json,
    pub provider_state: Json,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceView {
    pub id: InstanceId,
    pub inputs: Json,
    pub outputs: Json,
    pub provider_state: Json,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpContext {
    pub node: NodeId,
    pub descriptor: String,
}

pub trait ResourceType: Send + Sync {
    fn schema(&self) -> Schema;

    fn check_update(
        &self,
        _ctx: &OpContext,
        _instance: &InstanceView,
        _inputs: &Json,
    ) -> Result<ChangePolicy, OpError> {
        return Ok(ChangePolicy::Update);
    }
    fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError>;
    fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError>;
    fn delete(&self, ctx: &OpContext, instance: &InstanceView, params: &Json) -> Result<(), OpError>;

    fn refresh(&self, _ctx: &OpContext, instance: &InstanceView) -> Result<Option<Observed>, OpError> {
        return Ok(Some(Observed {
            inputs: instance.inputs.clone(),
            outputs: instance.outputs.clone(),
            provider_state: instance.provider_state.clone(),
        }));
    }

    fn import(&self, _ctx: &OpContext, _id: &Json) -> Result<Observed, OpError> {
        return Err(OpError::Unsupported("type does not support import".into()));
    }

    fn fetch(&self, _ctx: &OpContext, instance: &InstanceView) -> Result<Json, OpError> {
        return Ok(instance.outputs.clone());
    }
}

#[derive(Default)]
pub struct Registry {
    types: HashMap<String, Box<dyn ResourceType>>,
}

impl Registry {
    pub fn new() -> Registry {
        return Registry::default();
    }

    pub fn register(&mut self, type_id: &str, ty: Box<dyn ResourceType>) {
        self.types.insert(type_id.to_string(), ty);
    }

    pub fn with(mut self, type_id: &str, ty: Box<dyn ResourceType>) -> Registry {
        self.register(type_id, ty);
        return self;
    }

    pub fn get(&self, type_id: &str) -> Result<&dyn ResourceType, ApplyError> {
        return self
            .types
            .get(type_id)
            .map(|b| b.as_ref())
            .ok_or_else(|| ApplyError::UnknownType(type_id.to_string()));
    }

    pub fn contains(&self, type_id: &str) -> bool {
        return self.types.contains_key(type_id);
    }
}
