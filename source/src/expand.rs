use serde::Deserialize;
use serde::de::DeserializeOwned;
use crate::error::{
    ApplyError,
    OpError,
};
use crate::graph::Graph;
use crate::node::{
    ChangePolicy,
    NodeDef,
    NodeId,
    TypeId,
};
use crate::refs::{
    RefBase,
    Referable,
};
use crate::resource::{
    Expander,
    Expansion,
    OpContext,
    Registry,
    Schema,
    Shape,
};
use crate::value::{
    Field,
    Json,
    Path,
    Pattern,
};

pub trait Expand: Send + Sync + 'static {
    const TYPE_ID: &'static str;
    type Inputs: DeserializeOwned + Shape;
    type Outputs: Shape;

    fn expand(&self, ctx: &OpContext, inputs: Self::Inputs) -> Result<(Graph, Field<Self::Outputs>), OpError>;

    fn type_id() -> TypeId {
        return TypeId::from(Self::TYPE_ID);
    }

    fn schema(&self) -> Schema {
        let mut schema = Schema::new(ChangePolicy::Update);
        Self::Inputs::input_schema(&Pattern::root(), &mut schema);
        Self::Outputs::output_schema(&Pattern::root(), &mut schema);
        return schema;
    }

    fn node(id: impl Into<NodeId>, inputs: impl Into<Field<Self::Inputs>>) -> NodeDef {
        return NodeDef::new(id, Self::TYPE_ID, inputs);
    }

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
}

pub struct TypedExpander<E: Expand> {
    inner: E,
}

impl<E: Expand> TypedExpander<E> {
    pub fn new(inner: E) -> TypedExpander<E> {
        return TypedExpander { inner: inner };
    }

    pub fn boxed(inner: E) -> Box<dyn Expander> {
        return Box::new(TypedExpander::new(inner));
    }
}

impl<E: Expand> Expander for TypedExpander<E> {
    fn schema(&self) -> Schema {
        return self.inner.schema();
    }

    fn expand(&self, ctx: &OpContext, inputs: &Json) -> Result<Expansion, OpError> {
        let inputs: E::Inputs = E::Inputs::deserialize(inputs).map_err(|e| {
            return OpError::Failed(format!("{}: inputs do not match the type: {e}", E::TYPE_ID));
        })?;
        let (graph, outputs) = self.inner.expand(ctx, inputs)?;
        return Ok(Expansion {
            graph: graph,
            outputs: outputs.expr,
        });
    }
}

impl Registry {
    pub fn register_expand<E: Expand>(&mut self, ex: E) -> Result<(), ApplyError> {
        return self.register_expander(E::TYPE_ID, TypedExpander::boxed(ex));
    }

    pub fn with_expand<E: Expand>(mut self, ex: E) -> Result<Registry, ApplyError> {
        self.register_expand(ex)?;
        return Ok(self);
    }
}
