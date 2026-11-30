use {
    crate::{
        error::{
            ApplyError,
            OpError,
        },
        node::{
            ChangePolicy,
            TypeId,
        },
        resource::{
            Created,
            InstanceView,
            Observed,
            OpContext,
            Register,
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
pub trait Resource: Send + Sync + Sized + 'static {
    const DEFAULT_POLICY: ChangePolicy = ChangePolicy::Replace;
    const TYPE_ID: &'static str;
    type DeleteParams: DeserializeOwned + Send + Sync;
    type Inputs: Serialize + DeserializeOwned + Clone + Shape + Send + Sync;
    type Outputs: Serialize + DeserializeOwned + Clone + Shape + Send + Sync;
    type ProviderState: Serialize + DeserializeOwned + Clone + Send + Sync;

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

#[doc(hidden)]
pub enum AsResource {}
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

pub(crate) struct Typed<R: Resource> {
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

    fn instance(view: &InstanceView) -> Result<TypedInstance<R>, OpError> {
        return Ok(TypedInstance {
            id: view.id,
            inputs: Self::decode("stored inputs", &view.inputs)?,
            outputs: Self::decode("stored outputs", &view.outputs)?,
            provider_state: Self::decode("provider state", &view.provider_state)?,
        });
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

impl<R: Resource> Register<AsResource> for R {
    fn register_into(self, registry: &mut Registry) -> Result<(), ApplyError> {
        return registry.register_untyped(TypeId::new(R::TYPE_ID), Typed { inner: self });
    }
}
