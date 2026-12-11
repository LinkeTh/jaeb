//! Proc macros for `jaeb` handler generation and registration.
//!
//! **Deprecated since 0.8.0**: `#[handler]` and `#[dead_letter_handler]` will be removed before 1.0. Implement
//! `EventHandler` / `SyncEventHandler` (or use a closure) and subscribe it with `EventBus::subscribe_with_policy`, or
//! register a `HandlerDescriptor` via `EventBusBuilder::handler`; see
//! [Migrating from the standalone macros](https://github.com/LinkeTh/jaeb/blob/main/USAGE.md#migrating-from-the-standalone-macros).
//! summer-rs users keep `#[event_listener]` (crate `summer-jaeb`), which is not deprecated.

mod codegen;
mod validate;

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{ItemFn, parse_macro_input};

use codegen::{
    borrow_dep_params, gen_dead_letter_descriptor_impl, gen_handler_descriptor_impl, gen_handler_impl, gen_resolved_struct, handler_struct_ident,
    resolved_struct_ident,
};
use jaeb_macro_support::{PolicyAttrs, call_ident_at_return_type, check_signature, extract_event_type, is_dead_letter_type};
use validate::parse_dep_params;

/// Marks a free function as a jaeb event handler and generates a companion
/// handler struct that implements `HandlerDescriptor`.
///
/// **Deprecated**: will be removed before 1.0; see the crate docs for the replacement.
///
/// The macro keeps the function as written (callable under its own name, e.g. from
/// unit tests) and emits a struct named after it in PascalCase plus `Handler`
/// (`fn on_order` → `OnOrderHandler`). Register that struct with the builder.
///
/// # Async handler
///
/// ```rust,ignore
/// #[handler]
/// async fn on_order(event: &OrderPlaced) -> HandlerResult {
///     Ok(())
/// }
///
/// let bus = EventBus::builder()
///     .handler(OnOrderHandler)   // the generated <PascalCase>Handler struct
///     .build()?;
/// ```
///
/// # Sync handler
///
/// ```rust,ignore
/// #[handler]
/// fn audit(event: &OrderPlaced) -> HandlerResult {
///     Ok(())
/// }
///
/// let bus = EventBus::builder()
///     .handler(AuditHandler)
///     .build()?;
/// ```
///
/// # Policy attributes
///
/// Unset attributes keep `SubscriptionPolicy::default()`. `order` follows Spring
/// `@Order`: lower runs first (default 0). `retry_if = path::to_fn` names a
/// `fn(&(dyn Error + Send + Sync)) -> bool` that decides per error whether to
/// retry (requires `retries`). `timeout_ms = N` (async only) overrides the bus
/// `handler_timeout` for this listener. `max_concurrent = N` (async only) limits
/// this listener to `N` invocations queued or running; while it is full `publish` waits for a slot, or
/// drops the event for this listener with `when_full = "drop"` (`when_full = "wait" | "drop"` needs `max_concurrent`).
/// `condition = path::to_fn` names a `fn(&EventType) -> bool`; the handler skips
/// events for which it returns `false` (sync and async; see `EventHandler::condition`).
///
/// `retry_strategy` is one of `"fixed"` (needs `retry_base_ms`), `"exponential"`
/// or `"exponential_jitter"` (both need `retry_base_ms` and `retry_max_ms`); all
/// retry attributes require `retries`. Without `retry_strategy`, retries wait 100 ms.
///
/// The return type must be written out; the compiler checks it, so aliases of
/// `HandlerResult` (e.g. `Result<(), HandlerError>`) work.
///
/// The generated struct has the function's visibility: make the function
/// `pub(crate)` to register its handler from another module of the same crate,
/// or `pub` (with public event types) to register it from `main.rs` or `tests/`
/// next to a library, which are separate crates. Plain `pub` warns when the
/// event type is private.
///
/// ```rust,ignore
/// #[handler(retries = 3, retry_strategy = "fixed", retry_base_ms = 100, dead_letter = true, order = -1)]
/// async fn flaky(event: &OrderPlaced) -> HandlerResult {
///     Ok(())
/// }
///
/// let bus = EventBus::builder()
///     .handler(FlakyHandler)
///     .build()?;
/// ```
///
/// # Dependency injection with `Dep<T>`
///
/// Handlers can declare `Dep<T>` parameters (position 1 and onward) to receive
/// dependencies resolved from the `Deps`
/// container at build time. Each `T` must be `Clone`: it is cloned once out of
/// `Deps` when the bus is built, then lent to the handler by reference on every
/// event (no per-event clone).
///
/// Two syntax forms are supported:
/// - `Dep(name): Dep<T>` (recommended) — destructured; `name` binds to `&T`.
/// - `name: Dep<T>` — plain identifier; `name` is a `Dep<&T>` wrapper
///   (access the inner `&T` via `name.0` or deref).
///
/// Either way the function's parameter is rewritten to `Dep<&T>`, so a direct
/// call passes a borrow: `process_order(&event, Dep(&db))`.
///
/// ```rust,ignore
/// #[handler]
/// async fn process_order(event: &OrderPlaced, Dep(db): Dep<Arc<DbPool>>) -> HandlerResult {
///     db.save(event).await?;
///     Ok(())
/// }
///
/// let bus = EventBus::builder()
///     .handler(ProcessOrderHandler)
///     .deps(Deps::new().insert(Arc::new(db_pool)))
///     .build()?;
/// ```
///
/// A missing dependency causes `build()` to return
/// `ConfigError::MissingDependency`.
///
/// # Publishing follow-up events
///
/// Declare one `bus: &EventBus` parameter (anywhere after the event) to get the
/// bus that dispatched the event:
///
/// ```rust,ignore
/// #[handler]
/// async fn ship(event: &OrderPlaced, bus: &EventBus, Dep(db): Dep<Arc<DbPool>>) -> HandlerResult {
///     bus.publish(OrderShipped { id: event.id }).await?;
///     Ok(())
/// }
/// ```
///
/// Sync handlers cannot `.await`; use `bus.publish_detached(..)` there.
///
/// # Dead-letter handlers
///
/// Handlers for `DeadLetter` events **must** use
/// [`#[dead_letter_handler]`](dead_letter_handler) instead. Using `#[handler]`
/// on a function that takes `&DeadLetter` is a compile-time error.
#[deprecated(
    since = "0.8.0",
    note = "`#[handler]` / `#[dead_letter_handler]` are deprecated and will be removed before 1.0: subscribe with `EventBus::subscribe_with_policy` / `EventBusBuilder::handler` and a `SubscriptionPolicy`, see USAGE.md#migrating-from-the-standalone-macros"
)]
#[proc_macro_attribute]
pub fn handler(attr: TokenStream, item: TokenStream) -> TokenStream {
    let func = parse_macro_input!(item as ItemFn);
    let attrs = match syn::parse::<PolicyAttrs>(attr) {
        Ok(attrs) => attrs,
        Err(err) => return error_with_fn(&func, &err),
    };

    match expand_handler(attrs, func.clone()) {
        Ok(tokens) => tokens.into(),
        Err(err) => error_with_fn(&func, &err),
    }
}

