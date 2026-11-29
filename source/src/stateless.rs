use std::marker::PhantomData;
use serde::Serialize;
use serde::de::DeserializeOwned;
use crate::error::{
    ApplyError,
    OpError,
};
use crate::node::{
    ChangePolicy,
    TypeId,
};
use crate::resource::{
    Created,
    InstanceView,
    OpContext,
    Registry,
    ResourceType,
    Schema,
};
use crate::value::{
    Json,
    Value,
};

pub struct Stateless<F> {
    f: F,
    schema: Schema,
}

impl<F: Fn(&Json) -> Result<Json, OpError> + Send + Sync + 'static> Stateless<F> {
    pub fn new(f: F) -> Stateless<F> {
        return Stateless {
            f: f,
            schema: Schema::new(ChangePolicy::Update),
        };
    }

    pub fn with_schema(mut self, schema: Schema) -> Stateless<F> {
        self.schema = schema;
        return self;
    }

    pub fn boxed(f: F) -> Box<dyn ResourceType> {
        return Box::new(Stateless::new(f));
    }
}

impl Stateless<()> {
    pub fn typed<I, O, G>(g: G) -> Stateless<impl Fn(&Json) -> Result<Json, OpError> + Send + Sync + 'static>
    where
        I: DeserializeOwned,
        O: Serialize,
        G: Fn(I) -> Result<O, OpError> + Send + Sync + 'static {
        let _p: PhantomData<fn() -> (I, O)> = PhantomData;
        return Stateless::new(move |inputs: &Json| {
            let i: I = serde_json::from_value(inputs.clone()).map_err(|e| {
                return OpError::Failed(format!("inputs do not match the function's type: {e}"));
            })?;
            let o = g(i)?;
            return serde_json::to_value(
                o,
            ).map_err(|e| OpError::Failed(format!("outputs cannot be serialized: {e}")));
        });
    }
}

impl<F: Fn(&Json) -> Result<Json, OpError> + Send + Sync + 'static> ResourceType for Stateless<F> {
    fn schema(&self) -> Schema {
        return self.schema.clone();
    }

    fn create(&self, _ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        return Ok(Created {
            outputs: Value::from((self.f)(inputs)?),
            provider_state: Value::Null,
        });
    }

    fn update(&self, ctx: &OpContext, _instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        return self.create(ctx, inputs);
    }

    fn delete(&self, _ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
        return Ok(());
    }
}

impl Registry {
    pub fn with_stateless<
        F: Fn(&Json) -> Result<Json, OpError> + Send + Sync + 'static,
    >(self, type_id: impl Into<TypeId>, f: F) -> Result<Registry, ApplyError> {
        return self.with(type_id, Stateless::boxed(f));
    }
}
