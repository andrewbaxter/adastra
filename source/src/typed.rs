use std::fmt;
use std::marker::PhantomData;
use serde::de::{
    DeserializeOwned,
    IgnoredAny,
};
use serde::{
    Deserialize,
    Deserializer,
    Serialize,
    Serializer,
};
use crate::error::OpError;
use crate::input::{
    ExprError,
    from_json,
    to_expr,
};
use crate::node::{
    NodeDef,
    NodeId,
};
use crate::resource::{
    Created,
    InstanceView,
    Observed,
    OpContext,
    Registry,
    ResourceType,
    Schema,
};
use crate::state::InstanceId;
use crate::value::Json;

pub trait Resource: Send + Sync + Sized + 'static {
    const TYPE_ID: &'static str;
    type Inputs: Serialize + DeserializeOwned + Clone;
    type Outputs: Serialize + DeserializeOwned + Clone;
    type ProviderState: Serialize + DeserializeOwned + Clone;
    type DeleteParams: DeserializeOwned;

    fn schema(&self) -> Schema {
        return Schema::default();
    }
    fn create(&self, ctx: &OpContext, inputs: &Self::Inputs) -> Result<TypedCreated<Self>, OpError>;

    fn create_dry(&self, _ctx: &OpContext, _inputs: &Self::Inputs) -> Result<Json, OpError> {
        return Ok(crate::value::unknown());
    }

    fn update_dry(
        &self,
        _ctx: &OpContext,
        instance: &TypedInstance<Self>,
        inputs: &Self::Inputs,
    ) -> Result<Json, OpError> {
        let prior = serde_json::to_value(&instance.outputs).map_err(|e| OpError::Failed(e.to_string()))?;
        let new = serde_json::to_value(inputs).map_err(|e| OpError::Failed(e.to_string()))?;
        return Ok(crate::apply::mirror_outputs(&prior, &new));
    }
    fn update(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
        inputs: &Self::Inputs,
    ) -> Result<TypedCreated<Self>, OpError>;
    fn delete(
        &self,
        ctx: &OpContext,
        instance: &TypedInstance<Self>,
        params: &Self::DeleteParams,
    ) -> Result<(), OpError>;

    fn refresh(
        &self,
        _ctx: &OpContext,
        instance: &TypedInstance<Self>,
    ) -> Result<Option<TypedObserved<Self>>, OpError> {
        return Ok(Some(instance.observed()));
    }

    fn import(&self, _ctx: &OpContext, _id: &Json) -> Result<TypedObserved<Self>, OpError> {
        return Err(OpError::Unsupported(format!("{} does not support import", Self::TYPE_ID)));
    }

    fn fetch(&self, _ctx: &OpContext, instance: &TypedInstance<Self>) -> Result<Self::Outputs, OpError> {
        return Ok(instance.outputs.clone());
    }

    fn node(id: impl Into<NodeId>, inputs: &Self::Inputs) -> Result<NodeDef, ExprError> {
        return Ok(NodeDef::new(id, Self::TYPE_ID, to_expr(inputs)?));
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Empty;

impl Serialize for Empty {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        return s.serialize_map(Some(0))?.end();
    }
}

impl<'de> Deserialize<'de> for Empty {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        return IgnoredAny::deserialize(d).map(|_| Empty);
    }
}

pub struct Typed<R: Resource> {
    inner: R,
    _p: PhantomData<fn() -> R>,
}

impl<R: Resource> Typed<R> {
    pub fn new(inner: R) -> Self {
        return Typed {
            inner: inner,
            _p: PhantomData,
        };
    }

    pub fn boxed(inner: R) -> Box<dyn ResourceType> {
        return Box::new(Typed::new(inner));
    }

    pub fn inner(&self) -> &R {
        return &self.inner;
    }

    fn decode<T: DeserializeOwned>(what: &str, v: &Json) -> Result<T, OpError> {
        return from_json(v).map_err(|e| {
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

    fn created(c: TypedCreated<R>) -> Result<Created, OpError> {
        return Ok(Created {
            outputs: Self::encode("outputs", &c.outputs)?,
            provider_state: Self::encode("provider state", &c.provider_state)?,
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

impl<R: Resource + fmt::Debug> fmt::Debug for Typed<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.debug_tuple("Typed").field(&self.inner).finish();
    }
}

impl<R: Resource> ResourceType for Typed<R> {
    fn schema(&self) -> Schema {
        return self.inner.schema();
    }

    fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        let inputs = Self::decode("inputs", inputs)?;
        if ctx.dry {
            return Ok(Created {
                outputs: self.inner.create_dry(ctx, &inputs)?,
                provider_state: Json::Null,
            });
        }
        return Self::created(self.inner.create(ctx, &inputs)?);
    }

    fn update(&self, ctx: &OpContext, instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        let typed = Self::instance(instance)?;
        let inputs = Self::decode("inputs", inputs)?;
        if ctx.dry {
            return Ok(Created {
                outputs: self.inner.update_dry(ctx, &typed, &inputs)?,
                provider_state: instance.provider_state.clone(),
            });
        }
        return Self::created(self.inner.update(ctx, &typed, &inputs)?);
    }

    fn delete(&self, ctx: &OpContext, instance: &InstanceView, params: &Json) -> Result<(), OpError> {
        return self.inner.delete(ctx, &Self::instance(instance)?, &Self::decode("delete parameters", params)?);
    }

    fn refresh(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Option<Observed>, OpError> {
        return self.inner.refresh(ctx, &Self::instance(instance)?)?.map(Self::observed).transpose();
    }

    fn import(&self, ctx: &OpContext, id: &Json) -> Result<Observed, OpError> {
        return Self::observed(self.inner.import(ctx, id)?);
    }

    fn fetch(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Json, OpError> {
        return Self::encode("outputs", &self.inner.fetch(ctx, &Self::instance(instance)?)?);
    }
}

impl Registry {
    pub fn register_resource<R: Resource>(&mut self, resource: R) {
        self.register(R::TYPE_ID, Typed::boxed(resource));
    }

    pub fn with_resource<R: Resource>(mut self, resource: R) -> Registry {
        self.register_resource(resource);
        return self;
    }
}
