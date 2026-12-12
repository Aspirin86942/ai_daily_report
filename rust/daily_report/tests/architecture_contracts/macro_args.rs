use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
use syn::{
    parse::{ParseStream, Parser},
    punctuated::Punctuated,
    spanned::Spanned,
    visit::Visit,
    Expr, Token,
};

fn matching_arguments(input: ParseStream<'_>) -> syn::Result<(Expr, syn::Pat, Option<Expr>)> {
    let value = input.parse()?;
    input.parse::<Token![,]>()?;
    let pattern = input.call(syn::Pat::parse_multi_with_leading_vert)?;
    let guard = if input.peek(Token![if]) {
        input.parse::<Token![if]>()?;
        Some(input.parse()?)
    } else {
        None
    };
    if input.peek(Token![,]) {
        input.parse::<Token![,]>()?;
    }
    Ok((value, pattern, guard))
}

fn json_expressions(input: ParseStream<'_>, expressions: &mut Vec<Expr>) -> syn::Result<()> {
    let content;
    let object = if input.peek(syn::token::Brace) {
        syn::braced!(content in input);
        true
    } else if input.peek(syn::token::Bracket) {
        syn::bracketed!(content in input);
        false
    } else {
        expressions.push(input.parse()?);
        return Ok(());
    };
    while !content.is_empty() {
        if object {
            expressions.push(content.parse()?);
            content.parse::<Token![:]>()?;
        }
        json_expressions(&content, expressions)?;
        if !content.is_empty() {
            content.parse::<Token![,]>()?;
        }
    }
    Ok(())
}

pub(super) fn expressions(visitor: &mut impl for<'ast> Visit<'ast>, tokens: TokenStream) {
    if let Ok(args) = Punctuated::<Expr, Token![,]>::parse_terminated.parse2(tokens) {
        for arg in &args {
            visitor.visit_expr(arg);
        }
    }
}

pub(super) fn visit(visitor: &mut impl for<'ast> Visit<'ast>, node: &syn::Macro) {
    let name = node.path.segments.last().unwrap().ident.to_string();
    match name.as_str() {
        "assert" | "assert_eq" | "assert_ne" | "debug_assert" | "debug_assert_eq"
        | "debug_assert_ne" | "dbg" | "eprint" | "eprintln" | "format" | "format_args"
        | "panic" | "params" | "print" | "println" | "unreachable" | "write" | "writeln" => {
            expressions(visitor, node.tokens.clone());
        }
        "matches" => {
            if let Ok((value, pattern, guard)) = matching_arguments.parse2(node.tokens.clone()) {
                visitor.visit_expr(&value);
                visitor.visit_pat(&pattern);
                if let Some(guard) = &guard {
                    visitor.visit_expr(guard);
                }
            }
        }
        "json" => {
            let parse = |input: ParseStream<'_>| {
                let mut expressions = Vec::new();
                json_expressions(input, &mut expressions)?;
                Ok(expressions)
            };
            if let Ok(expressions) = parse.parse2(node.tokens.clone()) {
                for expression in &expressions {
                    visitor.visit_expr(expression);
                }
            }
        }
        "vec" => {
            let mut group = Group::new(Delimiter::Bracket, node.tokens.clone());
            group.set_span(node.span());
            if let Ok(array) = syn::parse2::<Expr>(TokenTree::Group(group).into()) {
                visitor.visit_expr(&array);
            }
        }
        "value_parser" => {
            if let Ok(ty) = syn::parse2::<syn::Type>(node.tokens.clone()) {
                visitor.visit_type(&ty);
            }
        }
        _ => {}
    }
}
