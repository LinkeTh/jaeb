//! Shared attribute parsing, validation, and code generation for the `jaeb`
//! proc-macro crates (`jaeb-macros`, `summer-jaeb-macros`).
//!
//! Internal implementation detail: no stability guarantees.

#![forbid(unsafe_code)]

use std::fmt::Display;
use std::str::FromStr;

use proc_macro2::{Span, TokenStream};
use quote::{ToTokens, quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Expr, ExprLit, ExprUnary, FnArg, GenericParam, Lit, PatType, ReturnType, Signature, Token, Type, UnOp};

/// Parsed and validated policy attributes, e.g.
/// `#[handler(retries = 3, retry_strategy = "fixed", retry_base_ms = 100, dead_letter = true, order = 1)]`.
///
/// Parsing also validates the retry combination: `retry_base_ms`/`retry_max_ms`
/// need `retry_strategy`, `"fixed"` needs `retry_base_ms`, the exponential
/// strategies need both, and any `retry_*` attribute needs `retries`.
#[derive(Debug, Default)]
pub struct PolicyAttrs {
    pub retries: Option<usize>,
    pub retry_strategy: Option<String>,
    pub retry_base_ms: Option<u64>,
    pub retry_max_ms: Option<u64>,
    /// Path to a `fn(&(dyn Error + Send + Sync)) -> bool` retry predicate.
    pub retry_if: Option<TokenStream>,
    /// Path to a `fn(&EventType) -> bool` condition; `false` skips the event for this listener.
    /// Not part of the policy: emitted as the handler trait's `condition` method.
    pub condition: Option<TokenStream>,
    pub dead_letter: Option<bool>,
    /// Per-attempt timeout in milliseconds (async listeners only), overriding the bus `handler_timeout`.
    pub timeout_ms: Option<u64>,
    /// Per-listener concurrency limit (async listeners only); see `when_full` for events arriving while full.
    pub max_concurrent: Option<usize>,
    /// `"wait"` or `"drop"`: what `publish` does while the listener is at `max_concurrent` (async only, needs `max_concurrent`).
    pub when_full: Option<String>,
    /// Spring `@Order` semantics: lower runs first.
    pub order: Option<i32>,
    /// Human-readable listener name. Defaults to the function name when unset.
    /// Set to `""` to opt out of automatic naming.
    pub name: Option<String>,
    /// Each attribute key with its span, in source order (for diagnostics).
    pub spans: Vec<(String, Span)>,
}

fn int<N>(expr: &Expr) -> syn::Result<N>
where
    N: FromStr,
    N::Err: Display,
{
    match expr {
        Expr::Lit(ExprLit { lit: Lit::Int(lit), .. }) => lit.base10_parse(),
        _ => Err(syn::Error::new_spanned(expr, "expected integer")),
    }
}

fn string(expr: &Expr) -> syn::Result<String> {
    match expr {
        Expr::Lit(ExprLit { lit: Lit::Str(lit), .. }) => Ok(lit.value()),
        _ => Err(syn::Error::new_spanned(expr, "expected string literal")),
    }
}

