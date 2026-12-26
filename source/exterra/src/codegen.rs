use {
    crate::schema::{
        Fields,
        Maskoid,
        ResourceDescription,
        SchemaError,
        fields,
        kind,
        unwrap_option,
    },
    proc_macro2::TokenStream,
    quote::{
        format_ident,
        quote,
    },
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

pub struct Described<'a> {
    pub desc: ResourceDescription,
    pub fields: Fields<'a>,
}

fn docs(lines: &[String]) -> TokenStream {
    let lines: Vec<String> = lines.iter().map(|l| if l.is_empty() {
        String::new()
    } else {
        format!(" {l}")
    }).collect();
    return quote!(#(#[doc = #lines]) *);
}

pub(crate) fn emit(
    desc: &ResourceDescription,
    shared_provider: Option<&str>,
) -> Result<Vec<TokenStream>, SchemaError> {
    let desc = &desc.for_adastra();
    let type_id = desc.type_id().to_string();
    let base = camel(&desc.resource_type);
    let name = format_ident!("{base}");
    let provider_name =
        format_ident!("{}", shared_provider.map(str::to_string).unwrap_or_else(|| format!("{base}Provider")));
    let outputs_name = format!("{base}Outputs");
    let build_name = format_ident!("Build{base}");
    let ref_name = format_ident!("{base}Ref");
    let state = desc.applied_state();
    let mut e = Emitter {
        out: Vec::new(),
        nested: Vec::new(),
    };
    if shared_provider.is_none() {
        e.record(&provider_name.to_string(), "", &desc.provider, true)?;
        e.drain_nested()?;
    }
    let params = e.members(&desc.params, &format!("{base}Inputs"), true)?;
    e.drain_nested()?;
    e.record(&outputs_name, &format!("{base}Ref"), &state, false)?;
    e.drain_nested()?;
    let reserved = ["id", "descriptor", "provider"];
    let required: Vec<&Member> = params.iter().filter(|m| !m.optional).collect();
    let required_docs: Vec<TokenStream> = required.iter().map(|m| docs(&m.docs)).collect();
    let required_fields: Vec<_> = required.iter().map(|m| format_ident!("{}", ident(&m.key, &reserved))).collect();
    let required_types: Vec<&TokenStream> = required.iter().map(|m| &m.ty).collect();
    let required_keys: Vec<&str> = required.iter().map(|m| m.key.as_str()).collect();
    let optional: Vec<&Member> = params.iter().filter(|m| m.optional).collect();
    let optional_docs: Vec<TokenStream> = optional.iter().map(|m| docs(&m.docs)).collect();
    let setters: Vec<_> =
        optional.iter().map(|m| format_ident!("{}", ident(&format!("set_{}", m.key), &[]))).collect();
    let optional_types: Vec<&TokenStream> = optional.iter().map(|m| &m.ty).collect();
    let optional_keys: Vec<&str> = optional.iter().map(|m| m.key.as_str()).collect();
    let build_doc = format!(" The required configuration of a `{}` node.", desc.resource_type);
    let node_doc = format!(" A `{}` node being configured; [`Self::add`] puts it in a graph.", desc.resource_type);
    let after = ["after", "delete_after", "previous_delete_after"].map(|m| format_ident!("{m}"));
    e.out.push(quote!{
        #[doc = #build_doc] pub struct #build_name {
            pub id: :: adastra:: NodeId,
            #[doc = " Human-readable, shown in logs."] pub descriptor: String,
            #[
                doc = " Provider configuration: credentials, region, ..."
            ] pub provider: :: adastra:: Field <#provider_name >,
            #(#required_docs pub #required_fields: :: adastra:: Field <#required_types >,) *
        }
        impl #build_name {
            pub fn build(self) -> #name {
                let def = :: adastra:: NodeDef:: new::<:: adastra:: Json >(
                    self.id,
                    self.descriptor,
                    :: adastra:: TypeId:: new(#type_id),
                    ::adastra::Expr::default(),
                ).provider_config::<#provider_name >(
                    self.provider
                ) #(.input::<#required_types >(#required_keys, self.#required_fields)) *;
                #name {
                    def
                }
            }
        }
        #[doc = #node_doc] #[derive(Clone, Debug)] pub struct #name {
            def: :: adastra:: NodeDef,
        }
        impl #name {
            pub const TYPE_ID: &'static str = #type_id;
            #(#optional_docs pub fn #setters(self, value: impl Into <:: adastra:: Field <#optional_types >>) -> Self {
                Self {
                    def: self.def.input::<#optional_types >(#optional_keys, value)
                }
            }) * #(pub fn #after(self, before: :: adastra:: EventRef) -> Self {
                Self {
                    def: self.def.#after(before)
                }
            }) * pub fn expire_after(self, lifetime: :: std:: time:: Duration) -> Self {
                Self { def: self.def.expire_after(lifetime) }
            }
            pub fn policy(self, path: impl Into<::adastra::Pattern>, policy: ::adastra::ChangePolicy) -> Self {
                Self { def: self.def.policy(path, policy) }
            }
            pub fn sensitive(self, path: impl Into<::adastra::Pattern>) -> Self {
                Self { def: self.def.sensitive(path) }
            }
            #[
                doc = " Adds the node to the graph as a root and returns references to its outputs."
            ] pub fn add(self, graph: & mut:: adastra:: Graph) -> #ref_name {
                let refs = <#ref_name as:: adastra:: Refs >:: of(self.def.id.clone());
                graph.add_root(self.def);
                refs
            }
        }
        impl From <#name > for:: adastra:: NodeDef {
            fn from(b: #name) -> :: adastra:: NodeDef {
                b.def
            }
        }
    });
    return Ok(e.out);
}

