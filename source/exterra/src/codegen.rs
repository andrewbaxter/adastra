use std::fmt::Write;
use serde_json::Value;
use crate::schema::{
    Field,
    Maskoid,
    PROVIDER_KEY,
    ProviderSource,
    ResourceDescription,
    SchemaError,
    description,
    fields,
    kind,
    shape,
};

struct Record<'a> {
    name: String,
    maskoid: &'a Maskoid,
    input: bool,
}

struct Emitter<'a> {
    out: String,
    nested: Vec<Record<'a>>,
}

impl<'a> Emitter<'a> {
    fn rust_type(&mut self, maskoid: &'a Maskoid, hint: &str, input: bool) -> Result<String, SchemaError> {
        return Ok(match maskoid {
            Maskoid::Any(_) => "::adastra::Json".to_string(),
            Maskoid::Null(_) => "()".to_string(),
            Maskoid::String(_) | Maskoid::ConstString(_) => "String".to_string(),
            Maskoid::Int(_) => "i64".to_string(),
            Maskoid::Float(_) => "f64".to_string(),
            Maskoid::Bool(_) => "bool".to_string(),
            Maskoid::Option(e) => format!("Option<{}>", self.rust_type(&e.element, hint, input)?),
            Maskoid::List(e) | Maskoid::Set(e) => format!("Vec<{}>", self.rust_type(&e.element, hint, input)?),
            Maskoid::StringMap(e) => {
                format!("::std::collections::BTreeMap<String, {}>", self.rust_type(&e.element, hint, input)?)
            },
            Maskoid::Tuple(t) => {
                if t.elements.len() > 8 {
                    return Err(SchemaError(format!("{hint}: tuples of more than 8 elements are not supported")));
                }
                let mut out = String::from("(");
                for (i, el) in t.elements.iter().enumerate() {
                    out.push_str(&self.rust_type(&el.maskoid, &format!("{hint}{i}"), input)?);
                    out.push_str(", ");
                }
                out.push(')');
                out
            },
            Maskoid::Record(_) => {
                let name = format!("{hint}{}", if input {
                    "Input"
                } else {
                    "Output"
                });
                if !self.nested.iter().any(|r| r.name == name) {
                    self.nested.push(Record {
                        name: name.clone(),
                        maskoid: maskoid,
                        input: input,
                    });
                }
                name
            },
            Maskoid::Ref(_) | Maskoid::TaggedUnion(_) => {
                return Err(SchemaError(format!("{hint}: {} shapes are not supported by codegen", kind(maskoid))));
            },
        });
    }

    fn ref_type(&mut self, maskoid: &'a Maskoid, hint: &str, optional: bool) -> Result<String, SchemaError> {
        return Ok(match maskoid {
            Maskoid::Option(e) => self.ref_type(&e.element, hint, true)?,
            Maskoid::List(e) | Maskoid::Set(e) => {
                format!("::adastra::ListRef<{}>", self.rust_type(&e.element, hint, false)?)
            },
            Maskoid::StringMap(e) => format!("::adastra::MapRef<{}>", self.rust_type(&e.element, hint, false)?),
            Maskoid::Record(_) => format!("{}Refs", self.rust_type(maskoid, hint, false)?),
            _ if optional => format!("::adastra::Field<Option<{}>>", self.rust_type(maskoid, hint, false)?),
            _ => format!("::adastra::Field<{}>", self.rust_type(maskoid, hint, false)?),
        });
    }