fn fn_path(expr: &Expr, example: &str) -> syn::Result<TokenStream> {
    match expr {
        Expr::Path(path) if path.qself.is_none() => Ok(quote! { #path }),
        _ => Err(syn::Error::new_spanned(expr, format!("expected a path to a function, e.g. `{example}`"))),
    }
}

fn set<T>(slot: &mut Option<T>, key: &str, span: Span, value: syn::Result<T>) -> syn::Result<()> {
    if slot.is_some() {
        return Err(syn::Error::new(span, format!("duplicate attribute `{key}`")));
    }
    *slot = Some(value?);
    Ok(())
}

impl Parse for PolicyAttrs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut attrs = PolicyAttrs::default();

        let pairs = Punctuated::<syn::MetaNameValue, Token![,]>::parse_terminated(input)?;
        for pair in &pairs {
            let key = pair
                .path
                .get_ident()
                .ok_or_else(|| syn::Error::new_spanned(&pair.path, "expected identifier"))?
                .to_string();
            let span = pair.path.span();
            let value = &pair.value;

            match key.as_str() {
                "retries" => set(&mut attrs.retries, &key, span, int(value))?,
                "retry_base_ms" => set(&mut attrs.retry_base_ms, &key, span, int(value))?,
                "retry_max_ms" => set(&mut attrs.retry_max_ms, &key, span, int(value))?,
                "timeout_ms" => {
                    let ms = int::<u64>(value).and_then(|ms| match ms {
                        0 => Err(syn::Error::new_spanned(value, "`timeout_ms` must be greater than zero")),
                        ms => Ok(ms),
                    });
                    set(&mut attrs.timeout_ms, &key, span, ms)?;
                }
                "max_concurrent" => {
                    let max = int::<usize>(value).and_then(|max| match max {
                        0 => Err(syn::Error::new_spanned(value, "`max_concurrent` must be greater than zero")),
                        max => Ok(max),
                    });
                    set(&mut attrs.max_concurrent, &key, span, max)?;
                }
                "when_full" => {
                    let when_full = string(value).and_then(|s| match s.as_str() {
                        "wait" | "drop" => Ok(s),
                        _ => Err(syn::Error::new_spanned(value, "expected one of: \"wait\", \"drop\"")),
                    });
                    set(&mut attrs.when_full, &key, span, when_full)?;
                }
                "name" => set(&mut attrs.name, &key, span, string(value))?,
                "retry_if" => set(&mut attrs.retry_if, &key, span, fn_path(value, "retry_if = is_transient"))?,
                "condition" => set(&mut attrs.condition, &key, span, fn_path(value, "condition = is_large_order"))?,
                "retry_strategy" => {
                    let strategy = string(value).and_then(|s| match s.as_str() {
                        "fixed" | "exponential" | "exponential_jitter" => Ok(s),
                        _ => Err(syn::Error::new_spanned(
                            value,
                            "expected one of: \"fixed\", \"exponential\", \"exponential_jitter\"",
                        )),
                    });
                    set(&mut attrs.retry_strategy, &key, span, strategy)?;
                }
                "dead_letter" => {
                    let flag = match value {
                        Expr::Lit(ExprLit { lit: Lit::Bool(lit), .. }) => Ok(lit.value),
                        _ => Err(syn::Error::new_spanned(value, "expected bool")),
                    };
                    set(&mut attrs.dead_letter, &key, span, flag)?;
                }
                "order" => {
                    let order = match value {
                        // i64 so `-2147483648` fits: syn only folds `-N` into one literal when it is the last token.
                        Expr::Unary(ExprUnary { op: UnOp::Neg(_), expr, .. }) => int::<i64>(expr)
                            .and_then(|n| i32::try_from(-n).map_err(|_| syn::Error::new_spanned(value, "number too large to fit in target type"))),
                        _ => int(value),
                    };
                    set(&mut attrs.order, &key, span, order)?;
                }
                _ => {
                    return Err(syn::Error::new_spanned(
                        &pair.path,
                        format!(
                            "unknown attribute `{key}`, expected one of: retries, retry_strategy, retry_base_ms, retry_max_ms, retry_if, condition, dead_letter, timeout_ms, max_concurrent, when_full, order, name"
                        ),
                    ));
                }
            }
            attrs.spans.push((key, span));
        }

        let span_of = |key: &str| attrs.span_of(key);

        if attrs.retry_strategy.is_none()
            && let Some(span) = span_of("retry_base_ms").or_else(|| span_of("retry_max_ms"))
        {
            return Err(syn::Error::new(
                span,
                "`retry_base_ms` and `retry_max_ms` require `retry_strategy`; add `retry_strategy = \"exponential\"` (or `\"exponential_jitter\"` / `\"fixed\"`)",
            ));
        }

        if let Some(strategy) = &attrs.retry_strategy {
            let span = span_of("retry_strategy").expect("retry_strategy was parsed");
            match strategy.as_str() {
                "exponential" | "exponential_jitter" if attrs.retry_base_ms.is_none() || attrs.retry_max_ms.is_none() => {
                    return Err(syn::Error::new(
                        span,
                        format!("`retry_strategy = \"{strategy}\"` requires both `retry_base_ms` and `retry_max_ms`"),
                    ));
                }
                // Mirrors the runtime check (`ConfigError::InvalidRetryStrategy`), reported at compile time.
                "exponential" | "exponential_jitter" if attrs.retry_base_ms == Some(0) => {
                    return Err(syn::Error::new(
                        span_of("retry_base_ms").expect("retry_base_ms was parsed"),
                        "`retry_base_ms` must be greater than zero for exponential back-off (zero never waits)",
                    ));
                }
                "exponential" | "exponential_jitter" if attrs.retry_max_ms < attrs.retry_base_ms => {
                    return Err(syn::Error::new(
                        span_of("retry_max_ms").expect("retry_max_ms was parsed"),
                        "`retry_max_ms` must be >= `retry_base_ms` (otherwise every retry waits a flat `retry_max_ms`)",
                    ));
                }
                "fixed" if attrs.retry_base_ms.is_none() => {
                    return Err(syn::Error::new(span, "`retry_strategy = \"fixed\"` requires `retry_base_ms`"));
                }
                "fixed" if attrs.retry_max_ms.is_some() => {
                    return Err(syn::Error::new(
                        span_of("retry_max_ms").expect("retry_max_ms was parsed"),
                        "`retry_max_ms` has no effect with `retry_strategy = \"fixed\"` (every retry waits `retry_base_ms`); remove `retry_max_ms`",
                    ));
                }
                _ => {}
            }
            if attrs.retries.unwrap_or(0) == 0 {
                return Err(syn::Error::new(
                    span,
                    "retry strategy attributes have no effect without `retries` > 0; set `retries = N` (N >= 1) or remove retry-related attributes",
                ));
            }
        }

        if attrs.retry_if.is_some()
            && attrs.retries.unwrap_or(0) == 0
            && let Some(span) = span_of("retry_if")
        {
            return Err(syn::Error::new(
                span,
                "`retry_if` has no effect without `retries` > 0; set `retries = N` (N >= 1)",
            ));
        }

        if attrs.max_concurrent.is_none()
            && let Some(span) = span_of("when_full")
        {
            return Err(syn::Error::new(
                span,
                "`when_full` has no effect without `max_concurrent`; set `max_concurrent = N` (N >= 1) or remove `when_full`",
            ));
        }

        Ok(attrs)
    }
}

