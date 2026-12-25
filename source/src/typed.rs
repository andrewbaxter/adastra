use {
    crate::{
        error::{
            ApplyError,
            OpError,
        },
        node::{
            NodeId,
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
    #[doc(hidden)]
    const STATELESS: bool = false;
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
    fn delete(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
        params: &Self::DeleteParams,
    ) -> impl Future<Output = Result<(), OpError>> + Send;
    fn fetch(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
    ) -> impl Future<Output = Result<Self::Outputs, OpError>> + Send;
    fn import(
        &self,
        ctx: &OpContext,
        id: &Json,
    ) -> impl Future<Output = Result<TypedObserved<Self>, OpError>> + Send;
    fn refresh(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
    ) -> impl Future<Output = Result<Option<TypedObserved<Self>>, OpError>> + Send;
    fn schema(&self) -> Schema;
    fn update(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
        inputs: &Self::Inputs,
    ) -> impl Future<Output = Result<TypedCreated<Self>, OpError>> + Send;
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
    fn created(dry: bool, c: TypedCreated<R>) -> Result<Created, OpError> {
        let outputs = Self::planned("outputs", c.outputs)?;
        let provider_state = Self::planned("provider state", c.provider_state)?;
        if dry {
            return Ok(Created {
                outputs: outputs,
                provider_state: provider_state,
            });
        }
        let (Some(outputs), Some(provider_state)) = (outputs.to_json(), provider_state.to_json()) else {
            return Err(
                OpError::Failed(format!("{}: outputs or provider state are unknown outside a dry run", R::TYPE_ID)),
            );
        };
        let outputs: R::Outputs = Self::decode("outputs", &outputs)?;
        let provider_state: R::ProviderState = Self::decode("provider state", &provider_state)?;
        return Ok(Created {
            outputs: Value::from(Self::encode("outputs", &outputs)?),
            provider_state: Value::from(Self::encode("provider state", &provider_state)?),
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

    fn planned<T>(what: &str, f: Field<T>) -> Result<Value, OpError> {
        fn walk(e: Expr) -> Result<Value, NodeId> {
            return match e {
                Expr::Lit(v) => Ok(v),
                Expr::List(items) => Ok(Value::Array(items.into_iter().map(walk).collect::<Result<_, _>>()?)),
                Expr::Map(m) => Ok(
                    Value::Object(m.into_iter().map(|(k, i)| Ok((k, walk(i)?))).collect::<Result<_, _>>()?),
                ),
                Expr::Ref(r) => Err(r.node),
            };
        }

        if !f.overrides.is_empty() {
            return Err(
                OpError::Failed(format!("{}: {what} cannot carry policy or sensitivity overrides", R::TYPE_ID)),
            );
        }
        return walk(f.expr).map_err(|node| {
            return OpError::Failed(format!("{}: {what} cannot reference other nodes, found {node}", R::TYPE_ID));
        });
    }
}

impl<R: Resource> ResourceType for Typed<R> {
    async fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        let inputs = Self::decode("inputs", inputs)?;
        return Self::created(ctx.dry, self.inner.create(ctx, &inputs).await?);
    }

    async fn delete(&self, ctx: &OpContext, instance: &InstanceView, params: &Json) -> Result<(), OpError> {
        if R::STATELESS {
            return Ok(());
        }
        let instance = Self::instance(instance)?;
        let params = Self::decode("delete parameters", params)?;
        return self.inner.delete(ctx, &instance, &params).await;
    }

    async fn fetch(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Json, OpError> {
        if R::STATELESS {
            let inputs = Self::decode("stored inputs", &instance.inputs)?;
            let created = Self::planned("outputs", self.inner.create(ctx, &inputs).await?.outputs)?;
            let Some(outputs) = created.to_json() else {
                return Err(OpError::Failed(format!("{}: outputs are unknown", R::TYPE_ID)));
            };
            return Self::encode("outputs", &Self::decode::<R::Outputs>("outputs", &outputs)?);
        }
        let instance = Self::instance(instance)?;
        return Self::encode("outputs", &self.inner.fetch(ctx, &instance).await?);
    }

    async fn import(&self, ctx: &OpContext, id: &Json) -> Result<Observed, OpError> {
        if R::STATELESS {
            return Err(OpError::Failed(format!("{} is stateless and cannot be imported", R::TYPE_ID)));
        }
        return Self::observed(self.inner.import(ctx, id).await?);
    }

    async fn refresh(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Option<Observed>, OpError> {
        if R::STATELESS {
            return Ok(Some(Observed {
                inputs: instance.inputs.clone(),
                outputs: instance.outputs.clone(),
                provider_state: instance.provider_state.clone(),
            }));
        }
        let instance = Self::instance(instance)?;
        return self.inner.refresh(ctx, &instance).await?.map(Self::observed).transpose();
    }

    fn schema(&self) -> Schema {
        return self.inner.schema();
    }

    async fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        if R::STATELESS {
            return ResourceType::create(self, ctx, inputs).await;
        }
        let typed = Self::instance(instance)?;
        let inputs = Self::decode("inputs", inputs)?;
        return Self::created(ctx.dry, self.inner.update(ctx, &typed, &inputs).await?);
    }
}

impl<R: Resource + fmt::Debug> fmt::Debug for Typed<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.debug_tuple("Typed").field(&self.inner).finish();
    }
}

pub struct TypedCreated<R: Resource> {
    pub outputs: Field<R::Outputs>,
    pub provider_state: Field<R::ProviderState>,
}

impl<R: Resource> TypedCreated<R> {
    pub fn with_state(
        outputs: impl Into<Field<R::Outputs>>,
        provider_state: impl Into<Field<R::ProviderState>>,
    ) -> Self {
        return TypedCreated {
            outputs: outputs.into(),
            provider_state: provider_state.into(),
        };
    }
}

impl<R: Resource> TypedCreated<R>
where
    R::ProviderState: Default {
    pub fn new(outputs: impl Into<Field<R::Outputs>>) -> Self {
        return TypedCreated {
            outputs: outputs.into(),
            provider_state: Field::lit(R::ProviderState::default()),
        };
    }
}

impl<R: Resource> TypedCreated<R> {
    pub fn partial(self, error: impl Into<String>) -> OpError {
        return match Typed::<R>::created(false, self) {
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
