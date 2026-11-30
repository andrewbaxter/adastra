use {
    proc_macro2::TokenStream,
    quote::quote,
    syn::{
        Attribute,
        FieldsNamed,
        Ident,
        Type,
        Visibility,
    },
};

pub(crate) fn emit(
    attrs: &[Attribute],
    vis: &Visibility,
    name: &Ident,
    members: &[Member],
    parts: &Parts,
) -> TokenStream {
    let mut out = TokenStream::new();
    let field_defs = members.iter().map(|m| {
        let (a, v, i, t) = (&m.attrs, &m.vis, &m.ident, &m.ty);
        return quote!(#(#a) * #v #i: #t,);
    });
    let clone = if parts.clone {
        quote!(#[derive(::core::clone::Clone)])
    } else {
        quote!()
    };
    out.extend(quote!{
        #(
            #attrs
        ) * #clone #[
            derive(::adastra::__private::serde::Serialize, ::adastra::__private::serde::Deserialize)
        ] #[serde(crate = "::adastra::__private::serde")] #vis struct #name {
            #(#field_defs) *
        }
        impl:: core:: convert:: From < #name > for:: adastra:: Field < #name > {
            fn from(v: #name) -> :: adastra:: Field < #name > {
                return ::adastra::Field::lit(v);
            }
        }
    });
    if parts.shape {
        let inputs = members.iter().map(|m| {
            let (key, ty) = (m.key(), &m.ty);
            let pushes = m.flags.iter().filter_map(|f| {
                let (policy, sensitive) = match f {
                    Flag::Inert => (quote!(Some(::adastra::ChangePolicy::Inert)), false),
                    Flag::Replace => (quote!(Some(::adastra::ChangePolicy::Replace)), false),
                    Flag::Update => (quote!(Some(::adastra::ChangePolicy::Update)), false),
                    Flag::Sensitive => (quote!(None), true),
                    Flag::Expiring => return None,
                };
                return Some(quote!{
                    schema.inputs.push((path.clone(), :: adastra:: InputAttrs {
                        policy: #policy,
                        sensitive: #sensitive,
                    }));
                });
            });
            return quote!{
                {
                    let path = prefix.join(:: adastra:: PatSeg:: Key(#key.to_string()));
                    #(#pushes) * < #ty as:: adastra:: Shape >:: input_schema(&path, schema);
                }
            };
        });
        let outputs = members.iter().map(|m| {
            let (key, ty) = (m.key(), &m.ty);
            let pushes = m.flags.iter().filter_map(|f| {
                let (expiring, sensitive) = match f {
                    Flag::Expiring => (true, false),
                    Flag::Sensitive => (false, true),
                    Flag::Inert | Flag::Replace | Flag::Update => return None,
                };
                return Some(quote!{
                    schema.outputs.push((path.clone(), :: adastra:: OutputAttrs {
                        expiring: #expiring,
                        sensitive: #sensitive,
                    }));
                });
            });
            return quote!{
                {
                    let path = prefix.join(:: adastra:: PatSeg:: Key(#key.to_string()));
                    #(#pushes) * < #ty as:: adastra:: Shape >:: output_schema(&path, schema);
                }
            };
        });
        out.extend(quote!{
            impl:: adastra:: Shape for #name {
                fn input_schema(prefix: &:: adastra:: Pattern, schema: & mut:: adastra:: Schema) {
                    #(#inputs) *
                }
                fn output_schema(prefix: &:: adastra:: Pattern, schema: & mut:: adastra:: Schema) {
                    #(#outputs) *
                }
            }
        });
    }
    if let Some(fields) = &parts.fields {
        let hidden = if parts.hidden_fields {
            quote!(#[doc(hidden)])
        } else {
            quote!()
        };
        let defs = members.iter().map(|m| {
            let (v, i, t) = (&m.vis, &m.ident, &m.ty);
            return quote!(#v #i: :: adastra:: Field < #t >,);
        });
        let sets = members.iter().map(|m| {
            let (key, i) = (m.key(), &m.ident);
            return quote!(.field(#key, f.#i));
        });
        out.extend(quote!{
            #hidden #[derive(::core::clone::Clone, ::core::fmt::Debug, ::core::cmp::PartialEq)] #vis struct #fields {
                #(#defs) *
            }
            impl:: core:: convert:: From < #fields > for:: adastra:: Field < #name > {
                fn from(f: #fields) -> :: adastra:: Field < #name > {
                    return:: adastra:: Field:: record() #(#sets) *.finish();
                }
            }
        });
    }
    if let Some(refs) = &parts.refs {
        let getters = members.iter().map(|m| {
            let (key, i, t) = (m.key(), &m.ident, &m.ty);
            return quote!{
                #vis fn #i(&self) -> < #t as:: adastra:: Referable >:: Ref {
                    return self.base.field::< #t >(#key);
                }
            };
        });
        out.extend(quote!{
            #[
                derive(::core::clone::Clone, ::core::fmt::Debug, ::core::cmp::PartialEq, ::core::cmp::Eq)
            ] #vis struct #refs {
                base: :: adastra:: RefBase,
            }
            impl:: adastra:: Refs for #refs {
                type Value = #name;
                fn base(&self) -> &::adastra::RefBase {
                    return &self.base;
                }
                fn from_base(base: :: adastra:: RefBase) -> Self {
                    return #refs {
                        base: base
                    };
                }
            }
            impl:: adastra:: Referable for #name {
                type Ref = #refs;
                type OptionRef = #refs;
                fn reference(base: :: adastra:: RefBase) -> #refs {
                    return < #refs as:: adastra:: Refs >:: from_base(base);
                }
                fn option_reference(base: :: adastra:: RefBase) -> #refs {
                    return < #refs as:: adastra:: Refs >:: from_base(base);
                }
            }
            impl #refs {
                #(#getters) *
            }
        });
    }
    return out;
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flag {
    Expiring,
    Inert,
    Replace,
    Sensitive,
    Update,
}

