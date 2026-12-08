//! Code generation for handler structs, trait impls, and descriptor impls.

use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::{FnArg, Ident, ItemFn, Type, parse_quote};

use crate::validate::DepParam;
use jaeb_macro_support::{PolicyAttrs, extract_wrapper_inner_type};

// ── Naming helpers ────────────────────────────────────────────────────────────

pub(crate) fn handler_struct_ident(fn_name: &Ident) -> syn::Result<Ident> {
    let pascal = to_pascal_case(&fn_name.unraw().to_string());
    if !pascal.starts_with(|c: char| c.is_alphabetic()) {
        return Err(syn::Error::new_spanned(
            fn_name,
            format!(
                "cannot derive a handler struct name from `{fn_name}` (it would be `{pascal}Handler`); rename the function to start with a letter"
            ),
        ));
    }
    Ok(format_ident!("{pascal}Handler"))
}

/// Generate the private `__<PascalCase>Resolved` struct ident used when a
/// handler has `Dep<T>` parameters.
pub(crate) fn resolved_struct_ident(fn_name: &Ident) -> Ident {
    format_ident!("__{}Resolved", to_pascal_case(&fn_name.unraw().to_string()))
}

// ── Resolved struct + handler trait impls (with deps) ────────────────────────

/// Generate the private `__FooResolved` struct that holds resolved `Dep<T>` field
/// values and implements the handler trait.  Used when the handler function has
/// one or more `Dep<T>` parameters.
pub(crate) fn gen_resolved_struct(resolved_ident: &Ident, dep_params: &[DepParam]) -> TokenStream2 {
    let fields: Vec<TokenStream2> = dep_params
        .iter()
        .map(|dp| {
            let name = &dp.name;
            let ty = &dp.inner_ty;
            quote! { #name: #ty }
        })
        .collect();

    quote! {
        #[doc(hidden)]
        struct #resolved_ident {
            #(#fields,)*
        }

    }
}

/// Handler trait impl on `self_ty`; each `Dep<T>` field is passed as `::jaeb::Dep(&self.field)`
/// (no per-event clone).
pub(crate) fn gen_handler_impl(
    is_async: bool,
    self_ty: &Ident,
    event_ty: &Type,
    fn_ident: &Ident,
    dep_params: &[DepParam],
    handler_name: Option<&str>,
    bus_pos: Option<usize>,
) -> TokenStream2 {
    let args = dep_params
        .iter()
        .map(|dp| {
            let name = &dp.name;
            quote! { ::jaeb::Dep(&self.#name) }
        })
        .collect();
    jaeb_macro_support::gen_handler_impl(is_async, self_ty, event_ty, fn_ident, args, handler_name, bus_pos)
}

/// Rewrite each `Dep<T>` parameter of the re-emitted inner function to
/// `::jaeb::Dep<&T>`, so the generated handler can pass its build-time value
/// by reference instead of cloning it on every event.
pub(crate) fn borrow_dep_params(func: &mut ItemFn) {
    for arg in func.sig.inputs.iter_mut().skip(1) {
        if let FnArg::Typed(pat_ty) = arg
            && let Some(inner) = extract_wrapper_inner_type(&pat_ty.ty, "Dep")
        {
            *pat_ty.ty = parse_quote! { ::jaeb::Dep<&#inner> };
        }
    }
}

// ── HandlerDescriptor / DeadLetterDescriptor impls ───────────────────────────

/// `impl HandlerDescriptor`: resolves each `Dep<T>` from `Deps` at build time (cloned once),
/// constructs `handler_ty` (the unit handler struct when there are no deps), and subscribes it.
pub(crate) fn gen_handler_descriptor_impl(
    handler_ident: &Ident,
    handler_ty: &Ident,
    event_ty: &Type,
    attrs: &PolicyAttrs,
    dep_params: &[DepParam],
) -> TokenStream2 {
    let policy = attrs.gen_subscription_policy();
    let subscribe_call = quote! { bus.subscribe_with_policy::<#event_ty, _, _>(handler, #policy) };
    gen_descriptor_impl(
        quote! { ::jaeb::HandlerDescriptor },
        quote! { register },
        handler_ident,
        handler_ty,
        dep_params,
        subscribe_call,
    )
}

/// `impl DeadLetterDescriptor`, built like [`gen_handler_descriptor_impl`].
pub(crate) fn gen_dead_letter_descriptor_impl(handler_ident: &Ident, handler_ty: &Ident, dep_params: &[DepParam]) -> TokenStream2 {
    gen_descriptor_impl(
        quote! { ::jaeb::DeadLetterDescriptor },
        quote! { register_dead_letter },
        handler_ident,
        handler_ty,
        dep_params,
        quote! { bus.subscribe_dead_letters(handler) },
    )
}

fn gen_descriptor_impl(
    descriptor_trait: TokenStream2,
    method: TokenStream2,
    handler_ident: &Ident,
    handler_ty: &Ident,
    dep_params: &[DepParam],
    subscribe_call: TokenStream2,
) -> TokenStream2 {
    let field_names: Vec<&Ident> = dep_params.iter().map(|dp| &dp.name).collect();
    let field_types: Vec<&Type> = dep_params.iter().map(|dp| &dp.inner_ty).collect();
    let deps_param = if dep_params.is_empty() {
        quote! { _deps }
    } else {
        quote! { deps }
    };

    quote! {
        impl #descriptor_trait for #handler_ident {
            fn #method(
                &self,
                bus: &::jaeb::EventBus,
                #deps_param: &::jaeb::Deps,
            ) -> ::core::result::Result<::jaeb::Subscription, ::jaeb::EventBusError> {
                // Fields are initialised inline: a `let` per dependency would let a binding
                // named `bus`/`deps` shadow the parameters used below.
                let handler = #handler_ty {
                    #(#field_names: <#field_types as ::core::clone::Clone>::clone(deps.get_required::<#field_types>()?),)*
                };
                #subscribe_call
            }
        }
    }
}

// ── Shared helpers ────────────────────────────────────────────────────────────

fn to_pascal_case(input: &str) -> String {
    let mut out = String::new();
    let mut upper = true;

    for ch in input.chars() {
        if ch == '_' {
            upper = true;
            continue;
        }

        if upper {
            out.extend(ch.to_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }

    out
}