    fn record(
        &mut self,
        name: &str,
        companion: &str,
        maskoid: &'a Maskoid,
        input: bool,
        extra: &[(&str, &str)],
        expiring: bool,
    ) -> Result<(), SchemaError> {
        struct Member {
            ident: String,
            key: String,
            ty: String,
            ref_ty: String,
            docs: Vec<String>,
            optional: bool,
            sensitive: bool,
        }

        let mut members: Vec<Member> = Vec::new();
        for (key, ty) in extra {
            members.push(Member {
                ident: key.to_string(),
                key: key.to_string(),
                ty: ty.to_string(),
                ref_ty: String::new(),
                docs: Vec::new(),
                optional: false,
                sensitive: false,
            });
        }
        for f in fields(maskoid, name)? {
            let hint = format!("{name}{}", camel(f.name));
            let mut docs = doc_lines(f.description, &f.maskoid_notes());
            if f.deprecated {
                docs.push("Deprecated.".to_string());
            }
            members.push(Member {
                ident: ident(f.name, &[]),
                key: f.name.to_string(),
                ty: self.rust_type(f.maskoid, &hint, input)?,
                ref_ty: if input {
                    String::new()
                } else {
                    self.ref_type(f.maskoid, &hint, false)?
                },
                docs: docs,
                optional: f.optional,
                sensitive: f.sensitive || f.write_only,
            });
        }
        let o = &mut self.out;
        if let Some(d) = description(maskoid) {
            for line in d.lines() {
                let _ = writeln!(o, "/// {line}");
            }
        }
        let _ = writeln!(o, "#[derive(Clone, Debug, PartialEq, ::serde::Serialize, ::serde::Deserialize)]");
        let _ = writeln!(o, "pub struct {name} {{");
        for m in &members {
            for line in &m.docs {
                let _ = writeln!(o, "    /// {line}");
            }
            if m.ident != m.key {
                let _ = writeln!(o, "    #[serde(rename = {:?})]", m.key);
            }
            let _ = writeln!(o, "    pub {}: {},", m.ident, m.ty);
        }
        let _ = writeln!(o, "}}");
        let _ = writeln!(o);
        let _ = writeln!(o, "impl From<{name}> for ::adastra::Field<{name}> {{");
        let _ = writeln!(o, "    fn from(v: {name}) -> Self {{");
        let _ = writeln!(o, "        ::adastra::Field::lit(v)");
        let _ = writeln!(o, "    }}");
        let _ = writeln!(o, "}}");
        let _ = writeln!(o);
        let _ = writeln!(o, "impl ::adastra::Shape for {name} {{");
        if !members.is_empty() {
            let side = if input {
                "input"
            } else {
                "output"
            };
            let _ =
                writeln!(o, "    fn {side}_schema(prefix: &::adastra::Pattern, schema: &mut ::adastra::Schema) {{");
            for m in &members {
                let _ = writeln!(o, "        let path = prefix.clone().key({:?});", m.key);
                if input && m.sensitive {
                    let _ =
                        writeln!(
                            o,
                            "        schema.inputs.push((path.clone(), ::adastra::InputAttrs {{ policy: None, sensitive: true }}));"
                        );
                }
                if !input && (m.sensitive || expiring) {
                    let _ =
                        writeln!(
                            o,
                            "        schema.outputs.push((path.clone(), ::adastra::OutputAttrs {{ expiring: {expiring}, sensitive: {} }}));",
                            m.sensitive
                        );
                }
                let _ = writeln!(o, "        <{} as ::adastra::Shape>::{side}_schema(&path, schema);", m.ty);
            }
            let _ = writeln!(o, "    }}");
        }
        let _ = writeln!(o, "}}");
        let _ = writeln!(o);
        if input {
            let required: Vec<&Member> = members.iter().filter(|m| !m.optional).collect();
            let derive_default = if required.is_empty() {
                ", Default"
            } else {
                ""
            };
            let _ = writeln!(o, "/// The fields of a [`{name}`] as node inputs: literals or references.");
            let _ = writeln!(o, "#[derive(Clone, Debug, PartialEq{derive_default})]");
            let _ = writeln!(o, "pub struct {companion} {{");
            for m in &members {
                let _ = writeln!(o, "    pub {}: ::adastra::Field<{}>,", m.ident, m.ty);
            }
            let _ = writeln!(o, "}}");
            let _ = writeln!(o);
            if !required.is_empty() {
                let params: Vec<String> =
                    required
                        .iter()
                        .map(|m| format!("{}: impl Into<::adastra::Field<{}>>", m.ident, m.ty))
                        .collect();
                let _ = writeln!(o, "impl {companion} {{");
                let _ = writeln!(o, "    /// The required fields set, every optional field null.");
                let _ = writeln!(o, "    pub fn new({}) -> Self {{", params.join(", "));
                let _ = writeln!(o, "        Self {{");
                for m in &members {
                    if m.optional {
                        let _ = writeln!(o, "            {}: ::adastra::Field::null(),", m.ident);
                    } else {
                        let _ = writeln!(o, "            {0}: {0}.into(),", m.ident);
                    }
                }
                let _ = writeln!(o, "        }}");
                let _ = writeln!(o, "    }}");
                let _ = writeln!(o, "}}");
                let _ = writeln!(o);
            }
            let _ = writeln!(o, "impl From<{companion}> for ::adastra::Field<{name}> {{");
            let arg = if members.is_empty() {
                "_f"
            } else {
                "f"
            };
            let _ = writeln!(o, "    fn from({arg}: {companion}) -> Self {{");
            let _ = writeln!(o, "        ::adastra::Field::record()");
            for m in &members {
                let _ = writeln!(o, "            .field({:?}, f.{})", m.key, m.ident);
            }
            let _ = writeln!(o, "            .finish()");
            let _ = writeln!(o, "    }}");
            let _ = writeln!(o, "}}");
        } else {
            let _ =
                writeln!(o, "/// Typed references to a [`{name}`]; see [`::adastra::Refs`] for the generic ones.");
            let _ = writeln!(o, "#[derive(Clone, Debug, PartialEq, Eq)]");
            let _ = writeln!(o, "pub struct {companion} {{");
            let _ = writeln!(o, "    base: ::adastra::RefBase,");
            let _ = writeln!(o, "}}");
            let _ = writeln!(o);
            let _ = writeln!(o, "impl ::adastra::Refs for {companion} {{");
            let _ = writeln!(o, "    type Value = {name};");
            let _ = writeln!(o);
            let _ = writeln!(o, "    fn base(&self) -> &::adastra::RefBase {{");
            let _ = writeln!(o, "        &self.base");
            let _ = writeln!(o, "    }}");
            let _ = writeln!(o);
            let _ = writeln!(o, "    fn from_base(base: ::adastra::RefBase) -> Self {{");
            let _ = writeln!(o, "        Self {{ base }}");
            let _ = writeln!(o, "    }}");
            let _ = writeln!(o, "}}");
            let _ = writeln!(o);
            let _ = writeln!(o, "impl ::adastra::Referable for {name} {{");
            let _ = writeln!(o, "    type Ref = {companion};");
            let _ = writeln!(o, "    type OptionRef = {companion};");
            let _ = writeln!(o);
            let _ = writeln!(o, "    fn reference(base: ::adastra::RefBase) -> {companion} {{");
            let _ = writeln!(o, "        {companion} {{ base }}");
            let _ = writeln!(o, "    }}");
            let _ = writeln!(o);
            let _ = writeln!(o, "    fn option_reference(base: ::adastra::RefBase) -> {companion} {{");
            let _ = writeln!(o, "        {companion} {{ base }}");
            let _ = writeln!(o, "    }}");
            let _ = writeln!(o, "}}");
            if !members.is_empty() {
                let _ = writeln!(o);
                let _ = writeln!(o, "impl {companion} {{");
                for (i, m) in members.iter().enumerate() {
                    if i > 0 {
                        let _ = writeln!(o);
                    }
                    for line in &m.docs {
                        let _ = writeln!(o, "    /// {line}");
                    }
                    let _ = writeln!(o, "    pub fn {}(&self) -> {} {{", m.ident, m.ref_ty);
                    let _ = writeln!(o, "        self.base.field::<{}>({:?})", m.ty, m.key);
                    let _ = writeln!(o, "    }}");
                }
                let _ = writeln!(o, "}}");
            }
        }
        let _ = writeln!(o);
        return Ok(());
    }

