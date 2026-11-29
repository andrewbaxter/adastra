use {
    crate::{
        error::{
            ApplyError,
            OpError,
        },
        graph::Graph,
        node::{
            ChangePolicy,
            FieldOverride,
            NodeId,
            TypeId,
        },
        state::InstanceId,
        value::{
            Expr,
            Json,
            PatSeg,
            Path,
            Pattern,
            Target,
            Value,
        },
    },
    std::collections::{
        BTreeMap,
        BTreeSet,
        HashMap,
        HashSet,
    },
};

macro_rules! element_shape{
    ($($t: ty), *) => {
        $(impl < T: Shape > Shape for $t {
            fn input_schema(prefix: &Pattern, schema: &mut Schema) {
                T::input_schema(&prefix.join(PatSeg::Any), schema);
            }

            fn output_schema(prefix: &Pattern, schema: &mut Schema) {
                T::output_schema(&prefix.join(PatSeg::Any), schema);
            }
        }) *
    };
}

macro_rules! leaf_shape{
    ($($t: ty), *) => {
        $(impl Shape for $t {
        }) *
    };
}

macro_rules! tuple_shape{
    ($(($($t: ident: $i: tt), +)), *) => {
        $(impl < $($t: Shape), + > Shape for($($t,) +) {
            fn input_schema(prefix: & Pattern, schema: & mut Schema) {
                $($t:: input_schema(& prefix.join(PatSeg:: Index($i)), schema);) +
            }
            fn output_schema(prefix: & Pattern, schema: & mut Schema) {
                $($t:: output_schema(& prefix.join(PatSeg:: Index($i)), schema);) +
            }
        }) *
    };
}

element_shape!(Vec < T >, BTreeSet < T >, HashSet < T >, BTreeMap < String, T >, HashMap < String, T >);

leaf_shape!((), String, bool, i8, i16, i32, i64, u8, u16, u32, u64, f32, f64, Json);

tuple_shape!(
    (A: 0),
    (A: 0, B: 1),
    (A: 0, B: 1, C: 2),
    (A: 0, B: 1, C: 2, D: 3),
    (A: 0, B: 1, C: 2, D: 3, E: 4),
    (A: 0, B: 1, C: 2, D: 3, E: 4, F: 5),
    (A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6),
    (A: 0, B: 1, C: 2, D: 3, E: 4, F: 5, G: 6, H: 7)
);

pub trait Expander: Send + Sync {
    fn expand(&self, ctx: &OpContext, inputs: &Json) -> Result<Expansion, OpError>;
    fn schema(&self) -> Schema;
}

pub trait ResourceType: Send + Sync {
    fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError>;
    fn delete(&self, ctx: &OpContext, instance: &InstanceView, params: &Json) -> Result<(), OpError>;

    fn fetch(&self, _ctx: &OpContext, instance: &InstanceView) -> Result<Json, OpError> {
        return Ok(instance.outputs.clone());
    }

    fn import(&self, _ctx: &OpContext, _id: &Json) -> Result<Observed, OpError> {
        return Err(OpError::Unsupported("type does not support import".into()));
    }

    fn refresh(&self, _ctx: &OpContext, instance: &InstanceView) -> Result<Option<Observed>, OpError> {
        return Ok(Some(Observed {
            inputs: instance.inputs.clone(),
            outputs: instance.outputs.clone(),
            provider_state: instance.provider_state.clone(),
        }));
    }
    fn schema(&self) -> Schema;
    fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError>;
}

pub trait Shape {
    fn input_schema(_prefix: &Pattern, _schema: &mut Schema) { }

    fn output_schema(_prefix: &Pattern, _schema: &mut Schema) { }
}

impl<T: Shape> Shape for Box<T> {
    fn input_schema(prefix: &Pattern, schema: &mut Schema) {
        T::input_schema(prefix, schema);
    }

    fn output_schema(prefix: &Pattern, schema: &mut Schema) {
        T::output_schema(prefix, schema);
    }
}

impl<T: Shape> Shape for Option<T> {
    fn input_schema(prefix: &Pattern, schema: &mut Schema) {
        T::input_schema(prefix, schema);
    }

