mod inline;
mod record;
mod resource;

use {
    proc_macro::TokenStream,
    quote::{
        format_ident,
        quote,
    },
    record::{
        Flag,
        Parts,
    },
    syn::Ident,
};

#[proc_macro]
pub fn inline(input: TokenStream) -> TokenStream {
    let input = syn::parse_macro_input!(input as inline::Input);
    let outputs_ty = format_ident!("__AdastraInlineOutputs");
    let refs_ty = format_ident!("__AdastraInlineRefs");
    let inputs_ty = format_ident!("__AdastraInlineInputs");
    let args_ty = format_ident!("__AdastraInlineArgs");
    let members = match record::members(&input.outputs, &[Flag::Sensitive], "inline outputs") {
        Ok(m) => m,
        Err(e) => return e.to_compile_error().into(),
    };
    let outputs = record::emit(&[], &syn::Visibility::Inherited, &outputs_ty, &members, &Parts {
        builder: None,
        clone: false,
        refs: Some(refs_ty.clone()),
        shape: true,
    });
    let generics: Vec<Ident> = (0 .. input.args.len()).map(|i| format_ident!("T{}", i)).collect();
    let idents: Vec<&Ident> = input.args.iter().map(|a| &a.ident).collect();
    let keys: Vec<String> = idents.iter().map(|i| i.to_string()).collect();
    let values = input.args.iter().map(|a| {
        let v = &a.value;
        return match &a.ty {
            Some(t) => quote!({
                let value: :: adastra:: Field < #t > = :: core:: convert:: Into:: into(#v);
                value
            }),
            None => quote!(#v),
        };
    });
    let flags = input.args.iter().zip(&keys).zip(&generics).map(|((a, key), t)| {
        let sensitive = if a.sensitive {
            quote!(
                schema.inputs.push((path.clone(), ::adastra::InputAttrs {
                    policy: None,
                    sensitive: true,
                }));
            )
        } else {
            quote!()
        };
        return quote!{
            {
                let path = :: adastra:: Pattern:: root().key(#key);
                schema.inputs.push((path.clone(), ::adastra::InputAttrs {
                    policy: Some(::adastra::ChangePolicy::Update),
                    sensitive: false,
                }));
                #sensitive < #t as:: adastra:: Shape >:: input_schema(&path, &mut schema);
            }
        };
    });
    let (graph, id, descriptor, block) = (&input.graph, &input.id, &input.descriptor, &input.block);
    return quote!{
        {
            #outputs #[
                derive(::adastra::__private::serde::Deserialize)
            ] #[serde(crate = "::adastra::__private::serde")] struct #inputs_ty < #(#generics),
            * > {
                #(#idents: #generics,) *
            }
            struct #args_ty < #(#generics),
            * > {
                #(
                    #idents: :: adastra:: Field < #generics >,
                ) * f: fn(#inputs_ty < #(#generics), * >) -> :: core:: result:: Result < #outputs_ty,
                :: adastra:: OpError >,
            }
            fn build < #(
                #generics: :: adastra:: Shape + for <'de > :: adastra:: __private:: serde:: Deserialize <'de > + :: core:: marker:: Send + :: core:: marker:: Sync + 'static
            ),
            * >(
                graph: & mut:: adastra:: Graph,
                id: :: adastra:: NodeId,
                descriptor: :: std:: string:: String,
                args: #args_ty < #(#generics),
                * >,
            ) -> #refs_ty {
                let mut schema = ::adastra::Schema::new();
                #(
                    #flags
                ) * < #outputs_ty as:: adastra:: Shape >:: output_schema(&::adastra::Pattern::root(), &mut schema);
                let def = :: adastra:: __private:: inline_node(
                    id,
                    descriptor,
                    schema,
                    args.f
                ) #(.input::< #generics >(#keys, args.#idents)) *;
                let refs = < #refs_ty as:: adastra:: Refs >:: of(def.id.clone());
                graph.add(def);
                return refs;
            }
            build(#graph, #id, :: core:: convert:: Into:: into(#descriptor), #args_ty {
                #(#idents: #values,) * f: | #inputs_ty {
                    #(#idents),
                    *
                }
                | {
                    #[allow(unused)] type Outputs = #outputs_ty;
                    #block
                },
            })
        }
    }.into();
}

#[proc_macro_attribute]
pub fn record(attr: TokenStream, item: TokenStream) -> TokenStream {
    if !attr.is_empty() {
        return syn::Error::new(proc_macro2::Span::call_site(), "`#[record]` takes no arguments")
            .to_compile_error()
            .into();
    }
    let item = syn::parse_macro_input!(item as syn::ItemStruct);
    let syn::Fields::Named(fields) = &item.fields else {
        return syn::Error::new_spanned(&item, "a record needs named fields").to_compile_error().into();
    };
    let members =
        match record::members(
            fields,
            &[
                record::Flag::Expiring,
                record::Flag::Inert,
                record::Flag::Replace,
                record::Flag::Sensitive,
                record::Flag::Update,
            ],
            "records",
        ) {
            Ok(m) => m,
            Err(e) => return e.to_compile_error().into(),
        };
    return record::emit(&item.attrs, &item.vis, &item.ident, &members, &record::Parts {
        builder: Some((format_ident!("Build{}", item.ident), format_ident!("{}Input", item.ident))),
        clone: false,
        refs: Some(format_ident!("{}Ref", item.ident)),
        shape: true,
    }).into();
}

#[proc_macro]
pub fn resource(input: TokenStream) -> TokenStream {
    return match resource::expand(syn::parse_macro_input!(input as resource::Input)) {
        Ok(t) => t.into(),
        Err(e) => e.to_compile_error().into(),
    };
}
