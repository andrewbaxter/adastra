use {
    crate::schema::{
        Maskoid,
        ResourceDescription,
        SchemaError,
        fields,
        kind,
        shape,
        unwrap_option,
    },
    std::fmt::Write,
};

pub(crate) fn camel(resource_type: &str) -> String {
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

pub(crate) fn emit(desc: &ResourceDescription, shared_provider: Option<&str>) -> Result<String, SchemaError> {
    let type_id = desc.type_id().to_string();
    let name = camel(&desc.resource_type);
    let provider_name = shared_provider.map(str::to_string).unwrap_or_else(|| format!("{name}Provider"));
    let outputs_name = format!("{name}Outputs");
    let mut e = Emitter {
        out: String::new(),
        nested: Vec::new(),
    };
    if shared_provider.is_none() {
        e.record(&provider_name, "", &desc.provider, true, false)?;
        e.drain_nested()?;
    }
    let params = e.members(&desc.params, &format!("{name}Inputs"), true)?;
    e.drain_nested()?;
    e.record(&outputs_name, &format!("{name}Ref"), &desc.state, false, desc.is_data_source())?;
    e.drain_nested()?;
    let o = &mut e.out;
    let _ = writeln!(o, "/// The required configuration of a `{}` node.", desc.resource_type);
    let _ = writeln!(o, "pub struct Build{name} {{");
    let _ = writeln!(o, "    pub id: ::adastra::NodeId,");
    let _ = writeln!(o, "    /// Human-readable, shown in logs.");
    let _ = writeln!(o, "    pub descriptor: String,");
    let _ = writeln!(o, "    /// Provider configuration: credentials, region, ...");
    let _ = writeln!(o, "    pub provider: ::adastra::Field<{provider_name}>,");
    for m in params.iter().filter(|m| !m.optional) {
        for line in &m.docs {
            let _ = writeln!(o, "    /// {line}");
        }
        let _ =
            writeln!(o, "    pub {}: ::adastra::Field<{}>,", ident(&m.key, &["id", "descriptor", "provider"]), m.ty);
    }
    let _ = writeln!(o, "}}");
    let _ = writeln!(o);
    let _ = writeln!(o, "impl Build{name} {{");
    let _ = writeln!(o, "    pub fn build(self) -> {name} {{");
    let _ =
        writeln!(
            o,
            "        let def = ::adastra::NodeDef::new::<::adastra::Json>(self.id, self.descriptor, ::adastra::TypeId::new({type_id:?}), ::adastra::Expr::default())"
        );
    let _ = writeln!(o, "            .provider_config::<{provider_name}>(self.provider)");
    for m in params.iter().filter(|m| !m.optional) {
        let _ =
            writeln!(
                o,
                "            .input::<{}>({:?}, self.{})",
                m.ty,
                m.key,
                ident(&m.key, &["id", "descriptor", "provider"])
            );
    }
    let _ = writeln!(o, "            ;");
    let _ = writeln!(o, "        {name} {{ def }}");
    let _ = writeln!(o, "    }}");
    let _ = writeln!(o, "}}");
    let _ = writeln!(o);
    let _ = writeln!(o, "/// A `{}` node being configured; [`Self::add`] puts it in a graph.", desc.resource_type);
    let _ = writeln!(o, "#[derive(Clone, Debug)]");
    let _ = writeln!(o, "pub struct {name} {{");
    let _ = writeln!(o, "    def: ::adastra::NodeDef,");
    let _ = writeln!(o, "}}");
    let _ = writeln!(o);
    let _ = writeln!(o, "impl {name} {{");
    let _ = writeln!(o, "    pub const TYPE_ID: &'static str = {type_id:?};");
    let _ = writeln!(o);
    for m in params.iter().filter(|m| m.optional) {
        for line in &m.docs {
            let _ = writeln!(o, "    /// {line}");
        }
        let _ =
            writeln!(
                o,
                "    pub fn {}(self, value: impl Into<::adastra::Field<{}>>) -> Self {{",
                ident(&format!("set_{}", m.key), &[]),
                m.ty
            );
        let _ = writeln!(o, "        Self {{ def: self.def.input::<{}>({:?}, value) }}", m.ty, m.key);
        let _ = writeln!(o, "    }}");
        let _ = writeln!(o);
    }
    for m in ["after", "delete_after", "previous_delete_after"] {
        let _ = writeln!(o, "    pub fn {m}(self, before: ::adastra::EventRef) -> Self {{");
        let _ = writeln!(o, "        Self {{ def: self.def.{m}(before) }}");
        let _ = writeln!(o, "    }}");
        let _ = writeln!(o);
    }
    let _ =
        writeln!(
            o,
            "    pub fn policy(self, path: impl Into<::adastra::Pattern>, policy: ::adastra::ChangePolicy) -> Self {{"
        );
    let _ = writeln!(o, "        Self {{ def: self.def.policy(path, policy) }}");
    let _ = writeln!(o, "    }}");
    let _ = writeln!(o);
    let _ = writeln!(o, "    pub fn sensitive(self, path: impl Into<::adastra::Pattern>) -> Self {{");
    let _ = writeln!(o, "        Self {{ def: self.def.sensitive(path) }}");
    let _ = writeln!(o, "    }}");
    let _ = writeln!(o);
    let _ = writeln!(o, "    /// Adds the node to the graph as a root and returns references to its outputs.");
    let _ = writeln!(o, "    pub fn add(self, graph: &mut ::adastra::Graph) -> {name}Ref {{");
    let _ = writeln!(o, "        let refs = <{name}Ref as ::adastra::Refs>::of(self.def.id.clone());");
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

struct Emitter<'a> {
    nested: Vec<Record<'a>>,
    out: String,
}

impl<'a> Emitter<'a> {
    fn drain_nested(&mut self) -> Result<(), SchemaError> {
        while let Some(r) = self.nested.pop() {
            let refs = format!("{}Ref", r.name);
            self.record(&r.name, &refs, r.maskoid, r.input, false)?;
        }
        return Ok(());
    }

    fn members(&mut self, maskoid: &'a Maskoid, name: &str, input: bool) -> Result<Vec<Member>, SchemaError> {
        let mut members: Vec<Member> = Vec::new();
        for f in fields(maskoid, name)? {
            let hint = format!("{name}{}", camel(f.name));
            let mut docs = Vec::new();
            if let Some(d) = f.description {
                docs.extend(d.lines().map(|l| l.replace("```", "` ` `")));
                docs.push(String::new());
            }
            docs.push(format!("Shape: {}.", shape(f.maskoid)));
            let mut flags = Vec::new();
            if f.optional {
                flags.push("optional");
            }
            if f.computed {
                flags.push("computed if omitted");
            }
            if f.sensitive {
                flags.push("sensitive");
            }
            if f.write_only {
                flags.push("write-only");
            }
            if !flags.is_empty() {
                docs.push(format!("Flags: {}.", flags.join(", ")));
            }
            if f.deprecated {
                docs.push("Deprecated.".to_string());
            }
            members.push(Member {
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
        return Ok(members);
    }

    fn record(
        &mut self,
        name: &str,
        refs: &str,
        maskoid: &'a Maskoid,
        input: bool,
        expiring: bool,
    ) -> Result<(), SchemaError> {
        let members = self.members(maskoid, name, input)?;
        let o = &mut self.out;
        if let Maskoid::Record(r) = unwrap_option(maskoid) && let Some(d) = &r.description {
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
            let member = ident(&m.key, &[]);
            if member != m.key {
                let _ = writeln!(o, "    #[serde(rename = {:?})]", m.key);
            }
            let _ = writeln!(o, "    pub {member}: {},", m.ty);
        }
        let _ = writeln!(o, "}}");
        let _ = writeln!(o);
        let _ = writeln!(o, "impl From<{name}> for ::adastra::Field<{name}> {{");
        let _ = writeln!(o, "    fn from(v: {name}) -> Self {{");
        let _ = writeln!(o, "        ::adastra::Field::lit(v)");
        let _ = writeln!(o, "    }}");
        let _ = writeln!(o, "}}");
        let _ = writeln!(o);
        let _ = writeln!(o, "impl From<{name}> for ::adastra::Field<Option<{name}>> {{");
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
            let _ = writeln!(o, "/// The required fields of a [`{name}`].");
            let _ = writeln!(o, "pub struct Build{name} {{");
            for m in members.iter().filter(|m| !m.optional) {
                let _ = writeln!(o, "    pub {}: ::adastra::Field<{}>,", ident(&m.key, &[]), m.ty);
            }
            let _ = writeln!(o, "}}");
            let _ = writeln!(o);
            let _ = writeln!(o, "impl Build{name} {{");
            let _ = writeln!(o, "    pub fn build(self) -> {name}Input {{");
            let _ = writeln!(o, "        {name}Input {{");
            let _ = writeln!(o, "            record: ::adastra::Field::<{name}>::record()");
            for m in members.iter().filter(|m| !m.optional) {
                let _ = writeln!(o, "                .field({:?}, self.{})", m.key, ident(&m.key, &[]));
            }
            let _ = writeln!(o, "                ,");
            let _ = writeln!(o, "        }}");
            let _ = writeln!(o, "    }}");
            let _ = writeln!(o, "}}");
            let _ = writeln!(o);
            let _ = writeln!(o, "/// A [`{name}`] being configured; `.into()` gives the field value.");
            let _ = writeln!(o, "pub struct {name}Input {{");
            let _ = writeln!(o, "    record: ::adastra::Record<{name}>,");
            let _ = writeln!(o, "}}");
            let _ = writeln!(o);
            let _ = writeln!(o, "impl {name}Input {{");
            for m in members.iter().filter(|m| m.optional) {
                for line in &m.docs {
                    let _ = writeln!(o, "    /// {line}");
                }
                let _ =
                    writeln!(
                        o,
                        "    pub fn {}(self, value: impl Into<::adastra::Field<{}>>) -> Self {{",
                        ident(&format!("set_{}", m.key), &[]),
                        m.ty
                    );
                let _ = writeln!(o, "        let value: ::adastra::Field<{}> = value.into();", m.ty);
                let _ = writeln!(o, "        Self {{ record: self.record.field({:?}, value) }}", m.key);
                let _ = writeln!(o, "    }}");
            }
            let _ = writeln!(o, "}}");
            let _ = writeln!(o);
            let _ = writeln!(o, "impl From<{name}Input> for ::adastra::Field<{name}> {{");
            let _ = writeln!(o, "    fn from(i: {name}Input) -> Self {{");
            let _ = writeln!(o, "        i.record.finish()");
            let _ = writeln!(o, "    }}");
            let _ = writeln!(o, "}}");
            let _ = writeln!(o);
            let _ = writeln!(o, "impl From<{name}Input> for ::adastra::Field<Option<{name}>> {{");
            let _ = writeln!(o, "    fn from(i: {name}Input) -> Self {{");
            let _ = writeln!(o, "        i.record.finish().into()");
            let _ = writeln!(o, "    }}");
            let _ = writeln!(o, "}}");
        } else {
            let _ = writeln!(o, "/// Typed references to a [`{name}`].");
            let _ = writeln!(o, "#[derive(Clone, Debug, PartialEq, Eq)]");
            let _ = writeln!(o, "pub struct {refs} {{");
            let _ = writeln!(o, "    base: ::adastra::RefBase,");
            let _ = writeln!(o, "}}");
            let _ = writeln!(o);
            let _ = writeln!(o, "impl ::adastra::Refs for {refs} {{");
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
            let _ = writeln!(o, "    type Ref = {refs};");
            let _ = writeln!(o, "    type OptionRef = {refs};");
            let _ = writeln!(o);
            let _ = writeln!(o, "    fn reference(base: ::adastra::RefBase) -> {refs} {{");
            let _ = writeln!(o, "        {refs} {{ base }}");
            let _ = writeln!(o, "    }}");
            let _ = writeln!(o);
            let _ = writeln!(o, "    fn option_reference(base: ::adastra::RefBase) -> {refs} {{");
            let _ = writeln!(o, "        {refs} {{ base }}");
            let _ = writeln!(o, "    }}");
            let _ = writeln!(o, "}}");
            let _ = writeln!(o);
            let _ = writeln!(o, "impl From<{refs}> for ::adastra::Field<{name}> {{");
            let _ = writeln!(o, "    fn from(r: {refs}) -> Self {{");
            let _ = writeln!(o, "        r.base.to_field()");
            let _ = writeln!(o, "    }}");
            let _ = writeln!(o, "}}");
            if !members.is_empty() {
                let _ = writeln!(o);
                let _ = writeln!(o, "impl {refs} {{");
                for (i, m) in members.iter().enumerate() {
                    if i > 0 {
                        let _ = writeln!(o);
                    }
                    for line in &m.docs {
                        let _ = writeln!(o, "    /// {line}");
                    }
                    let _ = writeln!(o, "    pub fn {}(&self) -> {} {{", ident(&m.key, &[]), m.ref_ty);
                    let _ = writeln!(o, "        self.base.field::<{}>({:?})", m.ty, m.key);
                    let _ = writeln!(o, "    }}");
                }
                let _ = writeln!(o, "}}");
            }
        }
        let _ = writeln!(o);
        return Ok(());
    }

    fn ref_type(&mut self, maskoid: &'a Maskoid, hint: &str, optional: bool) -> Result<String, SchemaError> {
        return Ok(match maskoid {
            Maskoid::Option(e) => self.ref_type(&e.element, hint, true)?,
            Maskoid::List(e) | Maskoid::Set(e) => {
                format!("::adastra::ListRef<{}>", self.rust_type(&e.element, hint, false)?)
            },
            Maskoid::StringMap(e) => format!("::adastra::MapRef<{}>", self.rust_type(&e.element, hint, false)?),
            Maskoid::Record(_) => format!("{}Ref", self.rust_type(maskoid, hint, false)?),
            _ if optional => format!("::adastra::Field<Option<{}>>", self.rust_type(maskoid, hint, false)?),
            _ => format!("::adastra::Field<{}>", self.rust_type(maskoid, hint, false)?),
        });
    }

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
                let name = hint.to_string();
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
}

pub fn generate_all(descs: &[ResourceDescription]) -> Result<String, SchemaError> {
    let Some(first) = descs.first() else {
        return Err(SchemaError("no resource types to generate".to_string()));
    };
    let name = &first.provider_name;
    if let Some(d) = descs.iter().find(|d| d.provider_name != *name) {
        return Err(
            SchemaError(
                format!(
                    "{} is from provider {} but {} from {name}",
                    d.resource_type,
                    d.provider_name,
                    first.resource_type
                ),
            ),
        );
    }
    let mut o = String::new();
    let _ = writeln!(o, "// Generated by exterra-adastra for provider `{name}`. Do not edit.");
    let _ = writeln!(o);
    let mut shared = None;
    let provider_json = |d: &ResourceDescription| serde_json::to_value(&d.provider).expect("a shape serializes");
    if descs.iter().all(|d| provider_json(d) == provider_json(first)) {
        let provider = format!("{}Provider", camel(name));
        let mut e = Emitter {
            out: String::new(),
            nested: Vec::new(),
        };
        e.record(&provider, "", &first.provider, true, false)?;
        e.drain_nested()?;
        o.push_str(&e.out);
        shared = Some(provider);
    }
    for d in descs {
        o.push_str(&emit(d, shared.as_deref())?);
        let _ = writeln!(o);
    }
    let _ = writeln!(o, "/// Each resource type with the hash of the description it was generated from.");
    let _ = writeln!(o, "const SCHEMAS: &[(&str, &str)] = &[");
    for d in descs {
        let _ = writeln!(o, "    ({:?}, {:?}),", d.resource_type, d.hash());
    }
    let _ = writeln!(o, "];");
    let _ = writeln!(o);
    let _ = writeln!(o, "/// Registers every type above, run by the provider `binary`, as `exterra:{name}:<type>`.");
    let _ = writeln!(o, "/// Fails if its schemas differ from the ones the code was generated from.");
    let _ = writeln!(o, "pub async fn register(");
    let _ = writeln!(o, "    host: &::std::sync::Arc<::exterra_adastra::Host>,");
    let _ = writeln!(o, "    registry: &mut ::adastra::Registry,");
    let _ = writeln!(o, "    binary: &::std::path::Path,");
    let _ = writeln!(o, ") -> Result<Vec<::adastra::TypeId>, ::exterra_adastra::Error> {{");
    let _ = writeln!(o, "    host.register_generated(registry, binary, {name:?}, SCHEMAS).await");
    let _ = writeln!(o, "}}");
    return Ok(o);
}

pub(crate) fn ident(name: &str, reserved: &[&str]) -> String {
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

struct Member {
    docs: Vec<String>,
    key: String,
    optional: bool,
    ref_ty: String,
    sensitive: bool,
    ty: String,
}

struct Record<'a> {
    input: bool,
    maskoid: &'a Maskoid,
    name: String,
}
