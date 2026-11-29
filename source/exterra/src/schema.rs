use std::fmt;
use adastra::{
    ChangePolicy,
    PatSeg,
    Pattern,
    Schema,
    TypeId,
};
pub use schemask_core::v1::Maskoid;
use serde::{
    Deserialize,
    Serialize,
};
use serde_json::Value;
use sha2::Digest;

pub const PROVIDER_KEY: &str = "provider";
pub const DATA_PREFIX: &str = "data.";
pub const TYPE_PREFIX: &str = "exterra";
pub const DEFAULT_REGISTRY: &str = "registry.terraform.io";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaError(pub String);

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str(&self.0);
    }
}

impl std::error::Error for SchemaError { }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSource {
    pub registry: String,
    pub namespace: String,
    pub name: String,
    pub version: String,
}

impl ProviderSource {
    pub fn new(source: &str, version: &str) -> Result<ProviderSource, SchemaError> {
        let parts: Vec<&str> = source.split('/').collect();
        let (registry, namespace, name) = match parts.as_slice() {
            [ns, name] => (DEFAULT_REGISTRY, *ns, *name),
            [registry, ns, name] => (*registry, *ns, *name),
            _ => {
                return Err(
                    SchemaError(
                        format!("provider source {source:?} is not `namespace/name` or `registry/namespace/name`"),
                    ),
                );
            },
        };
        if [registry, namespace, name, version].iter().any(|p| p.is_empty()) {
            return Err(SchemaError(format!("provider source {source:?} version {version:?} has an empty part")));
        }
        return Ok(ProviderSource {
            registry: registry.to_string(),
            namespace: namespace.to_string(),
            name: name.to_string(),
            version: version.to_string(),
        });
    }
}

impl ProviderSource {
    pub fn address(&self) -> String {
        if self.registry == DEFAULT_REGISTRY {
            return format!("{}/{}", self.namespace, self.name);
        }
        return format!("{}/{}/{}", self.registry, self.namespace, self.name);
    }

    pub fn type_id(&self, resource_type: &str) -> TypeId {
        return TypeId(format!("{TYPE_PREFIX}:{}:{resource_type}", self.address()));
    }
}

impl fmt::Display for ProviderSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return write!(f, "{}/{}/{} {}", self.registry, self.namespace, self.name, self.version);
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceDescription {
    pub source: ProviderSource,
    pub describe_config: Value,
    pub resource_type: String,
    pub provider: Maskoid,
    pub params: Maskoid,
    pub state: Maskoid,
}

impl ResourceDescription {
    pub fn is_data_source(&self) -> bool {
        return self.resource_type.starts_with(DATA_PREFIX);
    }

    pub fn type_id(&self) -> TypeId {
        return self.source.type_id(&self.resource_type);
    }

    pub fn hash(&self) -> String {
        let v = serde_json::json!({
            "resource_type": self.resource_type,
            "provider": skeleton(&self.provider),
            "params": skeleton(&self.params),
            "state": skeleton(&self.state),
        });
        let mut text = String::new();
        canonical(&v, &mut text);
        return format!("{:x}", sha2::Sha256::digest(text.as_bytes()));
    }

    pub fn schema(&self) -> Result<Schema, SchemaError> {
        let mut schema = Schema::new(if self.is_data_source() {
            ChangePolicy::Replace
        } else {
            ChangePolicy::Update
        });
        let mut out = Vec::new();
        walk_sensitive(&self.provider, &mut Pattern::from(PROVIDER_KEY), &mut out)?;
        walk_sensitive(&self.params, &mut Pattern::root(), &mut out)?;
        for p in out {
            schema = schema.sensitive_input(p);
        }
        let mut out = Vec::new();
        walk_sensitive(&self.state, &mut Pattern::root(), &mut out)?;
        for p in out {
            schema = schema.sensitive_output(p);
        }
        if self.is_data_source() {
            for f in fields(&self.state, &self.resource_type)? {
                schema = schema.expiring_output(f.name);
            }
        }
        return Ok(schema);
    }
}

pub fn read_descriptions(dir: &std::path::Path) -> Result<Vec<ResourceDescription>, SchemaError> {
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| SchemaError(format!("{}: {e}", dir.display())))? {
        let path = entry.map_err(|e| SchemaError(format!("{}: {e}", dir.display())))?.path();
        if path.extension().is_some_and(|x| x == "json") {
            paths.push(path);
        }
    }
    paths.sort();
    if paths.is_empty() {
        return Err(
            SchemaError(
                format!(
                    "{}: no description files; write them with `adastra-exterra-describe <namespace/name@version> {}`",
                    dir.display(),
                    dir.display()
                ),
            ),
        );
    }
    let mut out = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path).map_err(|e| SchemaError(format!("{}: {e}", path.display())))?;
        let d: ResourceDescription =
            serde_json::from_str(&text).map_err(|e| SchemaError(format!("{}: {e}", path.display())))?;
        let want = format!("{}.json", d.resource_type);
        if path.file_name().is_none_or(|f| f != want.as_str()) {
            return Err(
                SchemaError(format!("{} describes {}; it should be named {want}", path.display(), d.resource_type)),
            );
        }
        out.push(d);
    }
    return Ok(out);
}