    fn drain_nested(&mut self) -> Result<(), SchemaError> {
        while let Some(r) = self.nested.pop() {
            let companion = format!("{}{}", r.name, if r.input {
                "Fields"
            } else {
                "Refs"
            });
            self.record(&r.name, &companion, r.maskoid, r.input, &[], false)?;
        }
        return Ok(());
    }
}

pub fn generate(desc: &ResourceDescription, struct_name: Option<&str>) -> Result<String, SchemaError> {
    return emit(desc, struct_name, None);
}

fn emit(
    desc: &ResourceDescription,
    struct_name: Option<&str>,
    shared_provider: Option<&str>,
) -> Result<String, SchemaError> {
    let type_id = desc.type_id().0;
    let name = struct_name.map(str::to_string).unwrap_or_else(|| camel(&desc.resource_type));
    let provider_name = shared_provider.map(|p| format!("super::{p}")).unwrap_or_else(|| format!("{name}Provider"));
    let inputs_name = format!("{name}Inputs");
    let fields_name = format!("{name}Fields");
    let outputs_name = format!("{name}Outputs");
    let refs_name = format!("{name}Refs");
    let mut e = Emitter {
        out: String::new(),
        nested: Vec::new(),
    };
    let _ =
        writeln!(e.out, "// Generated by adastra-exterra from the schema of `{}`. Do not edit.", desc.resource_type);
    let _ = writeln!(e.out);
    if shared_provider.is_none() {
        e.record(&provider_name, &format!("{provider_name}Fields"), &desc.provider, true, &[], false)?;
        e.drain_nested()?;
    }
    e.record(&inputs_name, &fields_name, &desc.params, true, &[(PROVIDER_KEY, &provider_name)], false)?;
    e.drain_nested()?;
    e.record(&outputs_name, &refs_name, &desc.state, false, &[], desc.is_data_source())?;
    e.drain_nested()?;
    let o = &mut e.out;
    let _ =
        writeln!(
            o,
            "/// Builder for `{}` nodes. [`Self::build`] adds the node to a graph; `.into()` gives the bare definition.",
            desc.resource_type
        );
    let _ = writeln!(o, "#[derive(Clone, Debug)]");
    let _ = writeln!(o, "pub struct {name} {{");
    let _ = writeln!(o, "    def: ::adastra::NodeDef,");
    let _ = writeln!(o, "}}");
    let _ = writeln!(o);
    let _ = writeln!(o, "impl {name} {{");
    let _ = writeln!(o, "    pub const TYPE_ID: &'static str = {type_id:?};");
    let _ = writeln!(o, "    pub const RESOURCE_TYPE: &'static str = {:?};", desc.resource_type);
    let _ = writeln!(o);
    let _ = writeln!(o, "    /// A node with the given id and provider configuration (credentials, region, ...).");
    let _ =
        writeln!(
            o,
            "    pub fn new(id: impl Into<::adastra::NodeId>, provider: impl Into<::adastra::Field<{provider_name}>>) -> Self {{"
        );
    let _ =
        writeln!(
            o,
            "        Self {{ def: ::adastra::NodeDef::new(id, Self::TYPE_ID, ::adastra::Expr::default()).input({PROVIDER_KEY:?}, provider) }}"
        );
    let _ = writeln!(o, "    }}");
    let _ = writeln!(o);
    for f in fields(&desc.params, &inputs_name)? {
        let method = ident(f.name, &["new", "set", "with", "id", "build", PROVIDER_KEY]);
        let mut scratch = Emitter {
            out: String::new(),
            nested: Vec::new(),
        };
        let ty = scratch.rust_type(f.maskoid, &format!("{inputs_name}{}", camel(f.name)), true)?;
        for line in doc_lines(f.description, &f.maskoid_notes()) {
            let _ = writeln!(o, "    /// {line}");
        }
        if f.deprecated {
            let _ = writeln!(o, "    /// Deprecated.");
        }
        let _ = writeln!(o, "    pub fn {method}(self, value: impl Into<::adastra::Field<{ty}>>) -> Self {{");
        let _ = writeln!(o, "        Self {{ def: self.def.input::<{ty}>({:?}, value) }}", f.name);
        let _ = writeln!(o, "    }}");
        let _ = writeln!(o);
    }
    let _ = writeln!(o, "    /// Set any attribute by name, for attributes this schema does not know.");
    let _ = writeln!(o, "    pub fn set(self, name: &str, value: ::adastra::Expr) -> Self {{");
    let _ = writeln!(o, "        Self {{ def: self.def.input::<::adastra::Json>(name, value) }}");
    let _ = writeln!(o, "    }}");
    let _ = writeln!(o);
    let _ = writeln!(o, "    /// Adjust the node definition: descriptor, delete parameters, overrides, edges.");
    let _ =
        writeln!(o, "    pub fn with(mut self, f: impl FnOnce(::adastra::NodeDef) -> ::adastra::NodeDef) -> Self {{");
    let _ = writeln!(o, "        self.def = f(self.def);");
    let _ = writeln!(o, "        self");
    let _ = writeln!(o, "    }}");
    let _ = writeln!(o);
    let _ = writeln!(o, "    pub fn id(&self) -> &::adastra::NodeId {{");
    let _ = writeln!(o, "        &self.def.id");
    let _ = writeln!(o, "    }}");
    let _ = writeln!(o);
    let _ = writeln!(o, "    /// Adds the node to the graph as a root and returns references to its outputs.");
    let _ = writeln!(o, "    pub fn build(self, graph: &mut ::adastra::Graph) -> {refs_name} {{");
    let _ = writeln!(o, "        let refs = <{refs_name} as ::adastra::Refs>::of(self.def.id.clone());");
    let _ = writeln!(o, "        graph.add_root(self.def);");
    let _ = writeln!(o, "        refs");
    let _ = writeln!(o, "    }}");
    let _ = writeln!(o, "}}");
    let _ = writeln!(o);
    let _ = writeln!(o, "impl From<{name}> for ::adastra::NodeDef {{");
    let _ = writeln!(o, "    fn from(b: {name}) -> ::adastra::NodeDef {{");
    let _ = writeln!(o, "        b.def");
    let _ = writeln!(o, "    }}");
    let _ = writeln!(o, "}}");
    return Ok(e.out);
}

