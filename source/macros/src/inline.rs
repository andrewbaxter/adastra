use {
    crate::record::{
        Flag,
        self,
    },
    syn::{
        Attribute,
        Block,
        Expr,
        FieldsNamed,
        Ident,
        Token,
        Type,
        parse::{
            Parse,
            ParseStream,
        },
    },
};

pub(crate) struct Arg {
    pub(crate) ident: Ident,
    pub(crate) sensitive: bool,
    pub(crate) ty: Option<Type>,
    pub(crate) value: Expr,
}

pub(crate) struct Input {
    pub(crate) args: Vec<Arg>,
    pub(crate) block: Block,
    pub(crate) descriptor: Expr,
    pub(crate) graph: Expr,
    pub(crate) id: Expr,
    pub(crate) outputs: FieldsNamed,
}

impl Parse for Input {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let graph: Expr = input.parse()?;
        input.parse::<Token![,]>()?;
        let id: Expr = input.parse()?;
        input.parse::<Token![,]>()?;
        let descriptor: Expr = input.parse()?;
        input.parse::<Token![,]>()?;
        let content;
        syn::parenthesized!(content in input);
        let mut args = Vec::new();
        while !content.is_empty() {
            let mut sensitive = false;
            for a in content.call(Attribute::parse_outer)? {
                match record::flag(&a) {
                    Some(Flag::Sensitive) => sensitive = true,
                    _ => return Err(syn::Error::new_spanned(a, "inline inputs only take `#[sensitive]`")),
                }
            }
            let ident: Ident = content.parse()?;
            let ty = if content.peek(Token![:]) {
                content.parse::<Token![:]>()?;
                Some(content.parse()?)
            } else {
                None
            };
            content.parse::<Token![=]>()?;
            args.push(Arg {
                ident: ident,
                sensitive: sensitive,
                ty: ty,
                value: content.parse()?,
            });
            if content.is_empty() {
                break;
            }
            content.parse::<Token![,]>()?;
        }
        input.parse::<Token![->]>()?;
        let outputs: FieldsNamed = input.parse()?;
        let block: Block = input.parse()?;
        if input.peek(Token![,]) {
            input.parse::<Token![,]>()?;
        }
        return Ok(Input {
            args: args,
            block: block,
            descriptor: descriptor,
            graph: graph,
            id: id,
            outputs: outputs,
        });
    }
}
