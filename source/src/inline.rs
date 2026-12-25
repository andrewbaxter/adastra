use {
    crate::{
        error::OpError,
        node::{
            NodeDef,
            NodeId,
            TypeId,
        },
        resource::{
            Created,
            Entry,
            InstanceView,
            OpContext,
            Registry,
            ResourceType,
            Schema,
        },
        value::{
            Expr,
            Json,
            Value,
        },
    },
    serde::{
        Deserialize,
        Serialize,
        de::DeserializeOwned,
    },
    std::sync::Arc,
};

#[doc(hidden)]
pub fn inline_node<
    I,
    O,
>(
    registry: &mut Registry,
    id: NodeId,
    descriptor: impl Into<String>,
    schema: Schema,
    f: fn(I) -> Result<O, OpError>,
) -> NodeDef
where
    I: for<'de> Deserialize<'de> + Send + Sync + 'static,
    O: Serialize + Send + Sync + 'static {
    struct InlineType<I, O> {
        f: fn(I) -> Result<O, OpError>,
        schema: Schema,
    }

    impl<I: DeserializeOwned + 'static, O: Serialize + 'static> ResourceType for InlineType<I, O> {
        async fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
            let inputs = I::deserialize(inputs).map_err(|e| {
                return OpError::Failed(format!("{}: inputs do not match the type: {e}", ctx.node));
            })?;
            let outputs = serde_json::to_value((self.f)(inputs)?).map_err(|e| {
                return OpError::Failed(format!("{}: outputs cannot be serialized: {e}", ctx.node));
            })?;
            return Ok(Created {
                outputs: Value::from(outputs),
                provider_state: Value::Null,
            });
        }

        async fn delete(&self, _ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
            return Ok(());
        }

        async fn fetch(&self, ctx: &OpContext, instance: &InstanceView) -> Result<Json, OpError> {
            let created = ResourceType::create(self, ctx, &instance.inputs).await?;
            return Ok(created.outputs.to_json().expect("serialized outputs are concrete"));
        }

        fn schema(&self) -> Schema {
            return self.schema.clone();
        }

        async fn update(&self, ctx: &OpContext, _instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
            return ResourceType::create(self, ctx, inputs).await;
        }
    }

    let type_id = TypeId::new(format!("adastra:inline:{id}"));
    registry.types.insert(type_id.clone(), Entry::Resource(Arc::new(InlineType {
        f: f,
        schema: schema,
    })));
    return NodeDef::new::<Json>(id, descriptor, type_id, Expr::default());
}
