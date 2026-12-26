pub use schemask_core::v1::Maskoid;
use {
    adastra::{
        ChangePolicy,
        PatSeg,
        Pattern,
        Schema,
        TypeId,
    },
    serde::{
        Deserialize,
        Serialize,
    },
    serde_json::Value,
    sha2::Digest,
    std::fmt,
};

pub const DATA_PREFIX: &str = "data.";
pub const DEFAULT_REGISTRY: &str = "registry.terraform.io";
pub const EPHEMERAL_PREFIX: &str = "ephemeral.";

pub(crate) fn computed(param: Option<&Maskoid>) -> bool {
    return param.is_none_or(|p| flags(p).is_ok_and(|f| f.computed));
}

#[derive(Clone, Debug)]
pub struct Field<'a> {
    pub computed: bool,
    pub deprecated: bool,
    pub description: Option<&'a str>,
    pub ephemeral: bool,
    pub maskoid: &'a Maskoid,
    pub name: &'a str,
    pub optional: bool,
    pub sensitive: bool,
    pub write_only: bool,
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
            ephemeral: fl.ephemeral,
            computed: fl.computed,
            deprecated: fl.deprecated,
        });
    }).collect();
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Fields<'a> {
    pub exclude: &'a [&'a str],
    pub include: Option<&'a [&'a str]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    pub computed: bool,
    pub deprecated: bool,
    pub ephemeral: bool,
    pub sensitive: bool,
    pub write_only: bool,
}

pub fn flags(maskoid: &Maskoid) -> Result<Flags, SchemaError> {
    let meta = maskoid.metadata();
    let Some(meta) = meta else {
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
        ephemeral: flag("ephemeral")?,
    });
}

