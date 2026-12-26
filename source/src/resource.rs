use {
    crate::{
        error::{
            ApplyError,
            NoPolicyError,
            OpError,
            PartialResult,
        },
        graph::Graph,
        node::{
            ChangePolicy,
            FieldOverride,
            NodeDef,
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
    serde::{
        Deserialize,
        Serialize,
    },
    std::{
        collections::{
            BTreeMap,
            BTreeSet,
            HashMap,
            HashSet,
        },
        pin::Pin,
        sync::Arc,
    },
};

macro_rules! element_shape{
    ($($t: ty), *) => {
        $(impl < T: Shape > Shape for $t {
            const EPHEMERAL: bool = T::EPHEMERAL;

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
            const EPHEMERAL: bool = false $(|| $t:: EPHEMERAL) +;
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

pub(crate) trait DynExpander: Send + Sync {
    fn expand<'a>(&'a self, ctx: &'a OpContext, inputs: &'a Json) -> OpFuture<'a, Expansion>;
    fn schema(&self) -> Schema;
}

impl<E: Expander> DynExpander for E {
    fn expand<'a>(&'a self, ctx: &'a OpContext, inputs: &'a Json) -> OpFuture<'a, Expansion> {
        return Box::pin(Expander::expand(self, ctx, inputs));
    }

    fn schema(&self) -> Schema {
        return Expander::schema(self);
    }
}

pub(crate) trait DynResourceType: Send + Sync {
    fn create<'a>(&'a self, ctx: &'a OpContext, inputs: &'a Json) -> OpFuture<'a, Created>;
    fn delete<'a>(&'a self, ctx: &'a OpContext, instance: &'a InstanceView, params: &'a Json) -> OpFuture<'a, ()>;
    fn import<'a>(&'a self, ctx: &'a OpContext, id: &'a Json) -> OpFuture<'a, Observed>;
    fn plan<
        'a,
    >(&'a self, ctx: &'a OpContext, prior: Option<&'a Prior>, inputs: &'a Value) -> OpFuture<'a, Created>;
    fn refresh<'a>(&'a self, ctx: &'a OpContext, instance: &'a InstanceView) -> OpFuture<'a, Option<Observed>>;
    fn release<'a>(&'a self, ctx: &'a OpContext, hold: &'a Json) -> OpFuture<'a, ()>;
    fn schema(&self) -> Schema;
    fn update<
        'a,
    >(&'a self, ctx: &'a OpContext, instance: &'a InstanceView, inputs: &'a Json) -> OpFuture<'a, Created>;
}

impl<R: ResourceType> DynResourceType for R {
    fn create<'a>(&'a self, ctx: &'a OpContext, inputs: &'a Json) -> OpFuture<'a, Created> {
        return Box::pin(ResourceType::create(self, ctx, inputs));
    }

    fn delete<'a>(&'a self, ctx: &'a OpContext, instance: &'a InstanceView, params: &'a Json) -> OpFuture<'a, ()> {
        return Box::pin(ResourceType::delete(self, ctx, instance, params));
    }

    fn import<'a>(&'a self, ctx: &'a OpContext, id: &'a Json) -> OpFuture<'a, Observed> {
        return Box::pin(ResourceType::import(self, ctx, id));
    }

    fn plan<
        'a,
    >(&'a self, ctx: &'a OpContext, prior: Option<&'a Prior>, inputs: &'a Value) -> OpFuture<'a, Created> {
        return Box::pin(ResourceType::plan(self, ctx, prior, inputs));
    }

    fn refresh<'a>(&'a self, ctx: &'a OpContext, instance: &'a InstanceView) -> OpFuture<'a, Option<Observed>> {
        return Box::pin(ResourceType::refresh(self, ctx, instance));
    }

    fn release<'a>(&'a self, ctx: &'a OpContext, hold: &'a Json) -> OpFuture<'a, ()> {
        return Box::pin(ResourceType::release(self, ctx, hold));
    }

    fn schema(&self) -> Schema {
        return ResourceType::schema(self);
    }

    fn update<
        'a,
    >(&'a self, ctx: &'a OpContext, instance: &'a InstanceView, inputs: &'a Json) -> OpFuture<'a, Created> {
        return Box::pin(ResourceType::update(self, ctx, instance, inputs));
    }
}