    fn output_schema(prefix: &Pattern, schema: &mut Schema) {
        T::output_schema(prefix, schema);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Created {
    pub outputs: Value,
    pub provider_state: Value,
}

impl Created {
    pub fn partial(self, error: impl Into<String>) -> OpError {
        return OpError::Partial(Box::new(self), error.into());
    }
}

enum Entry {
    Expander(Box<dyn Expander>),
    Resource(Box<dyn ResourceType>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expansion {
    pub graph: Graph,
    pub outputs: Expr,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputAttrs {
    pub policy: Option<ChangePolicy>,
    pub sensitive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceView {
    pub id: InstanceId,
    pub inputs: Json,
    pub outputs: Json,
    pub provider_state: Json,
}

pub enum Kind<'a> {
    Expander(&'a dyn Expander),
    Resource(&'a dyn ResourceType),
}

impl Kind<'_> {
    pub fn schema(&self) -> Schema {
        return match self {
            Kind::Resource(r) => r.schema(),
            Kind::Expander(e) => e.schema(),
        };
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    pub inputs: Json,
    pub outputs: Json,
    pub provider_state: Json,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpContext {
    pub descriptor: String,
    pub dry: bool,
    pub node: NodeId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputAttrs {
    pub expiring: bool,
    pub sensitive: bool,
}

#[derive(Default)]
pub struct Registry {
    types: HashMap<TypeId, Entry>,
}

impl Registry {
    pub fn contains(&self, type_id: &TypeId) -> bool {
        return self.types.contains_key(type_id);
    }

    pub fn get(&self, type_id: &TypeId) -> Result<&dyn ResourceType, ApplyError> {
        return match self.kind(type_id)? {
            Kind::Resource(r) => Ok(r),
            Kind::Expander(_) => Err(ApplyError::NotAResource(type_id.clone())),
        };
    }

    fn insert(&mut self, type_id: TypeId, entry: Entry) -> Result<(), ApplyError> {
        if self.types.contains_key(&type_id) {
            return Err(ApplyError::DuplicateType(type_id));
        }
        self.types.insert(type_id, entry);
        return Ok(());
    }

    pub fn kind(&self, type_id: &TypeId) -> Result<Kind<'_>, ApplyError> {
        return match self.types.get(type_id) {
            Some(Entry::Resource(r)) => Ok(Kind::Resource(r.as_ref())),
            Some(Entry::Expander(e)) => Ok(Kind::Expander(e.as_ref())),
            None => Err(ApplyError::UnknownType(type_id.clone())),
        };
    }

    pub fn new() -> Registry {
        return Registry::default();
    }

    pub fn register(&mut self, type_id: impl Into<TypeId>, ty: Box<dyn ResourceType>) -> Result<(), ApplyError> {
        return self.insert(type_id.into(), Entry::Resource(ty));
    }

    pub fn register_expander(
        &mut self,
        type_id: impl Into<TypeId>,
        ex: Box<dyn Expander>,
    ) -> Result<(), ApplyError> {
        return self.insert(type_id.into(), Entry::Expander(ex));
    }

    pub fn schema(&self, type_id: &TypeId) -> Result<Schema, ApplyError> {
        return Ok(self.kind(type_id)?.schema());
    }

    pub fn with(mut self, type_id: impl Into<TypeId>, ty: Box<dyn ResourceType>) -> Result<Registry, ApplyError> {
        self.register(type_id, ty)?;
        return Ok(self);
    }

    pub fn with_expander(
        mut self,
        type_id: impl Into<TypeId>,
        ex: Box<dyn Expander>,
    ) -> Result<Registry, ApplyError> {
        self.register_expander(type_id, ex)?;
        return Ok(self);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schema {
    pub default_policy: ChangePolicy,
    pub inputs: Vec<(Pattern, InputAttrs)>,
    pub outputs: Vec<(Pattern, OutputAttrs)>,
}

impl Schema {
    pub fn delete_param_sensitive(&self, path: &Path, overrides: &[FieldOverride]) -> bool {
        return overrides.iter().any(|o| o.sensitive == Some(true) && o.path.covers(path));
    }

    pub fn expiring_output(mut self, pattern: impl Into<Pattern>) -> Schema {
        self.outputs.push((pattern.into(), OutputAttrs {
            expiring: true,
            sensitive: false,
        }));
        return self;
    }

    pub fn has_expiring_outputs(&self) -> bool {
        return self.outputs.iter().any(|(_, a)| a.expiring);
    }

    pub fn input(mut self, pattern: impl Into<Pattern>, policy: ChangePolicy) -> Schema {
        self.inputs.push((pattern.into(), InputAttrs {
            policy: Some(policy),
            sensitive: false,
        }));
        return self;
    }

    pub fn input_policy(&self, path: &Path, overrides: &[FieldOverride]) -> ChangePolicy {
        let user =
            overrides
                .iter()
                .filter_map(|o| o.policy.map(|pol| (&o.path, pol)))
                .filter(|(p, _)| p.covers(path))
                .max_by_key(|(p, _)| p.len());
        if let Some((_, pol)) = user {
            return pol;
        }
        return self
            .inputs
            .iter()
            .filter(|(p, a)| a.policy.is_some() && p.covers(path))
            .max_by_key(|(p, _)| p.len())
            .and_then(|(_, a)| a.policy)
            .unwrap_or(self.default_policy);
    }

    pub fn input_sensitive(&self, path: &Path, overrides: &[FieldOverride]) -> bool {
        return overrides.iter().any(|o| o.sensitive == Some(true) && o.path.covers(path)) ||
            self.inputs.iter().any(|(p, a)| a.sensitive && p.covers(path));
    }

    pub fn new(default_policy: ChangePolicy) -> Schema {
        return Schema {
            default_policy: default_policy,
            ..Default::default()
        };
    }

    pub fn output_expiring(&self, path: &Path) -> bool {
        return self.outputs.iter().any(|(p, a)| a.expiring && (p.covers(path) || p.reachable_from(path)));
    }

    pub fn output_sensitive(&self, path: &Path) -> bool {
        return self.outputs.iter().any(|(p, a)| a.sensitive && (p.covers(path) || p.reachable_from(path)));
    }

    pub fn sensitive_input(mut self, pattern: impl Into<Pattern>) -> Schema {
        self.inputs.push((pattern.into(), InputAttrs {
            policy: None,
            sensitive: true,
        }));
        return self;
    }

    pub fn sensitive_output(mut self, pattern: impl Into<Pattern>) -> Schema {
        self.outputs.push((pattern.into(), OutputAttrs {
            sensitive: true,
            ..Default::default()
        }));
        return self;
    }

    pub fn strip_expiring(&self, mut outputs: Value) -> Value {
        for (p, a) in &self.outputs {
            if a.expiring {
                outputs.remove_pattern(&p.0);
            }
        }
        return outputs;
    }

    pub fn target_expiring(&self, target: &Target) -> bool {
        return target.output().is_some_and(|p| self.output_expiring(p));
    }

    pub fn target_sensitive(&self, target: &Target) -> bool {
        return target.output().is_some_and(|p| self.output_sensitive(p));
    }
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