fn skeleton(maskoid: &Maskoid) -> Value {
    let fl = flags(maskoid).unwrap_or_default();
    let mut out = serde_json::Map::new();
    out.insert("kind".to_string(), Value::String(kind(maskoid).to_string()));
    for (name, on) in [("sensitive", fl.sensitive), ("write_only", fl.write_only), ("computed", fl.computed)] {
        if on {
            out.insert(name.to_string(), Value::Bool(true));
        }
    }
    let fields = |fs: &std::collections::BTreeMap<String, schemask_core::v1::MaskoidField>| -> Value {
        return Value::Object(fs.iter().map(|(k, f)| (k.clone(), skeleton(&f.maskoid))).collect());
    };
    match maskoid {
        Maskoid::Any(_) |
        Maskoid::Null(_) |
        Maskoid::Bool(_) |
        Maskoid::Int(_) |
        Maskoid::Float(_) |
        Maskoid::String(_) => {
        },
        Maskoid::ConstString(c) => {
            out.insert("value".to_string(), Value::String(c.value.clone()));
        },
        Maskoid::Option(e) | Maskoid::List(e) | Maskoid::Set(e) | Maskoid::StringMap(e) => {
            out.insert("element".to_string(), skeleton(&e.element));
        },
        Maskoid::Record(r) => {
            out.insert("fields".to_string(), fields(&r.fields));
        },
        Maskoid::TaggedUnion(t) => {
            out.insert("variants".to_string(), fields(&t.variants));
        },
        Maskoid::Tuple(t) => {
            out.insert(
                "elements".to_string(),
                Value::Array(t.elements.iter().map(|e| skeleton(&e.maskoid)).collect()),
            );
        },
        Maskoid::Ref(r) => {
            out.insert("name".to_string(), Value::String(r.name.clone()));
        },
    }
    return Value::Object(out);
}

fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*k).clone()).to_string());
                out.push(':');
                canonical(&m[*k], out);
            }
            out.push('}');
        },
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(x, out);
            }
            out.push(']');
        },
        other => out.push_str(&other.to_string()),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    pub sensitive: bool,
    pub write_only: bool,
    pub computed: bool,
    pub deprecated: bool,
}

pub fn flags(maskoid: &Maskoid) -> Result<Flags, SchemaError> {
    let Some(meta) = metadata(maskoid) else {
        return Ok(Flags::default());
    };
    let Some(m) = meta.as_object() else {
        return Err(SchemaError(format!("metadata must be an object, got {meta}")));
    };
    let flag = |k: &str| -> Result<bool, SchemaError> {
        return match m.get(k) {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(other) => Err(SchemaError(format!("metadata flag {k} must be a boolean, got {other}"))),
        };
    };
    return Ok(Flags {
        sensitive: flag("sensitive")?,
        write_only: flag("write_only")?,
        computed: flag("computed")?,
        deprecated: flag("deprecated")?,
    });
}

#[derive(Clone, Debug)]
pub struct Field<'a> {
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub maskoid: &'a Maskoid,
    pub optional: bool,
    pub sensitive: bool,
    pub write_only: bool,
    pub computed: bool,
    pub deprecated: bool,
}

pub fn fields<'a>(maskoid: &'a Maskoid, what: &str) -> Result<Vec<Field<'a>>, SchemaError> {
    let Maskoid::Record(rec) = unwrap_option(maskoid) else {
        return Err(SchemaError(format!("{what} is {}, not a record", kind(unwrap_option(maskoid)))));
    };
    return rec.fields.iter().map(|(name, f)| {
        let fl = flags(&f.maskoid).map_err(|e| SchemaError(format!("{what}.{name}: {e}")))?;
        return Ok(Field {
            name: name,
            description: f.description.as_deref(),
            maskoid: &f.maskoid,
            optional: matches!(f.maskoid, Maskoid::Option(_)),
            sensitive: fl.sensitive,
            write_only: fl.write_only,
            computed: fl.computed,
            deprecated: fl.deprecated,
        });
    }).collect();
}

pub fn description(maskoid: &Maskoid) -> Option<&str> {
    return match unwrap_option(maskoid) {
        Maskoid::Record(r) => r.description.as_deref(),
        _ => None,
    };
}

