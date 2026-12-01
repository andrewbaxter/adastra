use {
    crate::{
        error::OpError,
        node::{
            Inline,
            NodeDef,
            NodeId,
            TypeId,
        },
        resource::{
            Created,
            InstanceView,
            OpContext,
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
    sha2::Digest,
    std::sync::Arc,
};

#[doc(hidden)]
pub fn inline_node<
    I,
    O,
>(id: NodeId, descriptor: impl Into<String>, schema: Schema, f: fn(I) -> Result<O, OpError>) -> NodeDef
where
    I: for<'de> Deserialize<'de> + Send + Sync + 'static,
    O: Serialize + Send + Sync + 'static {
    let encoded = serde_json::to_vec(&schema).expect("a schema always serializes");
    let mut type_id = "adastra:inline:".to_string();
    for b in sha2::Sha256::digest(encoded) {
        let _ = std::fmt::Write::write_fmt(&mut type_id, format_args!("{b:02x}"));
    }
    let mut def = NodeDef::new::<Json>(id, descriptor, TypeId::new(type_id), Expr::default());
    def.inline = Some(Inline {
        implementation: Some(Arc::new(InlineType {
            f: f,
            schema: schema.clone(),
        })),
        schema: schema,
    });
    return def;
}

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

    fn schema(&self) -> Schema {
        return self.schema.clone();
    }

    async fn update(&self, ctx: &OpContext, _instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        return ResourceType::create(self, ctx, inputs).await;
    }
}
pub(crate) struct Remnant;

impl ResourceType for Remnant {
    async fn create(&self, ctx: &OpContext, _inputs: &Json) -> Result<Created, OpError> {
        return Err(OpError::Failed(format!("{}: the inline node is no longer in the graph", ctx.node)));
    }

    async fn delete(&self, _ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
        return Ok(());
    }

    fn schema(&self) -> Schema {
        return Schema::default();
    }

    async fn update(&self, ctx: &OpContext, _instance: &InstanceView, _inputs: &Json) -> Result<Created, OpError> {
        return Err(OpError::Failed(format!("{}: the inline node is no longer in the graph", ctx.node)));
    }
}