pub(crate) trait Expander: Send + Sync + 'static {
    fn expand(&self, ctx: &OpContext, inputs: &Json) -> impl Future<Output = Result<Expansion, OpError>> + Send;
    fn schema(&self) -> Schema;
}

#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be registered",
    label = "declare this type with `adastra::resource!`"
)]
#[doc(hidden)]
pub trait Register<M> {
    fn register_into(self, registry: &mut Registry) -> Result<(), ApplyError>;
}

#[doc(hidden)]
pub trait ResourceType: Send + Sync + 'static {
    fn create(&self, ctx: &OpContext, inputs: &Json) -> impl Future<Output = Result<Created, OpError>> + Send;
    fn delete(
        &self,
        ctx: &OpContext,
        instance: &InstanceView,
        params: &Json,
    ) -> impl Future<Output = Result<(), OpError>> + Send;

    fn import(&self, _ctx: &OpContext, _id: &Json) -> impl Future<Output = Result<Observed, OpError>> + Send {
        return async move {
            return Err(OpError::Unsupported("type does not support import".into()));
        };
    }

    fn plan(
        &self,
        ctx: &OpContext,
        prior: Option<&Prior>,
        inputs: &Value,
    ) -> impl Future<Output = Result<Created, OpError>> + Send {
        return async move {
            return match (prior, inputs.to_json()) {
                (None, Some(json)) => self.create(ctx, &json).await,
                (None, None) => Ok(Created {
                    hold: None,
                    outputs: Value::Unknown,
                    provider_state: Value::Null,
                }),
                (Some(p), json) => match json.zip(p.view()) {
                    Some((json, view)) => self.update(ctx, &view, &json).await,
                    None => {
                        let mut outputs = p.outputs.clone();
                        for (path, v) in inputs.leaves() {
                            if outputs.at(&path).is_some() {
                                outputs.set(&path, v);
                            }
                        }
                        Ok(Created {
                            hold: None,
                            outputs: outputs,
                            provider_state: p.provider_state.clone(),
                        })
                    },
                },
            };
        };
    }

    fn refresh(
        &self,
        _ctx: &OpContext,
        instance: &InstanceView,
    ) -> impl Future<Output = Result<Option<Observed>, OpError>> + Send {
        return async move {
            return Ok(Some(Observed {
                inputs: instance.inputs.clone(),
                outputs: instance.outputs.clone(),
                provider_state: instance.provider_state.clone(),
            }));
        };
    }

    fn release(&self, _ctx: &OpContext, _hold: &Json) -> impl Future<Output = Result<(), OpError>> + Send {
        return async move {
            return Ok(());
        };
    }
    fn schema(&self) -> Schema;
    fn update(
        &self,
        ctx: &OpContext,
        instance: &InstanceView,
        inputs: &Json,
    ) -> impl Future<Output = Result<Created, OpError>> + Send;
}

pub trait Shape {
    const EPHEMERAL: bool = false;

    fn input_schema(_prefix: &Pattern, _schema: &mut Schema) { }

    fn output_schema(_prefix: &Pattern, _schema: &mut Schema) { }
}

impl<T: Shape> Shape for Box<T> {
    const EPHEMERAL: bool = T::EPHEMERAL;

    fn input_schema(prefix: &Pattern, schema: &mut Schema) {
        T::input_schema(prefix, schema);
    }

    fn output_schema(prefix: &Pattern, schema: &mut Schema) {
        T::output_schema(prefix, schema);
    }
}

impl<T: Shape> Shape for Option<T> {
    const EPHEMERAL: bool = T::EPHEMERAL;

    fn input_schema(prefix: &Pattern, schema: &mut Schema) {
        T::input_schema(prefix, schema);
    }

    fn output_schema(prefix: &Pattern, schema: &mut Schema) {
        T::output_schema(prefix, schema);
    }
}

#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Created {
    pub hold: Option<Json>,
    pub outputs: Value,
    pub provider_state: Value,
}

impl Created {
    pub fn partial(self, error: impl Into<String>) -> OpError {
        return OpError::Partial(PartialResult {
            created: Box::new(self),
            error: error.into(),
        });
    }
}

