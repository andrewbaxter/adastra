use adastra::{
    ChangePolicy,
    Schema,
};
use serde::{
    Deserialize,
    Serialize,
};
use serde_json::{
    Map,
    Value,
};

pub const PROVIDER_KEY: &str = "provider";
pub const DATA_PREFIX: &str = "data.";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResourceDescription {
    pub resource_type: String,
    pub provider: Value,
    pub params: Value,
    pub state: Value,
}

impl ResourceDescription {
    pub fn is_data_source(&self) -> bool {
        return self.resource_type.starts_with(DATA_PREFIX);
    }

    pub fn schema(&self) -> Schema {
        let mut schema = Schema::new(if self.is_data_source() {
            ChangePolicy::Replace
        } else {
            ChangePolicy::Update
        });
        let mut prefix = vec![PROVIDER_KEY.to_string()];
        for p in sensitive_paths(&self.provider, &mut prefix) {
            schema = schema.sensitive_input(&p.join("/"));
        }
        for p in sensitive_paths(&self.params, &mut Vec::new()) {
            schema = schema.sensitive_input(&p.join("/"));
        }
        for p in sensitive_paths(&self.state, &mut Vec::new()) {
            schema = schema.sensitive_output(&p.join("/"));
        }
        let params = fields(&self.params);
        for f in fields(&self.state) {
            match params.iter().find(|p| p.name == f.name) {
                Some(p) if !p.computed => schema = schema.output(f.name),
                _ => schema = schema.volatile_output(f.name),
            }
        }
        return schema;
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field<'a> {
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub maskoid: &'a Value,
    pub optional: bool,
    pub sensitive: bool,
    pub write_only: bool,
    pub computed: bool,
    pub deprecated: bool,
}

pub fn fields(maskoid: &Value) -> Vec<Field<'_>> {
    let Some(rec) = unwrap_option(maskoid).get("record") else {
        return Vec::new()
    };
    let Some(fs) = rec.get("fields").and_then(Value::as_object) else {
        return Vec::new()
    };
    return fs.iter().map(|(name, f)| {
        let m = f.get("maskoid").unwrap_or(&Value::Null);
        let meta = metadata(m);
        let flag = |k: &str| meta.and_then(|md| md.get(k)).and_then(Value::as_bool).unwrap_or(false);
        return Field {
            name: name,
            description: f.get("description").and_then(Value::as_str),
            maskoid: m,
            optional: m.get("option").is_some(),
            sensitive: flag("sensitive"),
            write_only: flag("write_only"),
            computed: flag("computed"),
            deprecated: flag("deprecated"),
        };
    }).collect();
}

pub fn description(maskoid: &Value) -> Option<&str> {
    return unwrap_option(maskoid).get("record")?.get("description")?.as_str();
}

pub fn metadata(maskoid: &Value) -> Option<&Map<String, Value>> {
    let (_, body) = maskoid.as_object()?.iter().next()?;
    return body.get("metadata")?.as_object();
}

pub fn unwrap_option(maskoid: &Value) -> &Value {
    return match maskoid.get("option").and_then(|o| o.get("element")) {
        Some(inner) => unwrap_option(inner),
        None => maskoid,
    };
}

pub fn shape(maskoid: &Value) -> String {
    let Some((kind, body)) = maskoid.as_object().and_then(|m| m.iter().next()) else {
        return "any".to_string();
    };
    let elem = || body.get("element").map(shape).unwrap_or_else(|| "any".to_string());
    return match kind.as_str() {
        "option" => format!("optional {}", elem()),
        "list" => format!("list of {}", elem()),
        "set" => format!("set of {}", elem()),
        "string_map" => format!("map of string to {}", elem()),
        "record" => {
            let names: Vec<&str> =
                body
                    .get("fields")
                    .and_then(Value::as_object)
                    .map(|f| f.keys().map(String::as_str).collect())
                    .unwrap_or_default();
            format!("object {{{}}}", names.join(", "))
        },
        "tuple" => "tuple".to_string(),
        "const_string" => format!("\"{}\"", body.get("value").and_then(Value::as_str).unwrap_or("")),
        other => other.to_string(),
    };
}

fn sensitive_paths(maskoid: &Value, prefix: &mut Vec<String>) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    walk_sensitive(maskoid, prefix, &mut out);
    return out;
}

fn walk_sensitive(maskoid: &Value, prefix: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    let is_sensitive = metadata(maskoid).is_some_and(|m| {
        return ["sensitive", "write_only"].iter().any(|k| m.get(*k).and_then(Value::as_bool) == Some(true));
    });
    if is_sensitive && !prefix.is_empty() {
        out.push(prefix.clone());
        return;
    }
    let Some((kind, body)) = maskoid.as_object().and_then(|m| m.iter().next()) else {
        return
    };
    match kind.as_str() {
        "option" => {
            if let Some(e) = body.get("element") {
                walk_sensitive(e, prefix, out);
            }
        },
        "list" | "set" | "string_map" => {
            if let Some(e) = body.get("element") {
                prefix.push("*".to_string());
                walk_sensitive(e, prefix, out);
                prefix.pop();
            }
        },
        "record" => {
            if let Some(fs) = body.get("fields").and_then(Value::as_object) {
                for (name, f) in fs {
                    if let Some(m) = f.get("maskoid") {
                        prefix.push(name.clone());
                        walk_sensitive(m, prefix, out);
                        prefix.pop();
                    }
                }
            }
        },
        "tuple" => {
            if let Some(els) = body.get("elements").and_then(Value::as_array) {
                for (i, f) in els.iter().enumerate() {
                    if let Some(m) = f.get("maskoid") {
                        prefix.push(i.to_string());
                        walk_sensitive(m, prefix, out);
                        prefix.pop();
                    }
                }
            }
        },
        _ => { },
    }
}