pub fn generate_all(descs: &[ResourceDescription]) -> Result<String, SchemaError> {
    let Some(first) = descs.first() else {
        return Err(SchemaError("no descriptions to generate from".to_string()));
    };
    let source: &ProviderSource = &first.source;
    let describe_config: &Value = &first.describe_config;
    for d in descs {
        if d.source != *source {
            return Err(
                SchemaError(
                    format!(
                        "{} was described from {} but {} from {source}",
                        d.resource_type,
                        d.source,
                        first.resource_type
                    ),
                ),
            );
        }
        if d.describe_config != *describe_config {
            return Err(
                SchemaError(
                    format!(
                        "{} was described with configuration {} but {} with {describe_config}",
                        d.resource_type,
                        d.describe_config,
                        first.resource_type
                    ),
                ),
            );
        }
    }
    let mut o = String::new();
    let mut shared = None;
    let provider_json = |d: &ResourceDescription| serde_json::to_value(&d.provider).expect("a shape serializes");
    if descs.iter().all(|d| provider_json(d) == provider_json(first)) {
        let name = format!("{}Provider", camel(&source.name));
        let mut e = Emitter {
            out: String::new(),
            nested: Vec::new(),
        };
        e.record(&name, &format!("{name}Fields"), &first.provider, true, &[], false)?;
        e.drain_nested()?;
        o.push_str(&e.out);
        shared = Some(name);
    }
    for d in descs {
        let _ = writeln!(o, "pub mod {} {{", ident(&d.resource_type.replace('.', "_"), &[]));
        for line in emit(d, None, shared.as_deref())?.lines() {
            if line.is_empty() {
                let _ = writeln!(o);
            } else {
                let _ = writeln!(o, "    {line}");
            }
        }
        let _ = writeln!(o, "}}");
        let _ = writeln!(o);
    }
    let _ = writeln!(o, "/// The provider these types were generated from: {source}.");
    let _ = writeln!(o, "pub fn provider() -> ::adastra_exterra::ProviderSource {{");
    let _ = writeln!(o, "    ::adastra_exterra::ProviderSource {{");
    let _ = writeln!(o, "        registry: {:?}.to_string(),", source.registry);
    let _ = writeln!(o, "        namespace: {:?}.to_string(),", source.namespace);
    let _ = writeln!(o, "        name: {:?}.to_string(),", source.name);
    let _ = writeln!(o, "        version: {:?}.to_string(),", source.version);
    let _ = writeln!(o, "    }}");
    let _ = writeln!(o, "}}");
    let _ = writeln!(o);
    let _ = writeln!(o, "/// Each resource type with the hash of the description it was generated from.");
    let _ = writeln!(o, "pub const SCHEMAS: &[(&str, &str)] = &[");
    for d in descs {
        let _ = writeln!(o, "    ({:?}, {:?}),", d.resource_type, d.hash());
    }
    let _ = writeln!(o, "];");
    let _ = writeln!(o);
    let _ = writeln!(o, "/// The provider configuration the descriptions were read with.");
    let _ = writeln!(o, "pub const DESCRIBE_CONFIG: &str = {:?};", describe_config.to_string());
    let _ = writeln!(o);
    let _ = writeln!(o, "/// Registers every type above, running the provider binary for [`provider`]");
    let _ = writeln!(o, "/// (downloaded on first use). Fails if its schemas differ from the generated ones.");
    let _ = writeln!(o, "pub fn register(");
    let _ = writeln!(o, "    host: &::std::sync::Arc<::adastra_exterra::Host>,");
    let _ = writeln!(o, "    registry: &mut ::adastra::Registry,");
    let _ = writeln!(o, ") -> Result<Vec<::adastra::TypeId>, ::adastra_exterra::Error> {{");
    let _ = writeln!(o, "    register_with(host, registry, &provider().binary()?)");
    let _ = writeln!(o, "}}");
    let _ = writeln!(o);
    let _ = writeln!(o, "/// [`register`] with an explicit provider binary, such as a local build.");
    let _ = writeln!(o, "pub fn register_with(");
    let _ = writeln!(o, "    host: &::std::sync::Arc<::adastra_exterra::Host>,");
    let _ = writeln!(o, "    registry: &mut ::adastra::Registry,");
    let _ = writeln!(o, "    binary: &::std::path::Path,");
    let _ = writeln!(o, ") -> Result<Vec<::adastra::TypeId>, ::adastra_exterra::Error> {{");
    let _ = writeln!(o, "    host.register_verified(registry, &provider(), binary, DESCRIBE_CONFIG, SCHEMAS)");
    let _ = writeln!(o, "}}");
    return Ok(o);
}

