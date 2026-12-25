use {
    proc_macro2::TokenStream,
    quote::{
        format_ident,
        quote,
    },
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
                let (policy, sensitive, ephemeral) = match f {
                    Flag::Inert => (quote!(Some(::adastra::ChangePolicy::Inert)), false, false),
                    Flag::Replace => (quote!(Some(::adastra::ChangePolicy::Replace)), false, false),
                    Flag::Update => (quote!(Some(::adastra::ChangePolicy::Update)), false, false),
                    Flag::Sensitive => (quote!(None), true, false),
                    Flag::Ephemeral => (quote!(None), false, true),
                };
                return Some(quote!{
                    schema.inputs.push((path.clone(), :: adastra:: InputAttrs {
                        ephemeral: #ephemeral,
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
                let (ephemeral, sensitive) = match f {
                    Flag::Ephemeral => (true, false),
                    Flag::Sensitive => (false, true),
                    Flag::Inert | Flag::Replace | Flag::Update => return None,
                };
                return Some(quote!{
                    schema.outputs.push((path.clone(), :: adastra:: OutputAttrs {
                        ephemeral: #ephemeral,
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
    if let Some((build, handle)) = &parts.builder {
        let required: Vec<&Member> = members.iter().filter(|m| !is_option(&m.ty)).collect();
        let defs = required.iter().map(|m| {
            let (i, t) = (&m.ident, &m.ty);
            return quote!(#vis #i: :: adastra:: Field < #t >,);
        });
        let sets = required.iter().map(|m| {
            let (key, i) = (m.key(), &m.ident);
            return quote!(.field(#key, self.#i));
        });
        let setters = members.iter().filter(|m| is_option(&m.ty)).map(|m| {
            let (key, t) = (m.key(), &m.ty);
            let setter = format_ident!("set_{}", m.ident);
            return quote!{
                #vis fn #setter(self, value: impl:: core:: convert:: Into <:: adastra:: Field < #t >>) -> #handle {
                    let value: :: adastra:: Field < #t > = value.into();
                    return #handle {
                        record: self.record.field(#key, value)
                    };
                }
            };
        });
        out.extend(quote!{
            #vis struct #build {
                #(#defs) *
            }
            impl #build {
                #vis fn build(self) -> #handle {
                    return #handle {
                        record: :: adastra:: Field::< #name >:: record() #(#sets) *
                    };
                }
            }
            #vis struct #handle {
                record: :: adastra:: Record < #name >,
            }
            impl #handle {
                #(#setters) *
            }
            impl:: core:: convert:: From < #handle > for:: adastra:: Field < #name > {
                fn from(h: #handle) -> :: adastra:: Field < #name > {
                    return h.record.finish();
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
            impl:: core:: convert:: From < #refs > for:: adastra:: Field < #name > {
                fn from(r: #refs) -> :: adastra:: Field < #name > {
                    return r.base.to_field();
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
    Ephemeral,
    Inert,
    Replace,
    Sensitive,
    Update,
}

pub(crate) fn is_option(ty: &Type) -> bool {
    let Type::Path(p) = ty else {
        return false;
    };
    return p.qself.is_none() && p.path.segments.last().is_some_and(|s| s.ident == "Option");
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
            let flag = 'flag: {
                if !matches!(a.meta, syn::Meta::Path(_)) {
                    break 'flag None;
                }
                let Some(ident) = a.path().get_ident() else {
                    break 'flag None;
                };
                match ident.to_string().as_str() {
                    "ephemeral" => Some(Flag::Ephemeral),
                    "inert" => Some(Flag::Inert),
                    "replace" => Some(Flag::Replace),
                    "sensitive" => Some(Flag::Sensitive),
                    "update" => Some(Flag::Update),
                    _ => None,
                }
            };
            match flag {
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
    pub(crate) builder: Option<(Ident, Ident)>,
    pub(crate) clone: bool,
    pub(crate) refs: Option<Ident>,
    pub(crate) shape: bool,
}