struct Emitter<'a> {
    nested: Vec<Record<'a>>,
    out: Vec<TokenStream>,
}

impl<'a> Emitter<'a> {
    fn drain_nested(&mut self) -> Result<(), SchemaError> {
        while let Some(r) = self.nested.pop() {
            let refs = format!("{}Ref", r.name);
            self.record(&r.name, &refs, r.maskoid, r.input)?;
        }
        return Ok(());
    }

    fn members(&mut self, maskoid: &'a Maskoid, name: &str, input: bool) -> Result<Vec<Member>, SchemaError> {
        let mut members: Vec<Member> = Vec::new();
        for f in fields(maskoid, name)? {
            fn shape(maskoid: &Maskoid) -> String {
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
                        format!(
                            "tuple ({})",
                            t.elements.iter().map(|e| shape(&e.maskoid)).collect::<Vec<_>>().join(", ")
                        )
                    },
                    Maskoid::Ref(r) => format!("reference to {}", r.name),
                    Maskoid::TaggedUnion(t) => {
                        format!("one of {}", t.variants.keys().map(String::as_str).collect::<Vec<_>>().join(", "))
                    },
                };
            }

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
                ty: {
                    let ty = self.rust_type(f.maskoid, &hint, input)?;
                    if (input && f.write_only) || (!input && f.ephemeral) {
                        quote!(:: adastra:: Ephemeral <#ty >)
                    } else {
                        ty
                    }
                },
                ref_ty: if input {
                    TokenStream::new()
                } else if f.ephemeral {
                    let ty = self.rust_type(f.maskoid, &hint, false)?;
                    quote!(:: adastra:: Field <:: adastra:: Ephemeral <#ty >>)
                } else {
                    match f.maskoid {
                        Maskoid::List(e) => {
                            let inner = self.rust_type(&e.element, &hint, false)?;
                            quote!(:: adastra:: ListRef <#inner >)
                        },
                        Maskoid::StringMap(e) => {
                            let inner = self.rust_type(&e.element, &hint, false)?;
                            quote!(:: adastra:: MapRef <#inner >)
                        },
                        Maskoid::Record(_) => {
                            let name = format_ident!("{}Ref", self.rust_type(f.maskoid, &hint, false)?.to_string());
                            quote!(#name)
                        },
                        _ => {
                            let inner = self.rust_type(f.maskoid, &hint, false)?;
                            quote!(:: adastra:: Field <#inner >)
                        },
                    }
                },
                docs: docs,
                optional: f.optional,
                sensitive: f.sensitive,
            });
        }
        return Ok(members);
    }

    fn record(&mut self, name: &str, refs: &str, maskoid: &'a Maskoid, input: bool) -> Result<(), SchemaError> {
        let members = self.members(maskoid, name, input)?;
        let name_str = name;
        let name = format_ident!("{name}");
        let mut record_docs = Vec::new();
        if let Maskoid::Record(r) = unwrap_option(maskoid) && let Some(d) = &r.description {
            record_docs.extend(d.lines().map(str::to_string));
        }
        let record_docs = docs(&record_docs);
        let member_docs: Vec<TokenStream> = members.iter().map(|m| docs(&m.docs)).collect();
        let member_idents: Vec<_> = members.iter().map(|m| format_ident!("{}", ident(&m.key, &[]))).collect();
        let renames: Vec<TokenStream> = members.iter().zip(&member_idents).map(|(m, i)| {
            if i != &m.key {
                let key = &m.key;
                return quote!(#[serde(rename = #key)]);
            }
            return TokenStream::new();
        }).collect();
        let types: Vec<&TokenStream> = members.iter().map(|m| &m.ty).collect();
        let keys: Vec<&str> = members.iter().map(|m| m.key.as_str()).collect();
        self.out.push(quote!{
            #record_docs #[derive(Clone, Debug, PartialEq, ::serde::Serialize, ::serde::Deserialize)] pub struct #name {
                #(#member_docs #renames pub #member_idents: #types,) *
            }
            impl From <#name > for:: adastra:: Field <#name > {
                fn from(v: #name) -> Self {
                    ::adastra::Field::lit(v)
                }
            }
            impl From <#name > for:: adastra:: Field < Option <#name >> {
                fn from(v: #name) -> Self {
                    ::adastra::Field::lit(v)
                }
            }
        });
        let shape_fn = if members.is_empty() {
            TokenStream::new()
        } else {
            let side = format_ident!("{}_schema", if input {
                "input"
            } else {
                "output"
            });
            let attrs: Vec<TokenStream> = members.iter().map(|m| {
                if input && m.sensitive {
                    return quote!(
                        schema.inputs.push((path.clone(), ::adastra::InputAttrs {
                            ephemeral: false,
                            policy: None,
                            sensitive: true,
                            unordered: false
                        }));
                    )
                }
                if !input && m.sensitive {
                    return quote!(
                        schema.outputs.push((path.clone(), ::adastra::OutputAttrs {
                            ephemeral: false,
                            sensitive: true
                        }));
                    )
                }
                return TokenStream::new();
            }).collect();
            quote!{
                fn #side(prefix: &:: adastra:: Pattern, schema: & mut:: adastra:: Schema) {
                    #(
                        let path = prefix.clone().key(#keys);
                        #attrs <#types as:: adastra:: Shape >::#side(&path, schema);
                    ) *
                }
            }
        };
        self.out.push(quote!{
            impl:: adastra:: Shape for #name {
                #shape_fn
            }
        });
        if input {
            let required: Vec<&Member> = members.iter().filter(|m| !m.optional).collect();
            let required_idents: Vec<_> =
                required.iter().map(|m| format_ident!("{}", ident(&m.key, &[]))).collect();
            let required_types: Vec<&TokenStream> = required.iter().map(|m| &m.ty).collect();
            let required_keys: Vec<&str> = required.iter().map(|m| m.key.as_str()).collect();
            let optional: Vec<&Member> = members.iter().filter(|m| m.optional).collect();
            let optional_docs: Vec<TokenStream> = optional.iter().map(|m| docs(&m.docs)).collect();
            let setters: Vec<_> =
                optional.iter().map(|m| format_ident!("{}", ident(&format!("set_{}", m.key), &[]))).collect();
            let optional_types: Vec<&TokenStream> = optional.iter().map(|m| &m.ty).collect();
            let optional_keys: Vec<&str> = optional.iter().map(|m| m.key.as_str()).collect();
            let build_name = format_ident!("Build{name_str}");
            let input_name = format_ident!("{name_str}Input");
            let build_doc = format!(" The required fields of a [`{name_str}`].");
            let input_doc = format!(" A [`{name_str}`] being configured; `.into()` gives the field value.");
            self.out.push(quote!{
                #[doc = #build_doc] pub struct #build_name {
                    #(pub #required_idents: :: adastra:: Field <#required_types >,) *
                }
                impl #build_name {
                    pub fn build(self) -> #input_name {
                        #input_name {
                            record: :: adastra:: Field::<#name >:: record(
                            ) #(.field(#required_keys, self.#required_idents)) *,
                        }
                    }
                }
                #[doc = #input_doc] pub struct #input_name {
                    record: :: adastra:: Record <#name >,
                }
                impl #input_name {
                    #(
                        #optional_docs pub fn #setters(
                            self,
                            value: impl Into <:: adastra:: Field <#optional_types >>
                        ) -> Self {
                            let value: :: adastra:: Field <#optional_types > = value.into();
                            Self {
                                record: self.record.field(#optional_keys, value)
                            }
                        }
                    ) *
                }
                impl From <#input_name > for:: adastra:: Field <#name > {
                    fn from(i: #input_name) -> Self {
                        i.record.finish()
                    }
                }
                impl From <#input_name > for:: adastra:: Field < Option <#name >> {
                    fn from(i: #input_name) -> Self {
                        i.record.finish().into()
                    }
                }
            });
        } else {
            let refs = format_ident!("{refs}");
            let refs_doc = format!(" Typed references to a [`{name_str}`].");
            let ref_types: Vec<&TokenStream> = members.iter().map(|m| &m.ref_ty).collect();
            let accessors = if members.is_empty() {
                TokenStream::new()
            } else {
                quote!{
                    impl #refs {
                        #(#member_docs pub fn #member_idents(&self) -> #ref_types {
                            self.base.field::<#types >(#keys)
                        }) *
                    }
                }
            };
            self.out.push(quote!{
                #[doc = #refs_doc] #[derive(Clone, Debug, PartialEq, Eq)] pub struct #refs {
                    base: :: adastra:: RefBase,
                }
                impl:: adastra:: Refs for #refs {
                    type Value = #name;
                    fn base(&self) -> &::adastra::RefBase {
                        &self.base
                    }
                    fn from_base(base: ::adastra::RefBase) -> Self {
                        Self { base }
                    }
                }
                impl:: adastra:: Referable for #name {
                    type Ref = #refs;
                    fn reference(base: :: adastra:: RefBase) -> #refs {
                        #refs {
                            base
                        }
                    }
                }
                impl From <#refs > for:: adastra:: Field <#name > {
                    fn from(r: #refs) -> Self {
                        r.base.to_field()
                    }
                }
                #accessors
            });
        }
        return Ok(());
    }

    fn rust_type(&mut self, maskoid: &'a Maskoid, hint: &str, input: bool) -> Result<TokenStream, SchemaError> {
        return Ok(match maskoid {
            Maskoid::Any(_) => quote!(::adastra::Json),
            Maskoid::Null(_) => quote!(()),
            Maskoid::String(_) | Maskoid::ConstString(_) => quote!(String),
            Maskoid::Int(_) => quote!(i64),
            Maskoid::Float(_) => quote!(f64),
            Maskoid::Bool(_) => quote!(bool),
            Maskoid::Option(e) => {
                let inner = self.rust_type(&e.element, hint, input)?;
                quote!(Option <#inner >)
            },
            Maskoid::List(e) => {
                let inner = self.rust_type(&e.element, hint, input)?;
                quote!(Vec <#inner >)
            },
            Maskoid::Set(e) => {
                let inner = self.rust_type(&e.element, hint, input)?;
                quote!(:: adastra:: Set <#inner >)
            },
            Maskoid::StringMap(e) => {
                let inner = self.rust_type(&e.element, hint, input)?;
                quote!(::std::collections::BTreeMap < String, #inner >)
            },
            Maskoid::Tuple(t) => {
                if t.elements.len() > 8 {
                    return Err(SchemaError(format!("{hint}: tuples of more than 8 elements are not supported")));
                }
                let mut elements = Vec::new();
                for (i, el) in t.elements.iter().enumerate() {
                    elements.push(self.rust_type(&el.maskoid, &format!("{hint}{i}"), input)?);
                }
                quote!((#(#elements,) *))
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
                let name = format_ident!("{name}");
                quote!(#name)
            },
            Maskoid::Ref(_) | Maskoid::TaggedUnion(_) => {
                return Err(SchemaError(format!("{hint}: {} shapes are not supported by codegen", kind(maskoid))));
            },
        });
    }
}

pub fn generate_all(descs: &[Described], provider: Fields) -> Result<String, SchemaError> {
    let hashes: Vec<String> = descs.iter().map(|d| d.desc.hash()).collect();
    let descs = &descs.iter().map(|d| -> Result<ResourceDescription, SchemaError> {
        fn trim(
            sides: &mut [(&mut Maskoid, bool)],
            params: Option<&Maskoid>,
            fields: Fields,
            what: &str,
        ) -> Result<(), SchemaError> {
            if let Some(include) = fields.include {
                #[derive(Default)]
                struct Keep<'a> {
                    children: std::collections::BTreeMap<&'a str, Keep<'a>>,
                    whole: bool,
                }

                fn record_fields(
                    maskoid: &Maskoid,
                ) -> Option<&std::collections::BTreeMap<String, schemask_core::v1::MaskoidField>> {
                    fn unwrap_element(maskoid: &Maskoid) -> &Maskoid {
                        return match maskoid {
                            Maskoid::Option(e) | Maskoid::List(e) | Maskoid::Set(e) | Maskoid::StringMap(e) => {
                                unwrap_element(&e.element)
                            },
                            other => other,
                        };
                    }

                    return match unwrap_element(maskoid) {
                        Maskoid::Record(r) => Some(&r.fields),
                        _ => None,
                    };
                }

                let mut keep = Keep::default();
                for p in include {
                    fn path_exists(maskoid: &Maskoid, path: &[&str]) -> bool {
                        let [first, rest @ ..] = path else {
                            return true;
                        };
                        return record_fields(maskoid)
                            .and_then(|f| f.get(*first))
                            .is_some_and(|f| path_exists(&f.maskoid, rest));
                    }

                    let path: Vec<&str> = p.split('.').collect();
                    if !sides.iter().any(|(m, _)| path_exists(m, &path)) {
                        return Err(SchemaError(format!("included field {what}{p} does not exist")));
                    }
                    let mut node = &mut keep;
                    for seg in path {
                        node = node.children.entry(seg).or_default();
                    }
                    node.whole = true;
                }
                for (m, input) in sides.iter_mut() {
                    fn retain(maskoid: &mut Maskoid, keep: &Keep, input: bool, params: Option<&Maskoid>) {
                        match maskoid {
                            Maskoid::Option(e) | Maskoid::List(e) | Maskoid::Set(e) | Maskoid::StringMap(e) => {
                                retain(&mut e.element, keep, input, params);
                            },
                            Maskoid::Record(r) => {
                                let params = params.and_then(record_fields);
                                let empty = Keep::default();
                                r.fields.retain(|name, f| {
                                    let child = keep.children.get(name.as_str());
                                    if child.is_some_and(|c| c.whole) {
                                        return true;
                                    }
                                    let counterpart = params.and_then(|p| p.get(name));
                                    let required = if input {
                                        !matches!(f.maskoid, Maskoid::Option(_))
                                    } else {
                                        counterpart.is_some_and(|p| !matches!(p.maskoid, Maskoid::Option(_)))
                                    };
                                    if child.is_none() && !required {
                                        return false;
                                    }
                                    retain(
                                        &mut f.maskoid,
                                        child.unwrap_or(&empty),
                                        input,
                                        counterpart.map(|p| &p.maskoid),
                                    );
                                    return true;
                                });
                            },
                            _ => { },
                        }
                    }

                    retain(m, &keep, *input, if *input {
                        None
                    } else {
                        params
                    });
                }
            }
            for p in fields.exclude {
                let what = format!("{what}{p}");
                let path: Vec<&str> = p.split('.').collect();
                let mut found = false;
                for (m, input) in sides.iter_mut() {
                    fn remove(
                        maskoid: &mut Maskoid,
                        path: &[&str],
                        input: bool,
                        what: &str,
                    ) -> Result<bool, SchemaError> {
                        match maskoid {
                            Maskoid::Option(e) | Maskoid::List(e) | Maskoid::Set(e) | Maskoid::StringMap(e) => {
                                return remove(&mut e.element, path, input, what);
                            },
                            Maskoid::Record(r) => {
                                let [first, rest @ ..] = path else {
                                    return Ok(false);
                                };
                                if rest.is_empty() {
                                    let Some(f) = r.fields.get(*first) else {
                                        return Ok(false);
                                    };
                                    if input && !matches!(f.maskoid, Maskoid::Option(_)) {
                                        return Err(
                                            SchemaError(
                                                format!(
                                                    "excluded field {what} is a required input; exclude its optional parent instead"
                                                ),
                                            ),
                                        );
                                    }
                                    r.fields.remove(*first);
                                    return Ok(true);
                                }
                                let Some(f) = r.fields.get_mut(*first) else {
                                    return Ok(false);
                                };
                                return remove(&mut f.maskoid, rest, input, what);
                            },
                            _ => return Ok(false),
                        }
                    }

                    found |= remove(m, &path, *input, &what)?;
                }
                if !found {
                    return Err(SchemaError(format!("excluded field {what} does not exist")));
                }
            }
            return Ok(());
        }

        let mut out = d.desc.clone();
        trim(&mut [(&mut out.provider, true)], None, provider, &format!("{} provider ", d.desc.resource_type))?;
        trim(
            &mut [(&mut out.params, true), (&mut out.state, false)],
            Some(&d.desc.params),
            d.fields,
            &format!("{}.", d.desc.resource_type),
        )?;
        return Ok(out);
    }).collect::<Result<Vec<_>, _>>()?;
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
    let mut out = Vec::new();
    let mut shared = None;
    let provider_json = |d: &ResourceDescription| serde_json::to_value(&d.provider).expect("a shape serializes");
    if descs.iter().all(|d| provider_json(d) == provider_json(first)) {
        let provider = format!("{}Provider", camel(name));
        let mut e = Emitter {
            out: Vec::new(),
            nested: Vec::new(),
        };
        let first = first.for_adastra();
        e.record(&provider, "", &first.provider, true)?;
        e.drain_nested()?;
        out.extend(e.out);
        shared = Some(provider);
    }
    for d in descs {
        out.extend(emit(d, shared.as_deref())?);
    }
    let types: Vec<&str> = descs.iter().map(|d| d.resource_type.as_str()).collect();
    let register_doc =
        format!(" Registers every type above, run by the provider `binary`, as `exterra:{name}:<type>`.");
    out.push(quote!{
        #[
            doc = " Each resource type with the hash of the description it was generated from."
        ] const SCHEMAS: &[(&str, &str)] = &[#((#types, #hashes),) *];
        #[
            doc = #register_doc
        ] #[
            doc = " Fails if its schemas differ from the ones the code was generated from."
        ] pub async fn register(
            host: &:: std:: sync:: Arc <:: exterra_adastra:: Host >,
            registry: & mut:: adastra:: Registry,
            binary: &:: std:: path:: Path,
        ) -> Result < Vec <:: adastra:: TypeId >,
        :: exterra_adastra:: Error > {
            host.register_generated(registry, binary, #name, SCHEMAS).await
        }
    });
    return Ok(format!("// Generated by exterra-adastra for provider `{name}`. Do not edit.\n\n{}", render_all(out)?));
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
    ref_ty: TokenStream,
    sensitive: bool,
    ty: TokenStream,
}

struct Record<'a> {
    input: bool,
    maskoid: &'a Maskoid,
    name: String,
}

pub(crate) fn render(tokens: TokenStream) -> Result<String, SchemaError> {
    return match syn::parse2::<syn::File>(tokens) {
        Ok(file) => Ok(prettyplease::unparse(&file)),
        Err(e) => Err(SchemaError(format!("generated code does not parse: {e}"))),
    };
}

pub(crate) fn render_all(chunks: Vec<TokenStream>) -> Result<String, SchemaError> {
    return render(chunks.into_iter().collect());
}