/// Marks a free function as a jaeb dead-letter handler and generates a
/// companion handler struct that implements
/// `DeadLetterDescriptor`.
///
/// **Deprecated**: will be removed before 1.0; subscribe a `SyncEventHandler<DeadLetter>` with
/// `EventBus::subscribe_dead_letters` instead.
///
/// The function may be sync or `async` (it then implements `SyncEventHandler<DeadLetter>`
/// or `EventHandler<DeadLetter>`) and takes `&DeadLetter` as its first
/// parameter. Async ones are awaited inside the failing listener's task, in `order`
/// with the other dead-letter listeners. Subscription-policy attributes (`retries`, `retry_strategy`,
/// etc.) are not supported; only `name = ".."` is accepted.
///
/// The macro keeps the function as written (callable under its own name, e.g. from
/// unit tests) and emits a struct named after it in PascalCase plus `Handler`
/// (`fn on_order` → `OnOrderHandler`). Register that struct with the builder.
///
/// ```rust,ignore
/// #[dead_letter_handler]
/// fn on_dead_letter(event: &DeadLetter) -> HandlerResult {
///     eprintln!("dead letter: {:?}", event.event.name());
///     Ok(())
/// }
///
/// let bus = EventBus::builder()
///     .dead_letter(OnDeadLetterHandler)   // the generated <PascalCase>Handler struct
///     .build()?;
/// ```
///
/// # Dependency injection with `Dep<T>`
///
/// Like `#[handler]`, dead-letter handlers can declare `Dep<T>`
/// parameters to receive build-time dependencies:
///
/// ```rust,ignore
/// #[dead_letter_handler]
/// fn log_dead_letter(event: &DeadLetter, Dep(log): Dep<Arc<AuditLog>>) -> HandlerResult {
///     log.record(event);
///     Ok(())
/// }
/// ```
#[deprecated(
    since = "0.8.0",
    note = "`#[handler]` / `#[dead_letter_handler]` are deprecated and will be removed before 1.0: subscribe with `EventBus::subscribe_with_policy` / `EventBusBuilder::handler` and a `SubscriptionPolicy`, see USAGE.md#migrating-from-the-standalone-macros"
)]
#[proc_macro_attribute]
pub fn dead_letter_handler(attr: TokenStream, item: TokenStream) -> TokenStream {
    let func = parse_macro_input!(item as ItemFn);
    let attrs = match syn::parse::<PolicyAttrs>(attr) {
        Ok(attrs) => attrs,
        Err(err) => return error_with_fn(&func, &err),
    };

    match expand_dead_letter_handler(attrs, func.clone()) {
        Ok(tokens) => tokens.into(),
        Err(err) => error_with_fn(&func, &err),
    }
}