pub(crate) enum Entry {
    Expander(Box<dyn DynExpander>),
    Resource(Arc<dyn DynResourceType>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Expansion {
    pub(crate) graph: Graph,
    pub(crate) outputs: Expr,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputAttrs {
    pub ephemeral: bool,
    #[serde(deserialize_with = "crate::value::present")]
    pub policy: Option<ChangePolicy>,
    pub sensitive: bool,
    #[serde(default)]
    pub unordered: bool,
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstanceView {
    pub id: InstanceId,
    pub inputs: Json,
    pub outputs: Json,
    pub provider_state: Json,
}

pub(crate) enum Kind<'a> {
    Expander(&'a dyn DynExpander),
    Resource(&'a Arc<dyn DynResourceType>),
}

#[doc(hidden)]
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
    pub provider_config: Value,
}

impl OpContext {
    pub async fn unless_dry<
        T: Serialize,
    >(&self, f: impl Future<Output = Result<T, OpError>>) -> Result<crate::value::Field<T>, OpError> {
        if self.dry {
            return Ok(crate::value::Field::unknown());
        }
        return Ok(crate::value::Field::lit(f.await?));
    }
}

pub(crate) type OpFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, OpError>> + Send + 'a>>;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputAttrs {
    pub ephemeral: bool,
    pub sensitive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prior {
    pub id: InstanceId,
    pub inputs: Value,
    pub outputs: Value,
    pub provider_state: Value,
}

impl Prior {
    pub fn view(&self) -> Option<InstanceView> {
        return Some(InstanceView {
            id: self.id,
            inputs: self.inputs.to_json()?,
            outputs: self.outputs.to_json()?,
            provider_state: self.provider_state.to_json()?,
        });
    }
}

#[derive(Default)]
pub struct Registry {
    types: HashMap<TypeId, Entry>,
}

impl Registry {
    #[doc(hidden)]
    pub fn contains(&self, type_id: &TypeId) -> bool {
        return self.types.contains_key(type_id);
    }

    pub(crate) fn insert(&mut self, type_id: TypeId, entry: Entry) -> Result<(), ApplyError> {
        if self.types.contains_key(&type_id) {
            return Err(ApplyError::DuplicateType(type_id));
        }
        let schema = match &entry {
            Entry::Resource(r) => r.schema(),
            Entry::Expander(e) => e.schema(),
        };
        let inputs = schema.inputs.iter().filter(|(_, a)| a.ephemeral).map(|(p, _)| ("input", p));
        let outputs = schema.outputs.iter().filter(|(_, a)| a.ephemeral).map(|(p, _)| ("output", p));
        let ephemeral: Vec<(&str, &Pattern)> = inputs.chain(outputs).collect();
        for (side, outer) in &ephemeral {
            for (other, inner) in &ephemeral {
                let overlaps = outer.0.iter().zip(&inner.0).all(|(a, b)| {
                    return *a == PatSeg::Any || *b == PatSeg::Any || a == b;
                });
                if side == other && outer.0.len() < inner.0.len() && overlaps {
                    return Err(
                        ApplyError::Invalid(
                            format!(
                                "{type_id}: ephemeral {side} `{inner}` is inside ephemeral {side} `{outer}`, which already covers everything within it"
                            ),
                        ),
                    );
                }
            }
        }
        self.types.insert(type_id, entry);
        return Ok(());
    }

    pub(crate) fn kind(&self, type_id: &TypeId) -> Result<Kind<'_>, ApplyError> {
        return match self.types.get(type_id) {
            Some(Entry::Resource(r)) => Ok(Kind::Resource(r)),
            Some(Entry::Expander(e)) => Ok(Kind::Expander(e.as_ref())),
            None => Err(ApplyError::UnknownType(type_id.clone())),
        };
    }

    pub fn new() -> Registry {
        return Registry::default();
    }

    pub fn register<M>(&mut self, implementation: impl Register<M>) -> Result<(), ApplyError> {
        return implementation.register_into(self);
    }

    #[doc(hidden)]
    pub fn register_untyped(&mut self, type_id: TypeId, ty: impl ResourceType) -> Result<(), ApplyError> {
        return self.insert(type_id, Entry::Resource(Arc::new(ty)));
    }

    pub(crate) fn schema(&self, def: &NodeDef) -> Result<Schema, ApplyError> {
        return Ok(match self.kind(&def.type_id)? {
            Kind::Resource(r) => r.schema(),
            Kind::Expander(e) => e.schema(),
        });
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schema {
    pub inputs: Vec<(Pattern, InputAttrs)>,
    pub outputs: Vec<(Pattern, OutputAttrs)>,
    pub sensitive_provider_config: Vec<Pattern>,
}

impl Schema {
    #[doc(hidden)]
    pub fn ephemeral_input(mut self, pattern: impl Into<Pattern>) -> Schema {
        self.inputs.push((pattern.into(), InputAttrs {
            ephemeral: true,
            ..Default::default()
        }));
        return self;
    }

    pub fn ephemeral_output(mut self, pattern: impl Into<Pattern>) -> Schema {
        self.outputs.push((pattern.into(), OutputAttrs {
            ephemeral: true,
            sensitive: false,
        }));
        return self;
    }

    #[doc(hidden)]
    pub fn has_ephemeral_outputs(&self) -> bool {
        return self.outputs.iter().any(|(_, a)| a.ephemeral);
    }

    pub fn input(mut self, pattern: impl Into<Pattern>, policy: ChangePolicy) -> Schema {
        self.inputs.push((pattern.into(), InputAttrs {
            policy: Some(policy),
            ..Default::default()
        }));
        return self;
    }

    pub(crate) fn input_ephemeral(&self, path: &Path) -> bool {
        return self.inputs.iter().any(|(p, a)| {
            return a.ephemeral && p.len() <= path.0.len() && p.covers(&Path(path.0[..p.len()].to_vec()));
        });
    }

    pub(crate) fn input_policy(
        &self,
        node: &NodeId,
        path: &Path,
        overrides: &[FieldOverride],
    ) -> Result<ChangePolicy, ApplyError> {
        let user =
            overrides
                .iter()
                .filter_map(|o| o.policy.map(|pol| (&o.path, pol)))
                .filter(|(p, _)| p.covers(path))
                .max_by_key(|(p, _)| p.len());
        if let Some((_, pol)) = user {
            return Ok(pol);
        }
        return self
            .inputs
            .iter()
            .filter(|(p, a)| a.policy.is_some() && p.covers(path))
            .max_by_key(|(p, _)| p.len())
            .and_then(|(_, a)| a.policy)
            .ok_or_else(|| ApplyError::NoPolicy(NoPolicyError {
                node: node.clone(),
                path: path.clone(),
            }));
    }

    pub fn input_sensitive(&self, path: &Path, overrides: &[FieldOverride]) -> bool {
        return overrides.iter().any(|o| o.sensitive == Some(true) && o.path.covers(path)) ||
            self.inputs.iter().any(|(p, a)| a.sensitive && p.covers(path));
    }

    pub(crate) fn input_unordered(&self, path: &Path) -> bool {
        return self.inputs.iter().any(|(p, a)| a.unordered && p.len() == path.0.len() && p.covers(path));
    }

    pub fn new() -> Schema {
        return Schema::default();
    }

    #[doc(hidden)]
    pub fn output_sensitive(&self, path: &Path) -> bool {
        return self.outputs.iter().any(|(p, a)| a.sensitive && (p.covers(path) || p.reachable_from(path)));
    }

    pub fn sensitive_input(mut self, pattern: impl Into<Pattern>) -> Schema {
        self.inputs.push((pattern.into(), InputAttrs {
            sensitive: true,
            ..Default::default()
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

    pub fn sensitive_provider_config(mut self, pattern: impl Into<Pattern>) -> Schema {
        self.sensitive_provider_config.push(pattern.into());
        return self;
    }

    pub(crate) fn strip_ephemeral(&self, mut outputs: Value) -> Value {
        for (p, a) in &self.outputs {
            if a.ephemeral {
                outputs.remove_pattern(&p.0);
            }
        }
        return outputs;
    }

    pub(crate) fn target_ephemeral(&self, target: &Target) -> bool {
        return target.output().is_some_and(|path| {
            return self.outputs.iter().any(|(p, a)| a.ephemeral && (p.covers(path) || p.reachable_from(path)));
        });
    }

    pub(crate) fn target_sensitive(&self, target: &Target) -> bool {
        return target.output().is_some_and(|p| self.output_sensitive(p));
    }

    #[doc(hidden)]
    pub fn unordered_input(mut self, pattern: impl Into<Pattern>) -> Schema {
        self.inputs.push((pattern.into(), InputAttrs {
            unordered: true,
            ..Default::default()
        }));
        return self;
    }
}