impl PolicyAttrs {
    fn span_of(&self, key: &str) -> Option<Span> {
        self.spans.iter().find(|(k, _)| k == key).map(|(_, s)| *s)
    }

    /// Reject every subscription-policy attribute (anything but `name`), pointing at the first one.
    /// `target` names the listener kind, e.g. "dead-letter handlers".
    // Signature kept: published jaeb-macros / summer-jaeb-macros 0.8.0 call it and resolve any 0.8.x of this crate.
    pub fn reject_subscription_policy(&self, target: &str) -> syn::Result<()> {
        self.reject_subscription_policy_except(target, &[])
    }

    /// Like [`Self::reject_subscription_policy`], but also allows the attributes in `allowed`.
    pub fn reject_subscription_policy_except(&self, target: &str, allowed: &[&str]) -> syn::Result<()> {
        match self.spans.iter().find(|(k, _)| k != "name" && !allowed.contains(&k.as_str())) {
            Some((key, span)) => {
                let (what, only) = if allowed.is_empty() {
                    ("subscription", "only `name` is allowed".to_owned())
                } else {
                    ("failure", format!("only `name`, `{}` are allowed", allowed.join("`, `")))
                };
                Err(syn::Error::new(
                    *span,
                    format!("`{key}` is not supported on {target}: they use a fixed {what} policy; {only}"),
                ))
            }
            None => Ok(()),
        }
    }

    /// Listener name: the `name` attribute, else `fn_name`; `name = ""` opts out (`None`).
    pub fn listener_name<'a>(&'a self, fn_name: &'a str) -> Option<&'a str> {
        match self.name.as_deref() {
            Some("") => None,
            Some(n) => Some(n),
            None => Some(fn_name),
        }
    }

    /// Reject the async-only attributes (`timeout_ms`, `max_concurrent`, `when_full`, `dead_letter`) on a sync listener.
    pub fn reject_async_only_on_sync(&self) -> syn::Result<()> {
        // Before `max_concurrent`, which `when_full` requires: point at the attribute the user is asking about.
        if let Some(span) = self.span_of("when_full") {
            return Err(syn::Error::new(
                span,
                "`when_full` has no effect on sync handlers: they run inline, one per publish; remove `when_full` (or make the handler async)",
            ));
        }
        if let Some(span) = self.span_of("timeout_ms") {
            return Err(syn::Error::new(
                span,
                "`timeout_ms` has no effect on sync handlers: they run inline and cannot be cancelled; remove `timeout_ms` (or make the handler async)",
            ));
        }
        if let Some(span) = self.span_of("max_concurrent") {
            return Err(syn::Error::new(
                span,
                "`max_concurrent` has no effect on sync handlers: they run inline, one per publish; remove `max_concurrent` (or make the handler async)",
            ));
        }
        if let Some(span) = self.span_of("dead_letter") {
            return Err(syn::Error::new(
                span,
                "`dead_letter` has no effect on sync handlers: a failing sync handler is returned from `publish` as `EventBusError::HandlerFailed`; remove `dead_letter` (or make the handler async)",
            ));
        }
        Ok(())
    }

