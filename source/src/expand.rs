use {
    crate::{
        error::{
            ApplyError,
            OpError,
        },
        graph::Graph,
        node::TypeId,
        resource::{
            Entry,
            Expander,
            Expansion,
            OpContext,
            Register,
            Registry,
            Schema,
            Shape,
        },
        value::{
            Field,
            Json,
        },
    },
    serde::{
        Deserialize,
        de::DeserializeOwned,
    },
};

#[doc(hidden)]
pub trait Expand: Send + Sync + 'static {
    const TYPE_ID: &'static str;
    type Inputs: DeserializeOwned + Shape + Send;
    type Outputs: Shape + Send;

    fn expand(
        &self,
        ctx: &OpContext,
        inputs: Self::Inputs,
    ) -> impl Future<Output = Result<(Graph, Field<Self::Outputs>), OpError>> + Send;
    fn schema(&self) -> Schema;
}

#[doc(hidden)]
pub enum AsExpand {}

impl<E: Expand> Register<AsExpand> for E {
    fn register_into(self, registry: &mut Registry) -> Result<(), ApplyError> {
        struct TypedExpander<E: Expand> {
            inner: E,
        }

        impl<E: Expand> Expander for TypedExpander<E> {
            async fn expand(&self, ctx: &OpContext, inputs: &Json) -> Result<Expansion, OpError> {
                let inputs: E::Inputs = E::Inputs::deserialize(inputs).map_err(|e| {
                    return OpError::Failed(format!("{}: inputs do not match the type: {e}", E::TYPE_ID));
                })?;
                let (graph, outputs) = self.inner.expand(ctx, inputs).await?;
                return Ok(Expansion {
                    graph: graph,
                    outputs: outputs.expr,
                });
            }

            fn schema(&self) -> Schema {
                return self.inner.schema();
            }
        }

        return registry.insert(TypeId::new(E::TYPE_ID), Entry::Expander(Box::new(TypedExpander { inner: self })));
    }
}
