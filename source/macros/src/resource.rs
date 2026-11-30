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
        ItemStruct,
        LitStr,
        Pat,
        Token,
        parse::{
            Parse,
            ParseStream,
        },
        punctuated::Punctuated,
    },
};

const METHODS: &[(&str, usize)] =
    &[
        ("create", 2),
        ("create_dry", 2),
        ("delete", 3),
        ("expand", 2),
        ("fetch", 2),
        ("import", 2),
        ("refresh", 2),
        ("update", 3),
        ("update_dry", 3),
    ];

pub(crate) fn expand(input: Input) -> syn::Result<TokenStream> {
    let name = &input.item.ident;
    let vis = &input.item.vis;
    let expander = input.methods.contains_key("expand");
    let required: &[&str] = if expander {
        &["expand"]
    } else {
        &["create", "delete", "update"]
    };
    for m in required {
        if !input.methods.contains_key(*m) {
            return Err(syn::Error::new_spanned(name, format!("missing `fn {m}`")));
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
        if let Some(p) = &input.default_policy {
            return Err(syn::Error::new_spanned(p, "an expander has no default policy"));
        }
    }
    let section = |s: &str| -> syn::Result<&Section> {
        return input
            .sections
            .get(s)
            .map(|(_, sec)| sec)
            .ok_or_else(|| syn::Error::new_spanned(name, format!("missing `{s} {{ .. }}`")));
    };
    let inputs_sec = section("inputs")?;
    let outputs_sec = section("outputs")?;
    let inputs =
        record::members(
            &inputs_sec.fields,
            &[Flag::Inert, Flag::Replace, Flag::Sensitive, Flag::Update],
            "inputs",
        )?;
    let outputs = record::members(&outputs_sec.fields, &[Flag::Expiring, Flag::Sensitive], "outputs")?;
    let reserved = ["build", "id", "with"];
    for m in &inputs {
        if reserved.iter().any(|r| m.ident == r) || m.key().starts_with("delete_") {
            return Err(syn::Error::new_spanned(&m.ident, "this input name is reserved by the node builder"));
        }
    }
    let inputs_ty = format_ident!("{}Inputs", name);
    let outputs_ty = format_ident!("{}Outputs", name);
    let refs_ty = format_ident!("{}Refs", name);
    let outputs_fields = format_ident!("{}OutputFields", name);
    let node_ty = format_ident!("{}Node", name);
    let hidden = quote!(#[doc(hidden)]);
    let mut out = TokenStream::new();
    let item = &input.item;
    out.extend(quote!(#item));
    let mut in_attrs = vec![syn::parse_quote!(#[doc(hidden)])];
    in_attrs.extend(inputs_sec.attrs.iter().cloned());
    out.extend(record::emit(&in_attrs, vis, &inputs_ty, &inputs, &Parts {
        clone: true,
        fields: None,
        hidden_fields: false,
        refs: None,
        shape: true,
    }));
    let mut out_attrs = vec![syn::parse_quote!(#[doc(hidden)])];
    out_attrs.extend(outputs_sec.attrs.iter().cloned());
    out.extend(record::emit(&out_attrs, vis, &outputs_ty, &outputs, &Parts {
        clone: true,
        fields: expander.then(|| outputs_fields.clone()),
        hidden_fields: true,
        refs: Some(refs_ty.clone()),
        shape: true,
    }));
    let mut setters = Vec::new();
    for m in &inputs {
        let (key, i, t) = (m.key(), &m.ident, &m.ty);
        setters.push(quote!{
            #vis fn #i(self, value: impl:: core:: convert:: Into <:: adastra:: Field < #t >>) -> #node_ty {
                return #node_ty {
                    def: self.def.input::< #t >(#key, value)
                };
            }
        });
    }
    let mut state_ty = quote!(::adastra::Empty);
    let mut delete_ty = quote!(::adastra::Empty);
    if let Some((_, sec)) = input.sections.get("state") {
        let ident = format_ident!("{}State", name);
        let members = record::members(&sec.fields, &[], "state")?;
        let mut attrs = vec![syn::parse_quote!(#[doc(hidden)])];
        attrs.extend(sec.attrs.iter().cloned());
        out.extend(record::emit(&attrs, vis, &ident, &members, &Parts {
            clone: true,
            fields: None,
            hidden_fields: false,
            refs: None,
            shape: false,
        }));
        state_ty = quote!(#ident);
    }
    if let Some((_, sec)) = input.sections.get("delete_params") {
        let ident = format_ident!("{}DeleteParams", name);
        let members: Vec<Member> = record::members(&sec.fields, &[Flag::Sensitive], "delete parameters")?;
        for m in &members {
            let (key, t) = (m.key(), &m.ty);
            let setter = format_ident!("delete_{}", m.ident);
            let mark = if m.flags.contains(&Flag::Sensitive) {
                quote!(.sensitive())
            } else {
                quote!()
            };
            setters.push(quote!{
                #vis fn #setter(self, value: impl:: core:: convert:: Into <:: adastra:: Field < #t >>) -> #node_ty {
                    let value: :: adastra:: Field < #t > = value.into();
                    return #node_ty {
                        def: self.def.delete_param::< #t >(#key, value #mark)
                    };
                }
            });
        }
        let mut attrs = vec![syn::parse_quote!(#[doc(hidden)])];
        attrs.extend(sec.attrs.iter().cloned());
        out.extend(record::emit(&attrs, vis, &ident, &members, &Parts {
            clone: false,
            fields: None,
            hidden_fields: false,
            refs: None,
            shape: false,
        }));
        delete_ty = quote!(#ident);
    }
    let type_id = &input.type_id;
    out.extend(quote!{
        #hidden #[derive(::core::clone::Clone, ::core::fmt::Debug)] #vis struct #node_ty {
            def: :: adastra:: NodeDef,
        }
        impl #name {
            #vis fn node(
                id: :: adastra:: NodeId,
                descriptor: impl:: core:: convert:: Into <:: std:: string:: String >,
            ) -> #node_ty {
                return #node_ty {
                    def: :: adastra:: NodeDef:: new::<:: adastra:: Json >(
                        id,
                        descriptor,
                        :: adastra:: TypeId:: new(#type_id),
                        ::adastra::Expr::default()
                    ),
                };
            }
        }
        impl #node_ty {
            #(
                #setters
            ) * #vis fn with(
                self,
                f: impl:: core:: ops:: FnOnce(::adastra::NodeDef) -> :: adastra:: NodeDef
            ) -> #node_ty {
                return #node_ty {
                    def: f(self.def)
                };
            }
            #vis fn id(&self) -> &:: adastra:: NodeId {
                return &self.def.id;
            }
            #vis fn build(self, graph: & mut:: adastra:: Graph) -> #refs_ty {
                let refs = < #refs_ty as:: adastra:: Refs >:: of(self.def.id.clone());
                graph.add_root(self.def);
                return refs;
            }
        }
        impl:: core:: convert:: From < #node_ty > for:: adastra:: NodeDef {
            fn from(node: #node_ty) -> :: adastra:: NodeDef {
                return node.def;
            }
        }
    });
    let outputs_alias = if expander {
        outputs_fields.clone()
    } else {
        outputs_ty.clone()
    };
    let aliases = quote!{
        #[allow(unused)] type Inputs = #inputs_ty;
        #[allow(unused)] type Outputs = #outputs_alias;
        #[allow(unused)] type State = #state_ty;
        #[allow(unused)] type DeleteParams = #delete_ty;
        #[allow(unused)] type Created = :: adastra:: TypedCreated < #name >;
        #[allow(unused)] type Instance = :: adastra:: TypedInstance < #name >;
        #[allow(unused)] type Observed = :: adastra:: TypedObserved < #name >;
    };
    let ctx = quote!(&::adastra::OpContext);
    let instance = quote!(&:: adastra:: TypedInstance < Self >);
    if expander {
        let m = &input.methods["expand"];
        let (p0, p1, block) = (&m.params[0], &m.params[1], &m.block);
        out.extend(quote!{
            impl:: adastra:: Expand for #name {
                const TYPE_ID: &'static str = #type_id;
                type Inputs = #inputs_ty;
                type Outputs = #outputs_ty;
                async fn expand(
                    &self,
                    #p0: #ctx,
                    #p1: #inputs_ty
                ) -> :: core:: result:: Result <(::adastra::Graph, :: adastra:: Field < #outputs_ty >),
                :: adastra:: OpError > {
                    let result: :: core:: result:: Result <(::adastra::Graph, #outputs_alias),
                    :: adastra:: OpError > = async {
                        #aliases #block
                    }
                    .await;
                    return result.map(|(graph, outputs)| (graph, outputs.into()));
                }
            }
        });
        return Ok(out);
    }
    let policy = match &input.default_policy {
        None => quote!(),
        Some(p) => {
            let variant = match p.to_string().as_str() {
                "inert" => quote!(Inert),
                "replace" => quote!(Replace),
                "update" => quote!(Update),
                _ => return Err(syn::Error::new_spanned(p, "expected `inert`, `update` or `replace`")),
            };
            quote!(const DEFAULT_POLICY: :: adastra:: ChangePolicy = :: adastra:: ChangePolicy::#variant;)
        },
    };
    let mut impls = Vec::new();
    for (key, m) in &input.methods {
        let (p0, p1, p2) = (&m.params[0], &m.params[1], m.params.get(2));
        let block = &m.block;
        let (params, ret) = match key.as_str() {
            "create" => (quote!(#p0: #ctx, #p1: &#inputs_ty), quote!(:: adastra:: TypedCreated < Self >)),
            "create_dry" => (quote!(#p0: #ctx, #p1: &#inputs_ty), quote!(::adastra::Value)),
            "update" => (
                quote!(#p0: #ctx, #p1: #instance, #p2: &#inputs_ty),
                quote!(:: adastra:: TypedCreated < Self >),
            ),
            "update_dry" => (quote!(#p0: #ctx, #p1: #instance, #p2: &#inputs_ty), quote!(::adastra::Value)),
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
            :: adastra:: OpError > {
                #aliases #block
            }
        });
    }
    out.extend(quote!{
        impl:: adastra:: Resource for #name {
            const TYPE_ID: &'static str = #type_id;
            #policy type DeleteParams = #delete_ty;
            type Inputs = #inputs_ty;
            type Outputs = #outputs_ty;
            type ProviderState = #state_ty;
            #(#impls) *
        }
    });
    return Ok(out);
}

pub(crate) struct Input {
    default_policy: Option<Ident>,
    item: ItemStruct,
    methods: BTreeMap<String, Method>,
    sections: BTreeMap<String, (Ident, Section)>,
    type_id: LitStr,
}

impl Parse for Input {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut item: ItemStruct = input.parse()?;
        let mut type_id = None;
        let mut default_policy = None;
        let mut keep = Vec::new();
        for a in item.attrs.drain(..) {
            if a.path().is_ident("type_id") {
                let syn::Meta::NameValue(nv) = &a.meta else {
                    return Err(syn::Error::new_spanned(&a, "expected `#[type_id = \"...\"]`"));
                };
                let Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(s), .. }) = &nv.value else {
                    return Err(syn::Error::new_spanned(&nv.value, "the type id must be a string literal"));
                };
                type_id = Some(s.clone());
            } else if a.path().is_ident("default_policy") {
                let syn::Meta::NameValue(nv) = &a.meta else {
                    return Err(syn::Error::new_spanned(&a, "expected `#[default_policy = update]`"));
                };
                let Expr::Path(p) = &nv.value else {
                    return Err(syn::Error::new_spanned(&nv.value, "expected `inert`, `update` or `replace`"));
                };
                let Some(ident) = p.path.get_ident() else {
                    return Err(syn::Error::new_spanned(&nv.value, "expected `inert`, `update` or `replace`"));
                };
                default_policy = Some(ident.clone());
            } else {
                keep.push(a);
            }
        }
        item.attrs = keep;
        let Some(type_id) = type_id else {
            return Err(syn::Error::new_spanned(&item.ident, "missing `#[type_id = \"...\"]`"));
        };
        if !item.generics.params.is_empty() {
            return Err(syn::Error::new_spanned(&item.generics, "resources cannot be generic"));
        }
        let mut sections = BTreeMap::new();
        let mut methods = BTreeMap::new();
        while !input.is_empty() {
            let attrs = input.call(Attribute::parse_outer)?;
            if input.peek(Token![async]) || input.peek(Token![fn]) {
                if !attrs.is_empty() {
                    return Err(syn::Error::new_spanned(&attrs[0], "methods take no attributes"));
                }
                if input.peek(Token![async]) {
                    input.parse::<Token![async]>()?;
                }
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
                if !["delete_params", "inputs", "outputs", "state"].iter().any(|s| name == s) {
                    return Err(
                        syn::Error::new_spanned(
                            &name,
                            "expected a section (`inputs`, `outputs`, `state`, `delete_params`) or `fn`",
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
            default_policy: default_policy,
            item: item,
            methods: methods,
            sections: sections,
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
