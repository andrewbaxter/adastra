use {
    crate::record::{
        Flag,
        Member,
        Parts,
        self,
    },
    proc_macro2::TokenStream,
    quote::{
        format_ident,
        quote,
    },
    std::collections::BTreeMap,
    syn::{
        Attribute,
        Block,
        Expr,
        FieldsNamed,
        Ident,
        LitStr,
        Pat,
        Token,
        Visibility,
        parse::{
            Parse,
            ParseStream,
        },
        punctuated::Punctuated,
    },
};

pub(crate) fn expand(input: Input) -> syn::Result<TokenStream> {
    let name = &input.name;
    let vis = &input.vis;
    let registration = &format_ident!("{}Registration", name);
    let expander = input.methods.contains_key("expand");
    let required: &[&str] = if expander {
        &["expand"]
    } else if input.stateless {
        if let Some((_, m)) = input.methods.iter().find(|(m, _)| *m != "create") {
            return Err(syn::Error::new_spanned(&m.name, "a `#[stateless]` resource only has `fn create`"));
        }
        &["create"]
    } else {
        &["create", "delete", "fetch", "import", "refresh", "update"]
    };
    if input.stateless {
        if expander {
            return Err(syn::Error::new_spanned(registration, "an expander cannot be `#[stateless]`"));
        }
        for s in ["delete_params", "state"] {
            if let Some((ident, _)) = input.sections.get(s) {
                return Err(
                    syn::Error::new_spanned(ident, "a `#[stateless]` resource has no state or delete parameters"),
                );
            }
        }
    }
    for m in required {
        if !input.methods.contains_key(*m) {
            return Err(syn::Error::new_spanned(registration, format!("missing `fn {m}`")));
        }
    }
    if expander {
        if let Some((m, _)) = input.methods.iter().find(|(m, _)| *m != "expand") {
            return Err(syn::Error::new_spanned(&input.methods[m].name, "an expander only has `fn expand`"));
        }
        for s in ["delete_params", "state"] {
            if let Some((ident, _)) = input.sections.get(s) {
                return Err(syn::Error::new_spanned(ident, "an expander has no state or delete parameters"));
            }
        }
    }
    let section = |s: &str| -> syn::Result<&Section> {
        return input
            .sections
            .get(s)
            .map(|(_, sec)| sec)
            .ok_or_else(|| syn::Error::new_spanned(registration, format!("missing `{s} {{ .. }}`")));
    };
    let inputs_sec = section("inputs")?;
    let outputs_sec = section("outputs")?;
    let inputs = if expander {
        record::members(&inputs_sec.fields, &[Flag::Sensitive], "expander inputs")?
    } else {
        let mut inputs =
            record::members(
                &inputs_sec.fields,
                &[Flag::Ephemeral, Flag::Inert, Flag::Replace, Flag::Sensitive, Flag::Update],
                "inputs",
            )?;
        for m in &mut inputs {
            let policies =
                m.flags.iter().filter(|f| matches!(f, Flag::Inert | Flag::Replace | Flag::Update)).count();
            if policies > 1 || (policies == 0 && !input.stateless) {
                return Err(
                    syn::Error::new_spanned(
                        &m.ident,
                        "every input needs exactly one of `#[inert]`, `#[replace]` or `#[update]`",
                    ),
                );
            }
            if policies == 0 {
                m.flags.push(Flag::Update);
            }
        }
        inputs
    };
    let outputs = record::members(&outputs_sec.fields, &[Flag::Ephemeral, Flag::Sensitive], "outputs")?;
    let delete_params = match input.sections.get("delete_params") {
        Some((_, sec)) => Some((sec, record::members(&sec.fields, &[Flag::Sensitive], "delete parameters")?)),
        None => None,
    };
    let required_inputs: Vec<&Member> = inputs.iter().filter(|m| !record::is_option(&m.ty)).collect();
    let required_params: Vec<&Member> =
        delete_params.iter().flat_map(|(_, ms)| ms.iter()).filter(|m| !record::is_option(&m.ty)).collect();
    for m in required_inputs.iter().chain(&required_params) {
        if m.ident == "id" || m.ident == "descriptor" {
            return Err(
                syn::Error::new_spanned(
                    &m.ident,
                    "`id` and `descriptor` are reserved for the node; make it optional or rename it",
                ),
            );
        }
    }
    for m in &required_params {
        if required_inputs.iter().any(|i| i.ident == m.ident) {
            return Err(
                syn::Error::new_spanned(
                    &m.ident,
                    "a required delete parameter cannot share a name with a required input",
                ),
            );
        }
    }
    let inputs_ty = format_ident!("{}Inputs", name);
    let outputs_ty = format_ident!("{}Outputs", name);
    let output_fields = format_ident!("{}OutputFields", name);
    let refs_ty = format_ident!("{}Ref", name);
    let build_ty = format_ident!("Build{}", name);
    let handle_ty = format_ident!("{}", name);
    let state_name = format_ident!("{}State", name);
    let delete_name = format_ident!("{}DeleteParams", name);
    let mut public = TokenStream::new();
    let mut local = TokenStream::new();
    match input.sections.get("registration") {
        Some((_, sec)) => {
            let (attrs, fields) = (&sec.attrs, &sec.fields);
            public.extend(quote!(#(#attrs) * #vis struct #registration #fields));
        },
        None => public.extend(quote!(#vis struct #registration;)),
    }
    local.extend(record::emit(&inputs_sec.attrs, vis, &inputs_ty, &inputs, &Parts {
        builder: None,
        clone: true,
        refs: None,
        shape: true,
    }));
    public.extend(record::emit(&outputs_sec.attrs, vis, &outputs_ty, &outputs, &Parts {
        builder: None,
        clone: true,
        refs: Some(refs_ty.clone()),
        shape: true,
    }));
    {
        let defs = outputs.iter().map(|m| {
            let (i, t) = (&m.ident, &m.ty);
            return quote!(#vis #i: :: adastra:: Field < #t >,);
        });
        let sets = outputs.iter().map(|m| {
            let (key, i) = (m.key(), &m.ident);
            return quote!(.field(#key, f.#i));
        });
        local.extend(quote!{
            #vis struct #output_fields {
                #(#defs) *
            }
            impl:: core:: convert:: From < #output_fields > for:: adastra:: Field < #outputs_ty > {
                fn from(f: #output_fields) -> :: adastra:: Field < #outputs_ty > {
                    return:: adastra:: Field:: record() #(#sets) *.finish();
                }
            }
        });
    }
    let mut state_ty = quote!(::adastra::Empty);
    let mut delete_ty = quote!(::adastra::Empty);
    if let Some((_, sec)) = input.sections.get("state") {
        let members = record::members(&sec.fields, &[], "state")?;
        local.extend(record::emit(&sec.attrs, vis, &state_name, &members, &Parts {
            builder: None,
            clone: true,
            refs: None,
            shape: false,
        }));
        state_ty = quote!(#state_name);
    }
    let mut setters = Vec::new();
    for m in inputs.iter().filter(|m| record::is_option(&m.ty)) {
        let (key, t) = (m.key(), &m.ty);
        let setter = format_ident!("set_{}", m.ident);
        setters.push(quote!{
            #vis fn #setter(self, value: impl:: core:: convert:: Into <:: adastra:: Field < #t >>) -> #handle_ty {
                return #handle_ty {
                    def: self.def.input::< #t >(#key, value)
                };
            }
        });
    }
    let mark = |m: &Member| {
        if m.flags.contains(&Flag::Sensitive) {
            return quote!(.sensitive());
        }
        return quote!();
    };
    if let Some((sec, members)) = &delete_params {
        for m in members.iter().filter(|m| record::is_option(&m.ty)) {
            let (key, t, mark) = (m.key(), &m.ty, mark(m));
            let setter = format_ident!("delete_set_{}", m.ident);
            setters.push(quote!{
                #vis fn #setter(self, value: impl:: core:: convert:: Into <:: adastra:: Field < #t >>) -> #handle_ty {
                    let value: :: adastra:: Field < #t > = value.into();
                    return #handle_ty {
                        def: self.def.delete_param::< #t >(#key, value #mark)
                    };
                }
            });
        }
        local.extend(record::emit(&sec.attrs, vis, &delete_name, members, &Parts {
            builder: None,
            clone: false,
            refs: None,
            shape: false,
        }));
        delete_ty = quote!(#delete_name);
    }
    let build_defs = required_inputs.iter().chain(&required_params).map(|m| {
        let (i, t) = (&m.ident, &m.ty);
        return quote!(#vis #i: :: adastra:: Field < #t >,);
    });
    let input_sets = required_inputs.iter().map(|m| {
        let (key, i, t) = (m.key(), &m.ident, &m.ty);
        return quote!(.input::< #t >(#key, self.#i));
    });
    let param_sets = required_params.iter().map(|m| {
        let (key, i, t, mark) = (m.key(), &m.ident, &m.ty, mark(m));
        return quote!(.delete_param::< #t >(#key, self.#i #mark));
    });
    let type_id = &input.type_id;
    public.extend(quote!{
        #vis struct #build_ty {
            #vis id: :: adastra:: NodeId,
            #vis descriptor: :: std:: string:: String,
            #(#build_defs) *
        }
        impl #build_ty {
            #vis fn build(self) -> #handle_ty {
                return #handle_ty {
                    def: :: adastra:: NodeDef:: new::<:: adastra:: Json >(
                        self.id,
                        self.descriptor,
                        :: adastra:: TypeId:: new(#type_id),
                        ::adastra::Expr::default()
                    ) #(#input_sets) * #(#param_sets) *,
                };
            }
        }
        #[derive(::core::clone::Clone, ::core::fmt::Debug)] #vis struct #handle_ty {
            def: :: adastra:: NodeDef,
        }
        impl #handle_ty {
            #(#setters) * #vis fn after(self, before: :: adastra:: EventRef) -> #handle_ty {
                return #handle_ty {
                    def: self.def.after(before)
                };
            }
            #vis fn delete_after(self, before: :: adastra:: EventRef) -> #handle_ty {
                return #handle_ty {
                    def: self.def.delete_after(before)
                };
            }
            #vis fn expire_after(self, lifetime: :: std:: time:: Duration) -> #handle_ty {
                return #handle_ty {
                    def: self.def.expire_after(lifetime)
                };
            }
            #vis fn previous_delete_after(self, before: :: adastra:: EventRef) -> #handle_ty {
                return #handle_ty {
                    def: self.def.previous_delete_after(before)
                };
            }
            #vis fn policy(
                self,
                path: impl:: core:: convert:: Into <:: adastra:: Pattern >,
                policy: :: adastra:: ChangePolicy
            ) -> #handle_ty {
                return #handle_ty {
                    def: self.def.policy(path, policy)
                };
            }
            #vis fn sensitive(self, path: impl:: core:: convert:: Into <:: adastra:: Pattern >) -> #handle_ty {
                return #handle_ty {
                    def: self.def.sensitive(path)
                };
            }
            #vis fn provider_config < T >(
                self,
                config: impl:: core:: convert:: Into <:: adastra:: Field < T >>
            ) -> #handle_ty {
                return #handle_ty {
                    def: self.def.provider_config(config)
                };
            }
            #vis fn add(self, graph: & mut:: adastra:: Graph) -> #refs_ty {
                let refs = < #refs_ty as:: adastra:: Refs >:: of(self.def.id.clone());
                graph.add_root(self.def);
                return refs;
            }
        }
        impl:: core:: convert:: From < #handle_ty > for:: adastra:: NodeDef {
            fn from(node: #handle_ty) -> :: adastra:: NodeDef {
                return node.def;
            }
        }
    });
    let schema = quote!{
        fn schema(&self) -> :: adastra:: Schema {
            let mut schema = ::adastra::Schema::new();
            < #inputs_ty as:: adastra:: Shape >:: input_schema(&::adastra::Pattern::root(), &mut schema);
            < #outputs_ty as:: adastra:: Shape >:: output_schema(&::adastra::Pattern::root(), &mut schema);
            return schema;
        }
    };
    let ctx = quote!(&::adastra::OpContext);
    let instance = quote!(&:: adastra:: TypedInstance < Self >);
    if expander {
        let m = &input.methods["expand"];
        let (p0, p1, block) = (&m.params[0], &m.params[1], &m.block);
        local.extend(quote!{
            impl:: adastra:: Expand for #registration {
                const TYPE_ID: &'static str = #type_id;
                type Inputs = #inputs_ty;
                type Outputs = #outputs_ty;
                async fn expand(
                    &self,
                    #p0: #ctx,
                    #p1: #inputs_ty
                ) -> :: core:: result:: Result <(::adastra::Graph, :: adastra:: Field < #outputs_ty >),
                :: adastra:: OpError > #block #schema
            }
        });
    } else {
        let mut impls = Vec::new();
        for (key, m) in &input.methods {
            let (p0, p1, p2) = (&m.params[0], &m.params[1], m.params.get(2));
            let block = &m.block;
            let (params, ret) = match key.as_str() {
                "create" => (quote!(#p0: #ctx, #p1: &#inputs_ty), quote!(:: adastra:: TypedCreated < Self >)),
                "update" => (
                    quote!(#p0: #ctx, #p1: #instance, #p2: &#inputs_ty),
                    quote!(:: adastra:: TypedCreated < Self >),
                ),
                "delete" => (quote!(#p0: #ctx, #p1: #instance, #p2: &#delete_ty), quote!(())),
                "fetch" => (quote!(#p0: #ctx, #p1: #instance), quote!(#outputs_ty)),
                "refresh" => (
                    quote!(#p0: #ctx, #p1: #instance),
                    quote!(:: core:: option:: Option <:: adastra:: TypedObserved < Self >>),
                ),
                "import" => (quote!(#p0: #ctx, #p1: &:: adastra:: Json), quote!(:: adastra:: TypedObserved < Self >)),
                _ => unreachable!(),
            };
            let method = &m.name;
            impls.push(quote!{
                async fn #method(&self, #params) -> :: core:: result:: Result <#ret,
                :: adastra:: OpError > #block
            });
        }
        if input.stateless {
            let unreached = quote!({
                unreachable!("stateless resources are handled by the typed adapter")
            });
            impls.push(quote!{
                async fn update(
                    &self,
                    _ctx: #ctx,
                    _instance: #instance,
                    _inputs: &#inputs_ty
                ) -> :: core:: result:: Result <:: adastra:: TypedCreated < Self >,
                :: adastra:: OpError > #unreached async fn delete(
                    &self,
                    _ctx: #ctx,
                    _instance: #instance,
                    _params: &:: adastra:: Empty
                ) -> :: core:: result:: Result <(),
                :: adastra:: OpError > #unreached async fn fetch(
                    &self,
                    _ctx: #ctx,
                    _instance: #instance
                ) -> :: core:: result:: Result < #outputs_ty,
                :: adastra:: OpError > #unreached async fn refresh(
                    &self,
                    _ctx: #ctx,
                    _instance: #instance
                ) -> :: core:: result:: Result <:: core:: option:: Option <:: adastra:: TypedObserved < Self >>,
                :: adastra:: OpError > #unreached async fn import(
                    &self,
                    _ctx: #ctx,
                    _id: &:: adastra:: Json
                ) -> :: core:: result:: Result <:: adastra:: TypedObserved < Self >,
                :: adastra:: OpError > #unreached
            });
        }
        let stateless = input.stateless;
        local.extend(quote!{
            impl:: adastra:: Resource for #registration {
                const STATELESS: bool = #stateless;
                const TYPE_ID: &'static str = #type_id;
                type DeleteParams = #delete_ty;
                type Inputs = #inputs_ty;
                type Outputs = #outputs_ty;
                type ProviderState = #state_ty;
                #(#impls) * #schema
            }
        });
    }
    public.extend(quote!{
        const _:() = {
            #local
        };
    });
    return Ok(public);
}

pub(crate) struct Input {
    methods: BTreeMap<String, Method>,
    name: Ident,
    sections: BTreeMap<String, (Ident, Section)>,
    stateless: bool,
    type_id: LitStr,
    vis: Visibility,
}

impl Parse for Input {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut type_id = None;
        let mut stateless = false;
        for a in input.call(Attribute::parse_outer)? {
            if a.path().is_ident("stateless") {
                a.meta.require_path_only()?;
                stateless = true;
                continue;
            }
            if !a.path().is_ident("type_id") {
                return Err(
                    syn::Error::new_spanned(
                        &a,
                        "only `#[type_id = \"...\"]` and `#[stateless]` go on the resource name",
                    ),
                );
            }
            let syn::Meta::NameValue(nv) = &a.meta else {
                return Err(syn::Error::new_spanned(&a, "expected `#[type_id = \"...\"]`"));
            };
            let Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(s), .. }) = &nv.value else {
                return Err(syn::Error::new_spanned(&nv.value, "the type id must be a string literal"));
            };
            type_id = Some(s.clone());
        }
        let vis: Visibility = input.parse()?;
        let name: Ident = input.parse()?;
        input.parse::<Token![;]>()?;
        let Some(type_id) = type_id else {
            return Err(syn::Error::new_spanned(&name, "missing `#[type_id = \"...\"]`"));
        };
        let mut sections = BTreeMap::new();
        let mut methods = BTreeMap::new();
        while !input.is_empty() {
            let attrs = input.call(Attribute::parse_outer)?;
            if input.peek(Token![async]) || input.peek(Token![fn]) {
                const METHODS: &[(&str, usize)] =
                    &[
                        ("create", 2),
                        ("delete", 3),
                        ("expand", 2),
                        ("fetch", 2),
                        ("import", 2),
                        ("refresh", 2),
                        ("update", 3),
                    ];
                if !attrs.is_empty() {
                    return Err(syn::Error::new_spanned(&attrs[0], "methods take no attributes"));
                }
                if input.peek(Token![fn]) {
                    return Err(input.error("methods are always async; write `async fn`"));
                }
                input.parse::<Token![async]>()?;
                input.parse::<Token![fn]>()?;
                let name: Ident = input.parse()?;
                let Some((_, arity)) = METHODS.iter().find(|(m, _)| name == m) else {
                    return Err(
                        syn::Error::new_spanned(
                            &name,
                            format!(
                                "unknown method; expected one of {}",
                                METHODS.iter().map(|(m, _)| *m).collect::<Vec<_>>().join(", ")
                            ),
                        ),
                    );
                };
                let content;
                syn::parenthesized!(content in input);
                let params: Punctuated<Pat, Token![,]> = content.parse_terminated(Pat::parse_single, Token![,])?;
                if params.len() != *arity {
                    return Err(syn::Error::new_spanned(&name, format!("`{name}` takes {arity} parameters")));
                }
                let block: Block = input.parse()?;
                if methods.contains_key(&name.to_string()) {
                    return Err(syn::Error::new_spanned(&name, "defined twice"));
                }
                methods.insert(name.to_string(), Method {
                    block: block,
                    name: name,
                    params: params.into_iter().collect(),
                });
            } else {
                let name: Ident = input.parse()?;
                if !["delete_params", "inputs", "outputs", "registration", "state"].iter().any(|s| name == s) {
                    return Err(
                        syn::Error::new_spanned(
                            &name,
                            "expected a section (`registration`, `inputs`, `outputs`, `state`, `delete_params`) or `fn`",
                        ),
                    );
                }
                if sections.contains_key(&name.to_string()) {
                    return Err(syn::Error::new_spanned(&name, "defined twice"));
                }
                let fields: FieldsNamed = input.parse()?;
                sections.insert(name.to_string(), (name, Section {
                    attrs: attrs,
                    fields: fields,
                }));
            }
        }
        return Ok(Input {
            name: name,
            vis: vis,
            methods: methods,
            sections: sections,
            stateless: stateless,
            type_id: type_id,
        });
    }
}

struct Method {
    block: Block,
    name: Ident,
    params: Vec<Pat>,
}

struct Section {
    attrs: Vec<Attribute>,
    fields: FieldsNamed,
}