pub(crate) fn flag(attr: &Attribute) -> Option<Flag> {
    if !matches!(attr.meta, syn::Meta::Path(_)) {
        return None;
    }
    let ident = attr.path().get_ident()?.to_string();
    return match ident.as_str() {
        "expiring" => Some(Flag::Expiring),
        "inert" => Some(Flag::Inert),
        "replace" => Some(Flag::Replace),
        "sensitive" => Some(Flag::Sensitive),
        "update" => Some(Flag::Update),
        _ => None,
    };
}

pub(crate) struct Member {
    pub(crate) attrs: Vec<Attribute>,
    pub(crate) flags: Vec<Flag>,
    pub(crate) ident: Ident,
    pub(crate) ty: Type,
    pub(crate) vis: Visibility,
}

impl Member {
    pub(crate) fn key(&self) -> String {
        return self.ident.to_string();
    }
}

pub(crate) fn members(fields: &FieldsNamed, allowed: &[Flag], what: &str) -> syn::Result<Vec<Member>> {
    let mut out = Vec::new();
    for f in &fields.named {
        let mut attrs = Vec::new();
        let mut flags = Vec::new();
        for a in &f.attrs {
            match flag(a) {
                Some(fl) if allowed.contains(&fl) => flags.push(fl),
                Some(_) => {
                    return Err(syn::Error::new_spanned(a, format!("this flag is not allowed on {what}")));
                },
                None => attrs.push(a.clone()),
            }
        }
        out.push(Member {
            attrs: attrs,
            flags: flags,
            ident: f.ident.clone().unwrap(),
            ty: f.ty.clone(),
            vis: f.vis.clone(),
        });
    }
    return Ok(out);
}

pub(crate) struct Parts {
    pub(crate) clone: bool,
    pub(crate) fields: Option<Ident>,
    pub(crate) hidden_fields: bool,
    pub(crate) refs: Option<Ident>,
    pub(crate) shape: bool,
}