pub fn metadata(maskoid: &Maskoid) -> Option<&Value> {
    return match maskoid {
        Maskoid::Any(p) |
        Maskoid::Bool(p) |
        Maskoid::Float(p) |
        Maskoid::Int(p) |
        Maskoid::Null(p) |
        Maskoid::String(p) => p
            .metadata
            .as_ref(),
        Maskoid::ConstString(c) => c.metadata.as_ref(),
        Maskoid::List(e) | Maskoid::Option(e) | Maskoid::Set(e) | Maskoid::StringMap(e) => e.metadata.as_ref(),
        Maskoid::Record(r) => r.metadata.as_ref(),
        Maskoid::Ref(r) => r.metadata.as_ref(),
        Maskoid::TaggedUnion(t) => t.metadata.as_ref(),
        Maskoid::Tuple(t) => t.metadata.as_ref(),
    };
}

pub fn unwrap_option(maskoid: &Maskoid) -> &Maskoid {
    return match maskoid {
        Maskoid::Option(e) => unwrap_option(&e.element),
        other => other,
    };
}

pub fn kind(maskoid: &Maskoid) -> &'static str {
    return match maskoid {
        Maskoid::Any(_) => "any",
        Maskoid::Bool(_) => "bool",
        Maskoid::ConstString(_) => "const_string",
        Maskoid::Float(_) => "float",
        Maskoid::Int(_) => "int",
        Maskoid::List(_) => "list",
        Maskoid::Null(_) => "null",
        Maskoid::Option(_) => "option",
        Maskoid::Record(_) => "record",
        Maskoid::Ref(_) => "ref",
        Maskoid::Set(_) => "set",
        Maskoid::String(_) => "string",
        Maskoid::StringMap(_) => "string_map",
        Maskoid::TaggedUnion(_) => "tagged_union",
        Maskoid::Tuple(_) => "tuple",
    };
}

pub fn shape(maskoid: &Maskoid) -> String {
    return match maskoid {
        Maskoid::Any(_) => "any JSON".to_string(),
        Maskoid::Null(_) => "null".to_string(),
        Maskoid::Bool(_) => "bool".to_string(),
        Maskoid::Int(_) => "int".to_string(),
        Maskoid::Float(_) => "float".to_string(),
        Maskoid::String(_) => "string".to_string(),
        Maskoid::ConstString(c) => format!("{:?}", c.value),
        Maskoid::Option(e) => format!("optional {}", shape(&e.element)),
        Maskoid::List(e) => format!("list of {}", shape(&e.element)),
        Maskoid::Set(e) => format!("set of {}", shape(&e.element)),
        Maskoid::StringMap(e) => format!("map of string to {}", shape(&e.element)),
        Maskoid::Record(r) => {
            format!("object {{{}}}", r.fields.keys().map(String::as_str).collect::<Vec<_>>().join(", "))
        },
        Maskoid::Tuple(t) => {
            format!("tuple ({})", t.elements.iter().map(|e| shape(&e.maskoid)).collect::<Vec<_>>().join(", "))
        },
        Maskoid::Ref(r) => format!("reference to {}", r.name),
        Maskoid::TaggedUnion(t) => {
            format!("one of {}", t.variants.keys().map(String::as_str).collect::<Vec<_>>().join(", "))
        },
    };
}

fn walk_sensitive(maskoid: &Maskoid, prefix: &mut Pattern, out: &mut Vec<Pattern>) -> Result<(), SchemaError> {
    let fl = flags(maskoid).map_err(|e| SchemaError(format!("{prefix}: {e}")))?;
    if (fl.sensitive || fl.write_only) && prefix.len() > 0 {
        out.push(prefix.clone());
        return Ok(());
    }
    match maskoid {
        Maskoid::Any(_) |
        Maskoid::Null(_) |
        Maskoid::Bool(_) |
        Maskoid::Int(_) |
        Maskoid::Float(_) |
        Maskoid::String(_) |
        Maskoid::ConstString(_) => {
        },
        Maskoid::Option(e) => walk_sensitive(&e.element, prefix, out)?,
        Maskoid::List(e) | Maskoid::Set(e) | Maskoid::StringMap(e) => {
            prefix.0.push(PatSeg::Any);
            walk_sensitive(&e.element, prefix, out)?;
            prefix.0.pop();
        },
        Maskoid::Record(r) => {
            for (name, f) in &r.fields {
                prefix.0.push(PatSeg::Key(name.clone()));
                walk_sensitive(&f.maskoid, prefix, out)?;
                prefix.0.pop();
            }
        },
        Maskoid::Tuple(t) => {
            for (i, f) in t.elements.iter().enumerate() {
                prefix.0.push(PatSeg::Index(i));
                walk_sensitive(&f.maskoid, prefix, out)?;
                prefix.0.pop();
            }
        },
        Maskoid::Ref(_) | Maskoid::TaggedUnion(_) => {
            return Err(SchemaError(format!("{prefix}: {} shapes are not supported", kind(maskoid))));
        },
    }
    return Ok(());
}
