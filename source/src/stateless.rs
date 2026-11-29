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
            OpContext,
            Registry,
            ResourceType,
            Schema,
            Shape,
        },
        value::{
            Field,
            Json,
            Path,
            Pattern,
            Value,
        },
    },
    serde::{
        Deserialize,
        Serialize,
        de::DeserializeOwned,
    },
};

pub trait Pure: Send + Sync + 'static {
    const TYPE_ID: &'static str;
    type Inputs: DeserializeOwned + Shape;
    type Outputs: Serialize + Shape;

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
    fn compute(&self, ctx: &OpContext, inputs: Self::Inputs) -> Result<Self::Outputs, OpError>;

    fn node(id: impl Into<NodeId>, inputs: impl Into<Field<Self::Inputs>>) -> NodeDef {
        return NodeDef::new(id, Self::TYPE_ID, inputs);
    }

    fn schema(&self) -> Schema {
        let mut schema = Schema::new(ChangePolicy::Update);
        Self::Inputs::input_schema(&Pattern::root(), &mut schema);
        Self::Outputs::output_schema(&Pattern::root(), &mut schema);
        return schema;
    }

    fn type_id() -> TypeId {
        return TypeId::from(Self::TYPE_ID);
    }
}

pub struct Stateless<P: Pure> {
    inner: P,
}

impl<P: Pure> Stateless<P> {
    pub fn boxed(inner: P) -> Box<dyn ResourceType> {
        return Box::new(Stateless::new(inner));
    }

    pub fn inner(&self) -> &P {
        return &self.inner;
    }

    pub fn new(inner: P) -> Stateless<P> {
        return Stateless { inner: inner };
    }
}

impl<P: Pure> ResourceType for Stateless<P> {
    fn create(&self, ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
        let inputs: P::Inputs = P::Inputs::deserialize(inputs).map_err(|e| {
            return OpError::Failed(format!("{}: inputs do not match the type: {e}", P::TYPE_ID));
        })?;
        let outputs = self.inner.compute(ctx, inputs)?;
        let outputs = serde_json::to_value(outputs).map_err(|e| {
            return OpError::Failed(format!("{}: outputs cannot be serialized: {e}", P::TYPE_ID));
        })?;
        return Ok(Created {
            outputs: Value::from(outputs),
            provider_state: Value::Null,
        });
    }

    fn delete(&self, _ctx: &OpContext, _instance: &InstanceView, _params: &Json) -> Result<(), OpError> {
        return Ok(());
    }

    fn schema(&self) -> Schema {
        return self.inner.schema();
    }

    fn update(&self, ctx: &OpContext, _instance: &InstanceView, inputs: &Json) -> Result<Created, OpError> {
        return self.create(ctx, inputs);
    }
}

impl Registry {
    pub fn register_pure<P: Pure>(&mut self, pure: P) -> Result<(), ApplyError> {
        return self.register(P::TYPE_ID, Stateless::boxed(pure));
    }

    pub fn with_pure<P: Pure>(mut self, pure: P) -> Result<Registry, ApplyError> {
        self.register_pure(pure)?;
        return Ok(self);
    }
}
