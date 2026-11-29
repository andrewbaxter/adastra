use {
    crate::{
        error::{
            ApplyError,
            OpError,
        },
        graph::Graph,
        node::{
            ChangePolicy,
            NodeDef,
            NodeId,
            TypeId,
        },
        refs::{
            RefBase,
            Referable,
        },
        resource::{
            Created,
            InstanceView,
            Observed,
            OpContext,
            Registry,
            ResourceType,
            Schema,
            Shape,
        },
        state::InstanceId,
        value::{
            Expr,
            Field,
            Json,
            Path,
            Pattern,
            Value,
        },
    },
    serde::{
        Deserialize,
        Deserializer,
        Serialize,
        Serializer,
        de::{
            DeserializeOwned,
            IgnoredAny,
        },
    },
    std::fmt,
};

#[doc(hidden)]
#[macro_export]
macro_rules! __adastra_input_flag{
    ($schema: ident, $path: ident, update) => {
        $schema.inputs.push(($path.clone(), $crate:: InputAttrs {
            policy: Some($crate:: ChangePolicy:: Update),
            sensitive: false,
        }));
    };
    ($schema: ident, $path: ident, replace) => {
        $schema.inputs.push(($path.clone(), $crate:: InputAttrs {
            policy: Some($crate:: ChangePolicy:: Replace),
            sensitive: false,
        }));
    };
    ($schema: ident, $path: ident, inert) => {
        $schema.inputs.push(($path.clone(), $crate:: InputAttrs {
            policy: Some($crate:: ChangePolicy:: Inert),
            sensitive: false,
        }));
    };
    ($schema: ident, $path: ident, sensitive) => {
        $schema.inputs.push(($path.clone(), $crate:: InputAttrs {
            policy: None,
            sensitive: true,
        }));
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __adastra_key{
    ($name: ident) => {
        stringify!($name)
    };
    ($name: ident as $key: literal) => {
        $key
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __adastra_output_flag{
    ($schema: ident, $path: ident, expiring) => {
        $schema.outputs.push(($path.clone(), $crate:: OutputAttrs {
            expiring: true,
            sensitive: false,
        }));
    };
    ($schema: ident, $path: ident, sensitive) => {
        $schema.outputs.push(($path.clone(), $crate:: OutputAttrs {
            expiring: false,
            sensitive: true,
        }));
    };
}

#[macro_export]
macro_rules! inputs{
    ($(#[$attr: meta]) * $vis: vis struct $name: ident => $(#[$cattr: meta]) * $fields: ident {
        $(
            $(
                #[$fattr: meta]
            ) * $fvis: vis $field: ident $(as $key: literal) ? : $ty: ty $([$($flag: ident), * $(,) ?]) ?
        ),
        * $(,) ?
    }) => {
        #[derive(::serde::Serialize, ::serde::Deserialize)] $(#[$attr]) * $vis struct $name {
            $($(#[$fattr]) * $(#[serde(rename = $key)]) ? $fvis $field: $ty,) *
        }
        #[derive(Clone, Debug, PartialEq)] $(#[$cattr]) * $vis struct $fields {
            $($fvis $field: $crate:: Field <$ty >,) *
        }
        impl From <$fields > for $crate:: Field <$name > {
            fn from(f: $fields) -> $crate:: Field <$name > {
                $crate:: Field:: record() $(.field($crate:: __adastra_key !($field $(as $key) ?), f.$field)) *.finish()
            }
        }
        impl From <$name > for $crate:: Field <$name > {
            fn from(v: $name) -> $crate:: Field <$name > {
                $crate:: Field:: lit(v)
            }
        }
        impl $crate:: Shape for $name {
            fn input_schema(prefix: &$crate:: Pattern, schema: & mut $crate:: Schema) {
                $(
                    let key: & str = $crate:: __adastra_key !($field $(as $key) ?);
                    let path = prefix.join($crate:: PatSeg:: Key(key.to_string()));
                    $(
                        $($crate:: __adastra_input_flag !(schema, path, $flag);) *
                    ) ? <$ty as $crate:: Shape >:: input_schema(&path, schema);
                ) *
            }
        }
    };
}

#[macro_export]
macro_rules! outputs{
    ($(#[$attr: meta]) * $vis: vis struct $name: ident => $(#[$cattr: meta]) * $refs: ident {
        $(
            $(
                #[$fattr: meta]
            ) * $fvis: vis $field: ident $(as $key: literal) ? : $ty: ty $([$($flag: ident), * $(,) ?]) ?
        ),
        * $(,) ?
    }) => {
        #[derive(::serde::Serialize, ::serde::Deserialize)] $(#[$attr]) * $vis struct $name {
            $($(#[$fattr]) * $(#[serde(rename = $key)]) ? $fvis $field: $ty,) *
        }
        impl From <$name > for $crate:: Field <$name > {
            fn from(v: $name) -> $crate:: Field <$name > {
                $crate:: Field:: lit(v)
            }
        }
        impl $crate:: Shape for $name {
            fn output_schema(prefix: &$crate:: Pattern, schema: & mut $crate:: Schema) {
                $(
                    let key: & str = $crate:: __adastra_key !($field $(as $key) ?);
                    let path = prefix.join($crate:: PatSeg:: Key(key.to_string()));
                    $(
                        $($crate:: __adastra_output_flag !(schema, path, $flag);) *
                    ) ? <$ty as $crate:: Shape >:: output_schema(&path, schema);
                ) *
            }
        }
        #[derive(Clone, Debug, PartialEq, Eq)] $(#[$cattr]) * $vis struct $refs {
            base: $crate:: RefBase,
        }
        impl $crate:: Refs for $refs {
            type Value = $name;
            fn base(&self) -> &$crate:: RefBase {
                return &self.base;
            }
            fn from_base(base: $crate:: RefBase) -> Self {
                return $refs {
                    base: base,
                };
            }
        }
        impl $crate:: Referable for $name {
            type Ref = $refs;
            type OptionRef = $refs;
            fn reference(base: $crate:: RefBase) -> $refs {
                return <$refs as $crate:: Refs >:: from_base(base);
            }
            fn option_reference(base: $crate:: RefBase) -> $refs {
                return <$refs as $crate:: Refs >:: from_base(base);
            }
        }
        impl $refs {
            $($fvis fn $field(&self) -> <$ty as $crate:: Referable >:: Ref {
                return self.base.field::<$ty >($crate:: __adastra_key !($field $(as $key) ?));
            }) *
        }
    };
}

pub trait Resource: Send + Sync + Sized + 'static {
    const DEFAULT_POLICY: ChangePolicy = ChangePolicy::Replace;
    const TYPE_ID: &'static str;
    type DeleteParams: DeserializeOwned + Send + Sync;
    type Inputs: Serialize + DeserializeOwned + Clone + Shape + Send + Sync;
    type Outputs: Serialize + DeserializeOwned + Clone + Shape + Send + Sync;
    type ProviderState: Serialize + DeserializeOwned + Clone + Send + Sync;

    fn build(
        graph: &mut Graph,
        id: impl Into<NodeId>,
        inputs: impl Into<Field<Self::Inputs>>,
    ) -> <Self::Outputs as Referable>::Ref
    where
        Self::Outputs: Referable {
        let def = Self::node(id, inputs);
        let refs = Self::Outputs::reference(RefBase {
            node: def.id.clone(),
            path: Path::root(),
            weak: false,
        });
        graph.add_root(def);
        return refs;
    }
    fn create(
        &self,
        ctx: &OpContext,
        inputs: &Self::Inputs,
    ) -> impl Future<Output = Result<TypedCreated<Self>, OpError>> + Send;

    fn create_dry(
        &self,
        _ctx: &OpContext,
        _inputs: &Self::Inputs,
    ) -> impl Future<Output = Result<Value, OpError>> + Send {
        return async move {
            return Ok(Value::Unknown);
        };
    }
    fn delete(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
        params: &Self::DeleteParams,
    ) -> impl Future<Output = Result<(), OpError>> + Send;

    fn fetch(
        &self,
        _ctx: &OpContext,
        instance: &TypedInstance<Self>,
    ) -> impl Future<Output = Result<Self::Outputs, OpError>> + Send {
        return async move {
            return Ok(instance.outputs.clone());
        };
    }

    fn import(
        &self,
        _ctx: &OpContext,
        _id: &Json,
    ) -> impl Future<Output = Result<TypedObserved<Self>, OpError>> + Send {
        return async move {
            return Err(OpError::Unsupported(format!("{} does not support import", Self::TYPE_ID)));
        };
    }

    fn node(id: impl Into<NodeId>, inputs: impl Into<Field<Self::Inputs>>) -> NodeDef {
        return NodeDef::new(id, Self::TYPE_ID, inputs);
    }

    fn refresh(
        &self,
        _ctx: &OpContext,
        instance: &TypedInstance<Self>,
    ) -> impl Future<Output = Result<Option<TypedObserved<Self>>, OpError>> + Send {
        return async move {
            return Ok(Some(instance.observed()));
        };
    }

    fn schema(&self) -> Schema {
        let mut schema = Schema::new(Self::DEFAULT_POLICY);
        Self::Inputs::input_schema(&Pattern::root(), &mut schema);
        Self::Outputs::output_schema(&Pattern::root(), &mut schema);
        return schema;
    }

    fn type_id() -> TypeId {
        return TypeId::from(Self::TYPE_ID);
    }
    fn update(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
        inputs: &Self::Inputs,
    ) -> impl Future<Output = Result<TypedCreated<Self>, OpError>> + Send;

    fn update_dry(
        &self,
        _ctx: &OpContext,
        instance: &TypedInstance<Self>,
        inputs: &Self::Inputs,
    ) -> impl Future<Output = Result<Value, OpError>> + Send {
        return async move {
            let prior = serde_json::to_value(&instance.outputs).map_err(|e| OpError::Failed(e.to_string()))?;
            let new = serde_json::to_value(inputs).map_err(|e| OpError::Failed(e.to_string()))?;
            return Ok(crate::apply::mirror_outputs(&Value::from(prior), &Value::from(new)));
        };
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Empty;

impl Serialize for Empty {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        return s.serialize_map(Some(0))?.end();
    }
}

impl Shape for Empty { }

impl<'de> Deserialize<'de> for Empty {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let m = std::collections::BTreeMap::<String, IgnoredAny>::deserialize(d)?;
        if let Some(k) = m.keys().next() {
            return Err(serde::de::Error::custom(format!("expected no fields, got `{k}`")));
        }
        return Ok(Empty);
    }
}

pub struct Typed<R: Resource> {
    inner: R,
}

impl<R: Resource> Typed<R> {
    fn created(c: TypedCreated<R>) -> Result<Created, OpError> {
        return Ok(Created {
            outputs: Value::from(Self::encode("outputs", &c.outputs)?),
            provider_state: Value::from(Self::encode("provider state", &c.provider_state)?),
        });
    }

    fn decode<T: DeserializeOwned>(what: &str, v: &Json) -> Result<T, OpError> {
        return T::deserialize(v).map_err(|e| {
            return OpError::Failed(format!("{}: {what} do not match the type: {e}", R::TYPE_ID));
        });
    }

    fn encode<T: Serialize>(what: &str, v: &T) -> Result<Json, OpError> {
        return serde_json::to_value(v).map_err(|e| {
            return OpError::Failed(format!("{}: {what} cannot be serialized: {e}", R::TYPE_ID));
        });
    }

    pub fn inner(&self) -> &R {
        return &self.inner;
    }

    fn instance(view: &InstanceView) -> Result<TypedInstance<R>, OpError> {
        return Ok(TypedInstance {
            id: view.id,
            inputs: Self::decode("stored inputs", &view.inputs)?,
            outputs: Self::decode("stored outputs", &view.outputs)?,
            provider_state: Self::decode("provider state", &view.provider_state)?,
        });
    }

    pub fn new(inner: R) -> Self {
        return Typed { inner: inner };
    }

    fn observed(o: TypedObserved<R>) -> Result<Observed, OpError> {
        return Ok(Observed {
            inputs: Self::encode("inputs", &o.inputs)?,
            outputs: Self::encode("outputs", &o.outputs)?,
            provider_state: Self::encode("provider state", &o.provider_state)?,
        });
    }
}

impl<R: Resource> ResourceType for Typed<R> {
    async fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        let inputs = Self::decode("inputs", inputs)?;
        if ctx.dry {
            return Ok(Created {
                outputs: self.inner.create_dry(ctx, &inputs).await?,
                provider_state: Value::Null,
            });
        }
        return Self::created(self.inner.create(ctx, &inputs).await?);
    }

    async fn delete(&self, ctx: &OpContext, instance: &InstanceView, params: &Json) -> Result<(), OpError> {
        let instance = Self::instance(instance)?;
        let params = Self::decode("delete parameters", params)?;
        return self.inner.delete(ctx, &instance, &params).await;
    }

    async fn fetch(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Json, OpError> {
        let instance = Self::instance(instance)?;
        return Self::encode("outputs", &self.inner.fetch(ctx, &instance).await?);
    }

    async fn import(&self, ctx: &OpContext, id: &Json) -> Result<Observed, OpError> {
        return Self::observed(self.inner.import(ctx, id).await?);
    }

    async fn refresh(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Option<Observed>, OpError> {
        let instance = Self::instance(instance)?;
        return self.inner.refresh(ctx, &instance).await?.map(Self::observed).transpose();
    }

    fn schema(&self) -> Schema {
        return self.inner.schema();
    }

    async fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        let typed = Self::instance(instance)?;
        let inputs = Self::decode("inputs", inputs)?;
        if ctx.dry {
            return Ok(Created {
                outputs: self.inner.update_dry(ctx, &typed, &inputs).await?,
                provider_state: Value::from(instance.provider_state.clone()),
            });
        }
        return Self::created(self.inner.update(ctx, &typed, &inputs).await?);
    }
}

impl<R: Resource + fmt::Debug> fmt::Debug for Typed<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.debug_tuple("Typed").field(&self.inner).finish();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedCreated<R: Resource> {
    pub outputs: R::Outputs,
    pub provider_state: R::ProviderState,
}

impl<R: Resource> TypedCreated<R> {
    pub fn with_state(outputs: R::Outputs, provider_state: R::ProviderState) -> Self {
        return TypedCreated {
            outputs: outputs,
            provider_state: provider_state,
        };
    }
}

impl<R: Resource> TypedCreated<R>
where
    R::ProviderState: Default {
    pub fn new(outputs: R::Outputs) -> Self {
        return TypedCreated {
            outputs: outputs,
            provider_state: Default::default(),
        };
    }
}

impl<R: Resource> TypedCreated<R> {
    pub fn partial(self, error: impl Into<String>) -> OpError {
        return match Typed::<R>::created(self) {
            Ok(c) => c.partial(error),
            Err(e) => e,
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedInstance<R: Resource> {
    pub id: InstanceId,
    pub inputs: R::Inputs,
    pub outputs: R::Outputs,
    pub provider_state: R::ProviderState,
}

impl<R: Resource> TypedInstance<R> {
    pub fn observed(&self) -> TypedObserved<R> {
        return TypedObserved {
            inputs: self.inputs.clone(),
            outputs: self.outputs.clone(),
            provider_state: self.provider_state.clone(),
        };
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedObserved<R: Resource> {
    pub inputs: R::Inputs,
    pub outputs: R::Outputs,
    pub provider_state: R::ProviderState,
}

impl<R: Resource> TypedObserved<R> {
    pub fn with_state(inputs: R::Inputs, outputs: R::Outputs, provider_state: R::ProviderState) -> Self {
        return TypedObserved {
            inputs: inputs,
            outputs: outputs,
            provider_state: provider_state,
        };
    }
}

impl<R: Resource> TypedObserved<R>
where
    R::ProviderState: Default {
    pub fn new(inputs: R::Inputs, outputs: R::Outputs) -> Self {
        return TypedObserved {
            inputs: inputs,
            outputs: outputs,
            provider_state: Default::default(),
        };
    }
}

impl From<Empty> for Field<Empty> {
    fn from(_: Empty) -> Field<Empty> {
        return Field::expr(Expr::default());
    }
}

impl Registry {
    pub fn register_resource<R: Resource>(&mut self, resource: R) -> Result<(), ApplyError> {
        return self.register(R::TYPE_ID, Typed::new(resource));
    }

    pub fn with_resource<R: Resource>(mut self, resource: R) -> Result<Registry, ApplyError> {
        self.register_resource(resource)?;
        return Ok(self);
    }
}