impl Field<'_> {
    fn maskoid_notes(&self) -> Vec<String> {
        let mut notes = vec![format!("Shape: {}.", shape(self.maskoid))];
        let mut flags = Vec::new();
        if self.optional {
            flags.push("optional");
        }
        if self.computed {
            flags.push("computed if omitted");
        }
        if self.sensitive {
            flags.push("sensitive");
        }
        if self.write_only {
            flags.push("write-only");
        }
        if !flags.is_empty() {
            notes.push(format!("Flags: {}.", flags.join(", ")));
        }
        return notes;
    }
}

fn doc_lines(description: Option<&str>, notes: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(d) = description {
        out.extend(d.lines().map(|l| l.replace("```", "` ` `")));
        out.push(String::new());
    }
    out.extend(notes.iter().cloned());
    return out;
}

pub fn ident(name: &str, reserved: &[&str]) -> String {
    let mut s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' {
        c
    } else {
        '_'
    }).collect();
    if s.chars().next().is_none_or(|c| c.is_ascii_digit()) {
        s.insert(0, '_');
    }
    let keywords: &[&str] =
        &[
            "as",
            "break",
            "const",
            "continue",
            "crate",
            "else",
            "enum",
            "extern",
            "false",
            "fn",
            "for",
            "if",
            "impl",
            "in",
            "let",
            "loop",
            "match",
            "mod",
            "move",
            "mut",
            "pub",
            "ref",
            "return",
            "self",
            "Self",
            "static",
            "struct",
            "super",
            "trait",
            "true",
            "type",
            "unsafe",
            "use",
            "where",
            "while",
            "async",
            "await",
            "dyn",
            "abstract",
            "become",
            "box",
            "do",
            "final",
            "macro",
            "override",
            "priv",
            "typeof",
            "unsized",
            "virtual",
            "yield",
            "try",
            "gen",
        ];
    if keywords.contains(&s.as_str()) || reserved.contains(&s.as_str()) {
        s.push('_');
    }
    return s;
}

pub fn camel(resource_type: &str) -> String {
    let mut out = String::new();
    let mut up = true;
    for c in resource_type.chars() {
        if c == '_' || c == '.' || c == '-' {
            up = true;
        } else if up {
            out.extend(c.to_uppercase());
            up = false;
        } else {
            out.push(c);
        }
    }
    return out;
}
