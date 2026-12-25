mod record;
mod resource;

use {
    proc_macro::TokenStream,
    quote::format_ident,
};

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
                record::Flag::Ephemeral,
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