fn error_with_fn(func: &ItemFn, err: &syn::Error) -> TokenStream {
    jaeb_macro_support::error_with_fn(func, err).into()
}

fn expand_handler(attrs: PolicyAttrs, func: ItemFn) -> syn::Result<TokenStream2> {
    check_signature(&func.sig, "#[handler]", "at least one parameter (the event)")?;

    let is_async = func.sig.asyncness.is_some();
    let fn_name = &func.sig.ident;

    let event_ty = extract_event_type(&func.sig, "`event: &EventType`")?;

    if is_dead_letter_type(event_ty) {
        return Err(syn::Error::new_spanned(
            &func.sig,
            "use `#[dead_letter_handler]` for DeadLetter handlers — `#[handler]` cannot be used with `&DeadLetter`",
        ));
    }

    if !is_async {
        attrs.reject_async_only_on_sync()?;
    }

    // Parse optional Dep<T> parameters (position 1+).
    let (dep_params, bus_pos) = parse_dep_params(&func.sig.inputs)?;
    let has_deps = !dep_params.is_empty();

    let handler_ident = handler_struct_ident(fn_name)?;
    // The struct matches the function's visibility; the function stays callable under its own name.
    let vis = &func.vis;
    let mut inner_func = func.clone();

    // With deps, a private `__FooResolved` struct holds them and is the registered handler.
    let resolved_ident = resolved_struct_ident(fn_name);
    let (handler_ty, resolved_struct) = if has_deps {
        borrow_dep_params(&mut inner_func);
        (&resolved_ident, gen_resolved_struct(&resolved_ident, &dep_params))
    } else {
        (&handler_ident, quote! {})
    };
    let call_ident = call_ident_at_return_type(fn_name, &func.sig.output);
    let handler_impl = gen_handler_impl(is_async, handler_ty, event_ty, &call_ident, &dep_params, &attrs, bus_pos);
    let descriptor_impl = gen_handler_descriptor_impl(&handler_ident, handler_ty, event_ty, &attrs, &dep_params);

    Ok(quote! {
        #inner_func

        #resolved_struct

        #[doc = ::core::concat!("Generated descriptor for [`", ::core::stringify!(#fn_name), "`]; register it with the `EventBus` builder.")]
        #vis struct #handler_ident;

        #handler_impl

        #descriptor_impl
    })
}

fn expand_dead_letter_handler(attrs: PolicyAttrs, func: ItemFn) -> syn::Result<TokenStream2> {
    check_signature(&func.sig, "#[dead_letter_handler]", "one parameter: `event: &DeadLetter`")?;

    attrs.reject_subscription_policy("dead-letter handlers")?;

    let fn_name = &func.sig.ident;

    let event_ty = extract_event_type(&func.sig, "`event: &DeadLetter`")?;

    if !is_dead_letter_type(event_ty) {
        return Err(syn::Error::new_spanned(
            event_ty,
            "#[dead_letter_handler] first parameter must be `&DeadLetter`",
        ));
    }

    // Parse optional Dep<T> parameters (position 1+).
    let (dep_params, bus_pos) = parse_dep_params(&func.sig.inputs)?;
    let has_deps = !dep_params.is_empty();

    if bus_pos.is_some() {
        return Err(syn::Error::new_spanned(
            &func.sig,
            "#[dead_letter_handler] functions cannot declare a `bus: &EventBus` parameter — dead-letter handlers run in a controlled re-publish context and bus access is intentionally restricted",
        ));
    }

    let handler_ident = handler_struct_ident(fn_name)?;
    // The struct matches the function's visibility; the function stays callable under its own name.
    let vis = &func.vis;
    let mut inner_func = func.clone();

    let resolved_ident = resolved_struct_ident(fn_name);
    let (handler_ty, resolved_struct) = if has_deps {
        borrow_dep_params(&mut inner_func);
        (&resolved_ident, gen_resolved_struct(&resolved_ident, &dep_params))
    } else {
        (&handler_ident, quote! {})
    };
    let call_ident = call_ident_at_return_type(fn_name, &func.sig.output);
    let handler_impl = gen_handler_impl(func.sig.asyncness.is_some(), handler_ty, event_ty, &call_ident, &dep_params, &attrs, None);
    let descriptor_impl = gen_dead_letter_descriptor_impl(&handler_ident, handler_ty, &dep_params);

    Ok(quote! {
        #inner_func

        #resolved_struct

        #[doc = ::core::concat!("Generated descriptor for [`", ::core::stringify!(#fn_name), "`]; register it with the `EventBus` builder.")]
        #vis struct #handler_ident;

        #handler_impl

        #descriptor_impl
    })
}