pub(crate) fn from_terraform(terraform: &Maskoid, v: &mut Value) {
    if let Some(element) = single_block(terraform) {
        if let Value::Array(items) = v {
            *v = std::mem::take(items).into_iter().next().unwrap_or(Value::Null);
            from_terraform(element, v);
        }
        return;
    }
    match (terraform, v) {
        (Maskoid::Option(e), v) => from_terraform(&e.element, v),
        (Maskoid::List(e) | Maskoid::Set(e), Value::Array(items)) => {
            items.iter_mut().for_each(|i| from_terraform(&e.element, i));
        },
        (Maskoid::StringMap(e), Value::Object(m)) => m.values_mut().for_each(|i| from_terraform(&e.element, i)),
        (Maskoid::Record(r), Value::Object(m)) => {
            for (k, f) in &r.fields {
                if let Some(x) = m.get_mut(k) {
                    from_terraform(&f.maskoid, x);
                }
            }
        },
        (Maskoid::Tuple(t), Value::Array(items)) => {
            for (f, x) in t.elements.iter().zip(items) {
                from_terraform(&f.maskoid, x);
            }
        },
        _ => { },
    }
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSource {
    pub name: String,
    pub namespace: String,
    pub registry: String,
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
    pub fn parse(reference: &str) -> Result<ProviderSource, SchemaError> {
        let Some((source, version)) = reference.rsplit_once('@') else {
            return Err(
                SchemaError(
                    format!(
                        "provider {reference:?} is not `[registry/]namespace/name@version`, such as `hashicorp/null@3.2.4`"
                    ),
                ),
            );
        };
        return ProviderSource::new(source, version);
    }

    pub fn reference(&self) -> String {
        if self.registry == DEFAULT_REGISTRY {
            return format!("{}/{}@{}", self.namespace, self.name, self.version);
        }
        return format!("{}/{}/{}@{}", self.registry, self.namespace, self.name, self.version);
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
    pub params: Maskoid,
    pub provider: Maskoid,
    pub provider_name: String,
    pub resource_type: String,
    pub state: Maskoid,
}

impl ResourceDescription {
    pub(crate) fn applied_state(&self) -> Maskoid {
        fn walk(state: &Maskoid, params: Option<&Maskoid>) -> Maskoid {
            let nullable = matches!(params, Some(Maskoid::Option(_))) && !computed(params);
            let mut out = match state {
                Maskoid::Option(e) if !nullable => {
                    let mut inner = (*e.element).clone();
                    if let Some(Value::Object(outer)) = &e.metadata {
                        let meta = inner.metadata_mut();
                        let mut merged = match meta.take() {
                            Some(Value::Object(m)) => m,
                            _ => serde_json::Map::new(),
                        };
                        merged.extend(outer.clone());
                        *meta = Some(Value::Object(merged));
                    }
                    return walk(&inner, params.map(unwrap_option));
                },
                other => other.clone(),
            };
            let params = params.map(unwrap_option);
            match &mut out {
                Maskoid::Option(e) => *e.element = walk(&e.element, params),
                Maskoid::List(e) | Maskoid::Set(e) | Maskoid::StringMap(e) => {
                    let p = match params {
                        Some(Maskoid::List(p) | Maskoid::Set(p) | Maskoid::StringMap(p)) => Some(&*p.element),
                        _ => None,
                    };
                    *e.element = walk(&e.element, p);
                },
                Maskoid::Record(r) => {
                    for (k, f) in &mut r.fields {
                        let p = match params {
                            Some(Maskoid::Record(p)) => p.fields.get(k).map(|f| &f.maskoid),
                            _ => None,
                        };
                        f.maskoid = walk(&f.maskoid, p);
                    }
                },
                _ => { },
            }
            return out;
        }

        return walk(&self.state, Some(&self.params));
    }

    pub(crate) fn for_adastra(&self) -> ResourceDescription {
        fn walk(maskoid: &Maskoid) -> Maskoid {
            if let Some(element) = single_block(maskoid) {
                let mut out = walk(element);
                let required =
                    maskoid.metadata().and_then(|m| m.get("min_items")).and_then(Value::as_i64) >= Some(1);
                if matches!(maskoid, Maskoid::Option(_)) || !required {
                    out = Maskoid::option(out);
                }
                let mut meta = match maskoid.metadata() {
                    Some(Value::Object(m)) => m.clone(),
                    _ => serde_json::Map::new(),
                };
                meta.remove("max_items");
                meta.remove("min_items");
                if let Some(Value::Object(own)) = out.metadata() {
                    meta.extend(own.clone());
                }
                if !meta.is_empty() {
                    *out.metadata_mut() = Some(Value::Object(meta));
                }
                return out;
            }
            let mut out = maskoid.clone();
            match &mut out {
                Maskoid::Option(e) | Maskoid::List(e) | Maskoid::Set(e) | Maskoid::StringMap(e) => {
                    *e.element = walk(&e.element);
                },
                Maskoid::Record(r) => r.fields.values_mut().for_each(|f| f.maskoid = walk(&f.maskoid)),
                Maskoid::Tuple(t) => t.elements.iter_mut().for_each(|f| f.maskoid = walk(&f.maskoid)),
                _ => { },
            }
            return out;
        }

        let mut state = walk(&self.state);
        if self.is_ephemeral() && let Maskoid::Record(r) = &mut state {
            for f in r.fields.values_mut() {
                let mut meta = match f.maskoid.metadata() {
                    Some(Value::Object(m)) => m.clone(),
                    _ => serde_json::Map::new(),
                };
                meta.insert("ephemeral".to_string(), Value::Bool(true));
                *f.maskoid.metadata_mut() = Some(Value::Object(meta));
            }
        }
        return ResourceDescription {
            params: walk(&self.params),
            provider: walk(&self.provider),
            provider_name: self.provider_name.clone(),
            resource_type: self.resource_type.clone(),
            state: state,
        };
    }

    pub fn hash(&self) -> String {
        fn skeleton(maskoid: &Maskoid) -> Value {
            let fl = flags(maskoid).unwrap_or_default();
            let mut out = serde_json::Map::new();
            out.insert("kind".to_string(), Value::String(kind(maskoid).to_string()));
            for (
                name,
                on,
            ) in [("sensitive", fl.sensitive), ("write_only", fl.write_only), ("computed", fl.computed)] {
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

        let v = serde_json::json!({
            "resource_type": self.resource_type,
            "provider": skeleton(&self.provider),
            "params": skeleton(&self.params),
            "state": skeleton(&self.state),
        });
        let mut text = String::new();
        canonical(&v, &mut text);
        return crate::hex(&sha2::Sha256::digest(text.as_bytes()));
    }

    pub fn is_data_source(&self) -> bool {
        return self.resource_type.starts_with(DATA_PREFIX);
    }

    pub fn is_ephemeral(&self) -> bool {
        return self.resource_type.starts_with(EPHEMERAL_PREFIX);
    }

    pub fn schema(&self) -> Result<Schema, SchemaError> {
        let desc = self.for_adastra();

        fn flagged(
            maskoid: &Maskoid,
            pick: fn(&Flags) -> bool,
            prefix: &mut Pattern,
            out: &mut Vec<Pattern>,
        ) -> Result<(), SchemaError> {
            let fl = flags(maskoid).map_err(|e| SchemaError(format!("{prefix}: {e}")))?;
            if pick(&fl) && prefix.len() > 0 {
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
                Maskoid::Option(e) => flagged(&e.element, pick, prefix, out)?,
                Maskoid::List(e) | Maskoid::Set(e) | Maskoid::StringMap(e) => {
                    prefix.0.push(PatSeg::Any);
                    flagged(&e.element, pick, prefix, out)?;
                    prefix.0.pop();
                },
                Maskoid::Record(r) => {
                    for (name, f) in &r.fields {
                        prefix.0.push(PatSeg::Key(name.clone()));
                        flagged(&f.maskoid, pick, prefix, out)?;
                        prefix.0.pop();
                    }
                },
                Maskoid::Tuple(t) => {
                    for (i, f) in t.elements.iter().enumerate() {
                        prefix.0.push(PatSeg::Index(i));
                        flagged(&f.maskoid, pick, prefix, out)?;
                        prefix.0.pop();
                    }
                },
                Maskoid::Ref(_) | Maskoid::TaggedUnion(_) => {
                    return Err(SchemaError(format!("{prefix}: {} shapes are not supported", kind(maskoid))));
                },
            }
            return Ok(());
        }

        let mut schema = Schema::new();
        for f in fields(&desc.params, &desc.resource_type)? {
            schema = schema.input(f.name, ChangePolicy::Update);
        }
        let mut out = Vec::new();
        flagged(&desc.provider, |f| f.sensitive, &mut Pattern::root(), &mut out)?;
        for p in out {
            schema = schema.sensitive_provider_config(p);
        }
        let mut out = Vec::new();
        flagged(&desc.params, |f| f.sensitive, &mut Pattern::root(), &mut out)?;
        for p in out {
            schema = schema.sensitive_input(p);
        }
        let mut out = Vec::new();
        flagged(&desc.params, |f| f.write_only, &mut Pattern::root(), &mut out)?;
        for p in out {
            schema = schema.ephemeral_input(p);
        }

        fn sets(maskoid: &Maskoid, prefix: &mut Pattern, out: &mut Vec<Pattern>) {
            match maskoid {
                Maskoid::Option(e) => sets(&e.element, prefix, out),
                Maskoid::List(e) | Maskoid::Set(e) | Maskoid::StringMap(e) => {
                    if matches!(maskoid, Maskoid::Set(_)) {
                        out.push(prefix.clone());
                    }
                    prefix.0.push(PatSeg::Any);
                    sets(&e.element, prefix, out);
                    prefix.0.pop();
                },
                Maskoid::Record(r) => {
                    for (name, f) in &r.fields {
                        prefix.0.push(PatSeg::Key(name.clone()));
                        sets(&f.maskoid, prefix, out);
                        prefix.0.pop();
                    }
                },
                Maskoid::Tuple(t) => {
                    for (i, f) in t.elements.iter().enumerate() {
                        prefix.0.push(PatSeg::Index(i));
                        sets(&f.maskoid, prefix, out);
                        prefix.0.pop();
                    }
                },
                _ => { },
            }
        }

        let mut out = Vec::new();
        sets(&desc.params, &mut Pattern::root(), &mut out);
        for p in out {
            schema = schema.unordered_input(p);
        }
        let mut out = Vec::new();
        flagged(&desc.state, |f| f.sensitive, &mut Pattern::root(), &mut out)?;
        for p in out {
            schema = schema.sensitive_output(p);
        }
        let mut out = Vec::new();
        flagged(&desc.state, |f| f.ephemeral, &mut Pattern::root(), &mut out)?;
        for p in out {
            schema = schema.ephemeral_output(p);
        }
        return Ok(schema);
    }

    pub fn type_id(&self) -> TypeId {
        return TypeId::new(format!("exterra:{}:{}", self.provider_name, self.resource_type));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaError(pub String);

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        return f.write_str(&self.0);
    }
}

impl std::error::Error for SchemaError { }

pub(crate) fn single_block(maskoid: &Maskoid) -> Option<&Maskoid> {
    if maskoid.metadata().and_then(|m| m.get("max_items")).and_then(Value::as_i64) != Some(1) {
        return None;
    }
    return match maskoid {
        Maskoid::Option(e) => match &*e.element {
            Maskoid::List(l) | Maskoid::Set(l) => Some(&l.element),
            _ => None,
        },
        Maskoid::List(l) | Maskoid::Set(l) => Some(&l.element),
        _ => None,
    };
}

pub(crate) fn terraform_path(terraform: &Maskoid, path: &[String], toward: Toward) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = terraform;
    let mut rest = path;
    loop {
        if let Some(element) = single_block(at) && !rest.is_empty() {
            match toward {
                Toward::Terraform => out.push("0".to_string()),
                Toward::Adastra => rest = &rest[1..],
            }
            at = element;
            continue;
        }
        if let Maskoid::Option(e) = at {
            at = &e.element;
            continue;
        }
        let Some((seg, tail)) = rest.split_first() else {
            return out;
        };
        out.push(seg.clone());
        rest = tail;
        at = match at {
            Maskoid::List(e) | Maskoid::Set(e) | Maskoid::StringMap(e) => &e.element,
            Maskoid::Record(r) => match r.fields.get(seg) {
                Some(f) => &f.maskoid,
                None => break,
            },
            Maskoid::Tuple(t) => match seg.parse::<usize>().ok().and_then(|i| t.elements.get(i)) {
                Some(f) => &f.maskoid,
                None => break,
            },
            _ => break,
        };
    }
    out.extend(rest.iter().cloned());
    return out;
}

pub(crate) fn to_terraform(terraform: &Maskoid, v: &mut Value) {
    if let Some(element) = single_block(terraform) {
        if !v.is_null() {
            to_terraform(element, v);
            *v = Value::Array(vec![v.take()]);
        } else if !matches!(terraform, Maskoid::Option(_)) {
            *v = Value::Array(vec![]);
        }
        return;
    }
    match (terraform, v) {
        (Maskoid::Option(e), v) => to_terraform(&e.element, v),
        (Maskoid::List(e) | Maskoid::Set(e), Value::Array(items)) => {
            items.iter_mut().for_each(|i| to_terraform(&e.element, i));
        },
        (Maskoid::StringMap(e), Value::Object(m)) => m.values_mut().for_each(|i| to_terraform(&e.element, i)),
        (Maskoid::Record(r), Value::Object(m)) => {
            for (k, f) in &r.fields {
                if let Some(x) = m.get_mut(k) {
                    to_terraform(&f.maskoid, x);
                }
            }
        },
        (Maskoid::Tuple(t), Value::Array(items)) => {
            for (f, x) in t.elements.iter().zip(items) {
                to_terraform(&f.maskoid, x);
            }
        },
        _ => { },
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Toward {
    Adastra,
    Terraform,
}

pub fn unwrap_option(maskoid: &Maskoid) -> &Maskoid {
    return match maskoid {
        Maskoid::Option(e) => unwrap_option(&e.element),
        other => other,
    };
}