    /// Generate a `SubscriptionPolicy` expression overriding only the attributes
    /// that were set. Starts from `::jaeb::SubscriptionPolicy::default()`.
    pub fn gen_subscription_policy(&self) -> TokenStream {
        let mut chain = quote! { ::jaeb::SubscriptionPolicy::default() };

        if let Some(r) = self.retries {
            chain = quote! { #chain.with_max_retries(#r) };
        }

        if let Some(strategy) = &self.retry_strategy {
            let base_ms = self.retry_base_ms.expect("retry_base_ms validated by attrs parser");
            let strategy = match strategy.as_str() {
                "fixed" => quote! { ::jaeb::RetryStrategy::Fixed(::core::time::Duration::from_millis(#base_ms)) },
                "exponential" | "exponential_jitter" => {
                    let max_ms = self.retry_max_ms.expect("retry_max_ms validated by attrs parser");
                    let variant = if strategy == "exponential" {
                        quote! { Exponential }
                    } else {
                        quote! { ExponentialWithJitter }
                    };
                    quote! {
                        ::jaeb::RetryStrategy::#variant {
                            base: ::core::time::Duration::from_millis(#base_ms),
                            max: ::core::time::Duration::from_millis(#max_ms),
                        }
                    }
                }
                _ => unreachable!("retry strategy validated by attrs parser"),
            };
            chain = quote! { #chain.with_retry_strategy(#strategy) };
        }

        if let Some(predicate) = &self.retry_if {
            chain = quote! { #chain.with_retry_if(#predicate) };
        }

        if let Some(dl) = self.dead_letter {
            chain = quote! { #chain.with_dead_letter(#dl) };
        }

        if let Some(ms) = self.timeout_ms {
            chain = quote! { #chain.with_timeout(::core::time::Duration::from_millis(#ms)) };
        }

        if let Some(max) = self.max_concurrent {
            chain = quote! { #chain.with_max_concurrent(#max) };
        }

        if let Some(when_full) = &self.when_full {
            let variant = if when_full == "drop" {
                quote! { Drop }
            } else {
                quote! { Wait }
            };
            chain = quote! { #chain.with_when_full(::jaeb::WhenFull::#variant) };
        }

        if let Some(order) = self.order {
            chain = quote! { #chain.with_order(#order) };
        }

        chain
    }
}

// ── Signature helpers ────────────────────────────────────────────────────────

/// Shared checks for `macro_name` (e.g. `#[handler]`): a free function with at least one
/// parameter (`params_hint` completes "function must have ..."), an explicit return type,
/// and no type or const generics (lifetimes are fine).
pub fn check_signature(sig: &Signature, macro_name: &str, params_hint: &str) -> syn::Result<()> {
    if sig.inputs.first().is_some_and(|arg| matches!(arg, FnArg::Receiver(_))) {
        return Err(syn::Error::new_spanned(
            sig,
            format!("{macro_name} can only be applied to free functions, not methods"),
        ));
    }
    if sig.inputs.is_empty() {
        return Err(syn::Error::new_spanned(sig, format!("{macro_name} function must have {params_hint}")));
    }
    if matches!(sig.output, ReturnType::Default) {
        return Err(syn::Error::new_spanned(
            sig,
            format!("{macro_name} function must have an explicit return type (-> HandlerResult)"),
        ));
    }
    if let Some(param) = sig.generics.params.iter().find(|p| !matches!(p, GenericParam::Lifetime(_))) {
        return Err(syn::Error::new_spanned(
            param,
            format!("{macro_name} functions cannot have type or const generic parameters; write one function per concrete type"),
        ));
    }
    Ok(())
}

/// The event type `E` of the first parameter `event: &E`; `expected` (e.g. "`event: &EventType`")
/// completes the error message. Expects a signature already checked by [`check_signature`].
pub fn extract_event_type<'a>(sig: &'a Signature, expected: &str) -> syn::Result<&'a Type> {
    let Some(FnArg::Typed(event_pat_ty)) = sig.inputs.first() else {
        return Err(syn::Error::new_spanned(&sig.inputs, "first parameter must be the event (not `self`)"));
    };
    extract_ref_type(&event_pat_ty.ty)
        .ok_or_else(|| syn::Error::new_spanned(&event_pat_ty.ty, format!("event parameter must be a reference: {expected}")))
}

/// Parse the injected parameters after the event with `parse` (e.g. `Dep<T>`, `Component<T>`).
///
/// Returns `(params, bus_pos)`. `bus_pos` is the index among `params` where the (single)
/// `&EventBus` parameter sits, so the call keeps the declared argument order.
/// `context` (e.g. "handler") completes the `self`-parameter error.
pub fn parse_injected_params<T>(
    inputs: &Punctuated<FnArg, Token![,]>,
    context: &str,
    parse: impl Fn(&PatType) -> syn::Result<T>,
) -> syn::Result<(Vec<T>, Option<usize>)> {
    let mut params = Vec::new();
    let mut bus_pos = None;

    for arg in inputs.iter().skip(1) {
        let FnArg::Typed(pat_ty) = arg else {
            return Err(syn::Error::new_spanned(arg, format!("unexpected `self` parameter in {context}")));
        };

        if is_event_bus_ref_type(&pat_ty.ty) {
            if bus_pos.is_some() {
                return Err(syn::Error::new_spanned(arg, "only one `&EventBus` parameter is allowed"));
            }
            bus_pos = Some(params.len());
            continue;
        }

        params.push(parse(pat_ty)?);
    }

    Ok((params, bus_pos))
}

/// `EventHandler<E>` (async) or `SyncEventHandler<E>` impl on `self_ty` that calls `fn_ident`
/// with the event, then `args` (injected values), with the bus inserted at `bus_pos`.
/// `attrs` supplies the listener name (defaulting to the function name) and the `condition`.
pub fn gen_handler_impl(
    is_async: bool,
    self_ty: impl ToTokens,
    event_ty: &Type,
    fn_ident: &syn::Ident,
    mut args: Vec<TokenStream>,
    attrs: &PolicyAttrs,
    bus_pos: Option<usize>,
) -> TokenStream {
    // `__jaeb_*` names: plain `event`/`bus` would shadow a user function with that name.
    if let Some(pos) = bus_pos {
        args.insert(pos, quote! { __jaeb_bus });
    }
    let fn_name = syn::ext::IdentExt::unraw(fn_ident).to_string();
    let name_method = gen_name_method(attrs.listener_name(&fn_name));
    // Spanned at the attribute value, so a predicate with the wrong signature is reported there.
    let condition_method = attrs.condition.as_ref().map(|path| {
        quote_spanned! {path.span()=>
            fn condition(&self, __jaeb_event: &#event_ty) -> ::core::primitive::bool {
                #path(__jaeb_event)
            }
        }
    });
    // `fn_ident` carries the user's return-type span, so a non-`HandlerResult` return type is reported there.
    let (trait_name, asyncness, call) = if is_async {
        (
            quote! { EventHandler },
            quote! { async },
            quote_spanned! {fn_ident.span()=> #fn_ident(__jaeb_event #(, #args)*).await },
        )
    } else {
        (
            quote! { SyncEventHandler },
            quote! {},
            quote_spanned! {fn_ident.span()=> #fn_ident(__jaeb_event #(, #args)*) },
        )
    };
    quote! {
        impl ::jaeb::#trait_name<#event_ty> for #self_ty {
            #asyncness fn handle(&self, __jaeb_event: &#event_ty, __jaeb_bus: &::jaeb::EventBus) -> ::jaeb::HandlerResult {
                #call
            }
            #name_method
            #condition_method
        }
    }
}

/// Re-emit the user's function next to the error, so its uses don't add "cannot find function" noise.
pub fn error_with_fn(func: &syn::ItemFn, err: &syn::Error) -> TokenStream {
    let err = err.to_compile_error();
    quote! { #[allow(dead_code)] #func #err }
}

/// The `fn name()` override for generated handler trait impls (absolute paths only).
fn gen_name_method(name: Option<&str>) -> TokenStream {
    // `None` (`name = ""`): explicitly unnamed, not the generated struct's type name.
    let value = match name {
        Some(n) => quote! { ::core::option::Option::Some(#n) },
        None => quote! { ::core::option::Option::None },
    };
    quote! {
        fn name(&self) -> ::core::option::Option<&'static str> {
            #value
        }
    }
}

/// Rewrite each `Wrapper<T>` parameter (after the event) of `func` to `wrapper_path<&T>`, so the
/// generated handler lends its build-time value by reference instead of cloning it per event.
pub fn borrow_wrapper_params(func: &mut syn::ItemFn, wrapper: &str, wrapper_path: TokenStream) {
    for arg in func.sig.inputs.iter_mut().skip(1) {
        if let FnArg::Typed(pat_ty) = arg
            && let Some(inner) = extract_wrapper_inner_type(&pat_ty.ty, wrapper)
        {
            *pat_ty.ty = syn::parse_quote! { #wrapper_path<&#inner> };
        }
    }
}

/// Extract `T` from `Wrapper<T>`, where `wrapper` is the last path segment (`Dep`, `Component`).
pub fn extract_wrapper_inner_type(ty: &Type, wrapper: &str) -> Option<Type> {
    if let Type::Path(type_path) = ty
        && let Some(seg) = type_path.path.segments.last()
        && seg.ident == wrapper
        && let syn::PathArguments::AngleBracketed(args) = &seg.arguments
        && args.args.len() == 1
        && let syn::GenericArgument::Type(inner) = &args.args[0]
    {
        return Some(inner.clone());
    }
    None
}

/// Extract `T` from `&T` (immutable references only).
fn extract_ref_type(ty: &Type) -> Option<&Type> {
    if let Type::Reference(syn::TypeReference { elem, mutability, .. }) = ty
        && mutability.is_none()
    {
        return Some(elem.as_ref());
    }
    None
}

fn last_segment_is(ty: &Type, name: &str) -> bool {
    if let Type::Path(type_path) = ty
        && let Some(seg) = type_path.path.segments.last()
    {
        return seg.ident == name;
    }
    false
}

/// Check if the type's last path segment is `DeadLetter`.
pub fn is_dead_letter_type(ty: &Type) -> bool {
    last_segment_is(ty, "DeadLetter")
}

/// `fn_ident` re-spanned at the function's return type. Generated code calls the user function
/// through it, so the compiler (not a spelling check) verifies the type is `HandlerResult`
/// (aliases and `Result<(), HandlerError>` included) and reports a mismatch at the return type.
pub fn call_ident_at_return_type(fn_ident: &syn::Ident, output: &syn::ReturnType) -> syn::Ident {
    match output {
        syn::ReturnType::Type(_, ty) => {
            // `set_span` (not `Ident::new`) keeps raw identifiers like `r#type` valid.
            let mut ident = fn_ident.clone();
            ident.set_span(ty.span());
            ident
        }
        syn::ReturnType::Default => fn_ident.clone(),
    }
}

/// Check if a type is `&EventBus` (an immutable reference to `EventBus`).
fn is_event_bus_ref_type(ty: &Type) -> bool {
    extract_ref_type(ty).is_some_and(|inner| last_segment_is(inner, "EventBus"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use syn::parse_str;

    #[test]
    fn call_ident_keeps_raw_identifiers() {
        let func: syn::ItemFn = parse_str("fn r#type(e: &Ping) -> HandlerResult { Ok(()) }").expect("parse fn");
        let ident = call_ident_at_return_type(&func.sig.ident, &func.sig.output);
        assert_eq!(ident.to_string(), "r#type");
    }

    fn parse_attrs(input: &str) -> syn::Result<PolicyAttrs> {
        parse_str::<PolicyAttrs>(input)
    }

    fn parse_err(input: &str) -> String {
        parse_attrs(input).expect_err("should fail").to_string()
    }

    #[test]
    fn parse_empty_attrs() {
        let attrs = parse_attrs("").expect("should parse");
        assert!(attrs.retries.is_none());
        assert!(attrs.retry_strategy.is_none());
        assert!(attrs.retry_base_ms.is_none());
        assert!(attrs.retry_max_ms.is_none());
        assert!(attrs.dead_letter.is_none());
        assert!(attrs.order.is_none());
        assert!(attrs.name.is_none());
        assert!(attrs.reject_subscription_policy("x").is_ok());
    }

    #[test]
    fn parse_name_attr() {
        let attrs = parse_attrs(r#"name = "custom""#).expect("should parse");
        assert_eq!(attrs.listener_name("f"), Some("custom"));
    }

    #[test]
    fn parse_name_empty_string_opts_out() {
        let attrs = parse_attrs(r#"name = """#).expect("should parse");
        assert_eq!(attrs.name.as_deref(), Some(""));
        assert_eq!(attrs.listener_name("f"), None);
        assert_eq!(parse_attrs("").expect("should parse").listener_name("f"), Some("f"));
    }

    #[test]
    fn parse_name_with_retry_attrs() {
        let attrs = parse_attrs(r#"name = "x", retries = 3, dead_letter = true"#).expect("should parse");
        assert_eq!(attrs.name.as_deref(), Some("x"));
        assert_eq!(attrs.retries, Some(3));
        assert_eq!(attrs.dead_letter, Some(true));
    }

    #[test]
    fn parse_order_positive_and_negative() {
        assert_eq!(parse_attrs("order = 10").expect("should parse").order, Some(10));
        assert_eq!(parse_attrs("order = -3").expect("should parse").order, Some(-3));
        let min = parse_attrs(r#"order = -2147483648, name = "x""#).expect("should parse");
        assert_eq!(min.order, Some(i32::MIN));
        assert!(parse_err(r#"order = -2147483649, name = "x""#).contains("too large"));
    }

    #[test]
    fn parse_reject_duplicate_name() {
        assert!(parse_err(r#"name = "a", name = "b""#).contains("duplicate attribute `name`"));
    }

    #[test]
    fn parse_reject_non_string_name() {
        assert!(parse_err("name = 42").contains("expected string literal"));
    }

    #[test]
    fn reject_subscription_policy_allows_name_and_names_the_offender() {
        assert!(
            parse_attrs(r#"name = "x""#)
                .expect("should parse")
                .reject_subscription_policy("x")
                .is_ok()
        );
        let attrs = parse_attrs(r#"order = 1, retries = 2"#).expect("should parse");
        assert!(
            attrs
                .reject_subscription_policy_except("x", &["order"])
                .expect_err("retries rejected")
                .to_string()
                .contains("`retries`")
        );
        let err = parse_attrs(r#"name = "x", order = 1"#)
            .expect("should parse")
            .reject_subscription_policy("dead-letter handlers");
        assert!(
            err.expect_err("order rejected")
                .to_string()
                .contains("`order` is not supported on dead-letter handlers")
        );
    }

    #[test]
    fn parse_all_retry_strategies() {
        for strategy in &["fixed", "exponential", "exponential_jitter"] {
            let max = if *strategy == "fixed" { "" } else { ", retry_max_ms = 2" };
            let input = format!(r#"retries = 1, retry_strategy = "{strategy}", retry_base_ms = 1{max}"#);
            let attrs = parse_attrs(&input).expect("should parse");
            assert_eq!(attrs.retry_strategy.as_deref(), Some(*strategy));
        }
    }

    #[test]
    fn parse_reject_unknown_attr() {
        let err = parse_err("priority = 1");
        assert!(err.contains("unknown attribute `priority`"));
        assert!(err.contains("order"));
    }

    #[test]
    fn parse_reject_unknown_retry_strategy() {
        assert!(parse_err(r#"retry_strategy = "unknown""#).contains("expected one of"));
    }

    #[test]
    fn parse_full_retry_config() {
        let attrs = parse_attrs(r#"retries = 5, retry_strategy = "fixed", retry_base_ms = 200, dead_letter = false"#).expect("should parse");
        assert_eq!(attrs.retries, Some(5));
        assert_eq!(attrs.dead_letter, Some(false));
        assert_eq!(attrs.retry_base_ms, Some(200));
        assert_eq!(attrs.retry_strategy.as_deref(), Some("fixed"));
        assert!(attrs.reject_subscription_policy("x").is_err());
    }

    #[test]
    fn parse_exponential_config() {
        let attrs = parse_attrs(r#"retries = 3, retry_strategy = "exponential", retry_base_ms = 50, retry_max_ms = 5000"#).expect("should parse");
        assert_eq!(attrs.retries, Some(3));
        assert_eq!(attrs.retry_strategy.as_deref(), Some("exponential"));
        assert_eq!(attrs.retry_base_ms, Some(50));
        assert_eq!(attrs.retry_max_ms, Some(5000));
    }

    #[test]
    fn parse_reject_duplicate_retries() {
        assert!(parse_err("retries = 1, retries = 2").contains("duplicate attribute `retries`"));
    }

    #[test]
    fn parse_reject_non_int_order() {
        assert!(parse_err(r#"order = "high""#).contains("expected integer"));
        assert!(parse_err(r#"order = -"high""#).contains("expected integer"));
    }

    #[test]
    fn validate_retry_combinations() {
        assert!(parse_err("retries = 1, retry_base_ms = 100").contains("require `retry_strategy`"));
        assert!(parse_err(r#"retries = 1, retry_strategy = "fixed""#).contains("requires `retry_base_ms`"));
        assert!(parse_err(r#"retries = 1, retry_strategy = "exponential", retry_base_ms = 1"#).contains("requires both"));
        assert!(parse_err(r#"retry_strategy = "fixed", retry_base_ms = 1"#).contains("without `retries`"));
        assert!(parse_err(r#"retries = 1, retry_strategy = "fixed", retry_base_ms = 1, retry_max_ms = 5"#).contains("`retry_max_ms` has no effect"));
        assert!(parse_err(r#"retries = 1, retry_strategy = "exponential", retry_base_ms = 0, retry_max_ms = 5"#).contains("greater than zero"));
        assert!(
            parse_err(r#"retries = 1, retry_strategy = "exponential_jitter", retry_base_ms = 50, retry_max_ms = 5"#)
                .contains("must be >= `retry_base_ms`")
        );
        assert!(parse_attrs(r#"retries = 1, retry_strategy = "exponential", retry_base_ms = 5, retry_max_ms = 5"#).is_ok());
    }

    #[test]
    fn max_concurrent_parses_and_rejects_zero_and_sync() {
        let attrs = parse_attrs("max_concurrent = 4").expect("should parse");
        assert_eq!(attrs.max_concurrent, Some(4));
        assert!(attrs.gen_subscription_policy().to_string().contains("with_max_concurrent (4usize)"));
        assert!(attrs.reject_async_only_on_sync().is_err());
        assert!(parse_err("max_concurrent = 0").contains("`max_concurrent` must be greater than zero"));
    }

    #[test]
    fn when_full_parses_and_validates() {
        let attrs = parse_attrs(r#"max_concurrent = 1, when_full = "drop""#).expect("should parse");
        assert!(
            attrs
                .gen_subscription_policy()
                .to_string()
                .contains("with_when_full (:: jaeb :: WhenFull :: Drop)")
        );
        let attrs = parse_attrs(r#"max_concurrent = 1, when_full = "wait""#).expect("should parse");
        assert!(
            attrs
                .gen_subscription_policy()
                .to_string()
                .contains("with_when_full (:: jaeb :: WhenFull :: Wait)")
        );
        assert!(
            attrs
                .reject_async_only_on_sync()
                .expect_err("sync")
                .to_string()
                .contains("`when_full` has no effect on sync")
        );
        assert!(parse_err(r#"when_full = "drop""#).contains("without `max_concurrent`"));
        assert!(parse_err(r#"max_concurrent = 1, when_full = "block""#).contains(r#"expected one of: "wait", "drop""#));
    }

    #[test]
    fn parse_reject_zero_timeout() {
        assert!(parse_err("timeout_ms = 0").contains("`timeout_ms` must be greater than zero"));
    }

    #[test]
    fn name_method_uses_absolute_paths() {
        let tokens = gen_name_method(None).to_string();
        assert!(tokens.contains(":: core :: option :: Option :: None"), "{tokens}");
        let tokens = gen_name_method(Some("x")).to_string();
        assert!(tokens.contains(":: core :: option :: Option :: Some (\"x\")"), "{tokens}");
    }

    #[test]
    fn signature_rejects_type_and_const_generics() {
        let sig = |src: &str| parse_str::<syn::ItemFn>(src).expect("parse fn").sig;
        assert!(check_signature(&sig("fn f<'a>(e: &'a E) -> R { x }"), "#[m]", "").is_ok());
        for src in ["fn f<T>(e: &E) -> R { x }", "fn f<const N: usize>(e: &E) -> R { x }"] {
            let err = check_signature(&sig(src), "#[m]", "").expect_err("generic").to_string();
            assert!(err.contains("cannot have type or const generic"), "{err}");
        }
    }

    #[test]
    fn parse_retry_if() {
        let attrs = parse_attrs("retries = 2, retry_if = crate::is_transient").expect("should parse");
        assert!(attrs.reject_subscription_policy("x").is_err());
        let tokens = attrs.gen_subscription_policy().to_string();
        assert!(tokens.contains("with_retry_if (crate :: is_transient)"), "{tokens}");
        assert!(parse_err("retry_if = is_transient").contains("without `retries` > 0"));
        assert!(parse_err("retries = 0, retry_if = is_transient").contains("without `retries` > 0"));
        assert!(parse_err(r#"retries = 0, retry_strategy = "fixed", retry_base_ms = 5"#).contains("without `retries` > 0"));
        assert!(parse_err(r#"retries = 1, retry_if = "f""#).contains("expected a path"));
    }

    #[test]
    fn parse_condition() {
        let attrs = parse_attrs("condition = crate::is_large").expect("should parse");
        assert!(attrs.reject_subscription_policy("x").is_err());
        assert!(attrs.reject_async_only_on_sync().is_ok());
        assert_eq!(attrs.condition.expect("condition").to_string(), "crate :: is_large");
        assert!(parse_err(r#"condition = "f""#).contains("expected a path"));
        assert!(parse_err("condition = a, condition = b").contains("duplicate attribute `condition`"));
    }

    #[test]
    fn policy_starts_from_default() {
        let attrs = parse_attrs("order = -2").expect("should parse");
        let tokens = attrs.gen_subscription_policy().to_string();
        assert!(tokens.starts_with(":: jaeb :: SubscriptionPolicy :: default ()"), "{tokens}");
        assert!(tokens.contains("with_order (- 2i32)"), "{tokens}");
    }
}
