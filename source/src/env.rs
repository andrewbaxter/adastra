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
            OpContext,
            OutputAttrs,
            Prior,
            Register,
            Registry,
            ResourceType,
            Schema,
        },
        value::{
            Json,
            Pattern,
            Value,
        },
    },
    serde::{
        Serialize,
        de::DeserializeOwned,
    },
    std::{
        collections::BTreeMap,
        marker::PhantomData,
    },
};

macro_rules! env_values{
    ($($t: ty => $id: literal), *) => {
        $(impl EnvValue for $t {
            fn type_id() -> String {
                return $id.to_string();
            }
        }) *
    };
}

env_values!(
    String => "string",
    bool => "bool",
    i8 => "i8",
    i16 => "i16",
    i32 => "i32",
    i64 => "i64",
    u8 => "u8",
    u16 => "u16",
    u32 => "u32",
    u64 => "u64",
    f32 => "f32",
    f64 => "f64",
    Json => "json"
);

pub trait EnvValue: DeserializeOwned + Serialize + 'static {
    fn type_id() -> String;
}

impl<T: EnvValue> EnvValue for BTreeMap<String, T> {
    fn type_id() -> String {
        return format!("map<{}>", T::type_id());
    }
}

impl<T: EnvValue> EnvValue for Option<T> {
    fn type_id() -> String {
        return format!("option<{}>", T::type_id());
    }
}

impl<T: EnvValue> EnvValue for Vec<T> {
    fn type_id() -> String {
        return format!("vec<{}>", T::type_id());
    }
}

#[doc(hidden)]
pub enum AsEnv {}

pub struct Env<T> {
    _t: PhantomData<fn() -> T>,
}

impl<T> Env<T> {
    pub fn new() -> Env<T> {
        return Env { _t: PhantomData };
    }
}

impl<T> Default for Env<T> {
    fn default() -> Env<T> {
        return Env::new();
    }
}

impl<T: EnvValue> Register<AsEnv> for Env<T> {
    fn register_into(self, registry: &mut Registry) -> Result<(), ApplyError> {
        struct EnvType {
            parse: fn(&str, &str) -> Result<Json, OpError>,
        }

        impl EnvType {
            fn read(&self, inputs: &Json) -> Result<Created, OpError> {
                let name =
                    inputs
                        .get("name")
                        .and_then(Json::as_str)
                        .ok_or_else(|| OpError::Failed("the inputs hold no variable name".into()))?;
                if cfg!(feature = "redact-env") {
                    return Err(
                        OpError::Failed(format!("{name} cannot be read; built with the redact-env feature")),
                    );
                }
                let raw = std::env::var(name).map_err(|_| OpError::Failed(format!("{name} is not set")))?;
                let value = (self.parse)(name, &raw)?;
                return Ok(Created {
                    outputs: Value::from(serde_json::json!({
                        "value": value
                    })),
                    provider_state: Value::Null,
                });
            }
        }

        impl ResourceType for EnvType {
            async fn create(&self, _ctx: &OpContext, inputs: &Json) -> Result<Created, OpError> {
                return self.read(inputs);
            }

            async fn delete(
                &self,
                _ctx: &OpContext,
                _instance: &InstanceView,
                _params: &Json,
            ) -> Result<(), OpError> {
                return Ok(());
            }

            async fn fetch(&self, _ctx: &OpContext, instance: &InstanceView) -> Result<Json, OpError> {
                if cfg!(feature = "redact-env") {
                    return Ok(serde_json::json!({
                        "value": {
                            "$redacted": true
                        }
                    }));
                }
                return Ok(self.read(&instance.inputs)?.outputs.to_json().expect("serialized outputs are concrete"));
            }

            async fn plan(
                &self,
                _ctx: &OpContext,
                _prior: Option<&Prior>,
                inputs: &Value,
            ) -> Result<Created, OpError> {
                if cfg!(feature = "redact-env") {
                    return Ok(Created {
                        outputs: Value::Object(BTreeMap::from([("value".to_string(), Value::Redacted(None))])),
                        provider_state: Value::Null,
                    });
                }
                return self.read(
                    &inputs.to_json().ok_or_else(|| OpError::Failed("inputs hold unresolved values".into()))?,
                );
            }

            fn schema(&self) -> Schema {
                let mut schema = Schema::new().input("name", ChangePolicy::Update);
                schema.outputs.push((Pattern::from("value"), OutputAttrs {
                    ephemeral: true,
                    sensitive: true,
                }));
                return schema;
            }

            async fn update(
                &self,
                _ctx: &OpContext,
                _instance: &InstanceView,
                inputs: &Json,
            ) -> Result<Created, OpError> {
                return self.read(inputs);
            }
        }

        return registry.register_untyped(type_id::<T>(), EnvType { parse: |name: &str, raw: &str| {
            let value = match T::deserialize(Json::String(raw.to_string())) {
                Ok(v) => v,
                Err(_) => {
                    let json: Json =
                        serde_json::from_str(
                            raw,
                        ).map_err(|e| OpError::Failed(format!("{name} is not JSON: {e}")))?;
                    T::deserialize(json).map_err(|e| {
                        return OpError::Failed(format!("{name} is not the expected type: {e}"));
                    })?
                },
            };
            return serde_json::to_value(
                value,
            ).map_err(|e| OpError::Failed(format!("{name} cannot be serialized: {e}")));
        } });
    }
}

pub(crate) fn type_id<T: EnvValue>() -> TypeId {
    let id = <T as EnvValue>::type_id();
    if id == "string" {
        return TypeId::new("adastra:env");
    }
    return TypeId::new(format!("adastra:env:{id}"));
}
