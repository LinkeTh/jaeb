//! Proc macros for `summer-jaeb` event listener auto-registration.
//!
//! Provides the `#[event_listener]` attribute macro that generates:
//! - A handler struct implementing `EventHandler<E>` (async) or `SyncEventHandler<E>` (sync)
//! - A registrar struct implementing `summer_jaeb::_private::TypedListenerRegistrar`
//! - An `inventory::submit!` call for auto-collection by `SummerJaeb` plugin
//!
//! This crate is not intended for direct use — import `event_listener` from `summer_jaeb` instead.

mod codegen;
mod validate;

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::ext::IdentExt;
use syn::{ItemFn, parse_macro_input};

use codegen::{gen_handler_impl, gen_stateful_structs, gen_stateless_structs, gen_subscribe_call};
use jaeb_macro_support::{PolicyAttrs, borrow_wrapper_params, call_ident_at_return_type, check_signature, extract_event_type, is_dead_letter_type};
use validate::parse_state_params;

/// Marks a free function as an event listener that is auto-registered by the `SummerJaeb` plugin.
///
/// # Async listener (implements `EventHandler<E>`)
///
/// ```rust,ignore
/// #[event_listener]
/// async fn on_order_placed(event: &OrderPlacedEvent) -> HandlerResult {
///     info!(order_id = event.order_id, "order placed");
///     Ok(())
/// }
/// ```
///
/// # Sync listener (implements `SyncEventHandler<E>`)
///
/// ```rust,ignore
/// #[event_listener]
/// fn on_order_shipped(event: &OrderShippedEvent) -> HandlerResult {
///     info!(order_id = event.order_id, "order shipped");
///     Ok(())
/// }
/// ```
///
/// # With state injection
///
/// Each `Component<T>` is fetched from the app (and cloned) once at registration,
/// then lent to the listener by reference on every event (no per-event clone):
/// the function's parameter is rewritten to `Component<&T>`, so `db` binds to `&DbPool`
/// and a direct call passes a borrow: `on_order_placed(&event, Component(&db))`.
/// A body that needs an owned value (moving it into `tokio::spawn`, mutating it) clones it:
/// `let db = db.clone();`.
///
/// ```rust,ignore
/// #[event_listener]
/// async fn on_order_placed(event: &OrderPlacedEvent, Component(db): Component<DbPool>) -> HandlerResult {
///     db.save(&event).await?;
///     Ok(())
/// }
/// ```
///
/// # Failure policy attributes
///
/// Unset attributes keep `SubscriptionPolicy::default()`. `order` follows Spring
/// `@Order`: lower runs first (default 0). `timeout_ms = N` (async only)
/// overrides the bus `handler_timeout` for this listener. `max_concurrent = N`
/// (async only) limits this listener to `N` invocations queued or running; while it is full `publish`
/// waits for a slot, or drops the event with `when_full = "drop"` (`when_full = "wait" | "drop"` needs `max_concurrent`).
/// `condition = path::to_fn` names a `fn(&EventType) -> bool`; the listener skips
/// events for which it returns `false` (sync and async; rejected on `DeadLetter` listeners).
///
/// ```rust,ignore
/// // Fixed delay
/// #[event_listener(retries = 3, retry_strategy = "fixed", retry_base_ms = 100, dead_letter = true, order = -1)]
/// async fn flaky_handler(event: &SomeEvent) -> HandlerResult {
///     // ...
///     Ok(())
/// }
///
/// // Exponential back-off
/// #[event_listener(retries = 5, retry_strategy = "exponential", retry_base_ms = 50, retry_max_ms = 5000)]
/// async fn backoff_handler(event: &SomeEvent) -> HandlerResult {
///     // ...
///     Ok(())
/// }
///
/// // Exponential back-off with jitter
/// #[event_listener(retries = 5, retry_strategy = "exponential_jitter", retry_base_ms = 50, retry_max_ms = 5000)]
/// async fn jitter_handler(event: &SomeEvent) -> HandlerResult {
///     // ...
///     Ok(())
/// }
/// ```
///
/// # Dead letter listener
///
/// When the event type is `DeadLetter`, `subscribe_dead_letters()` is used automatically
/// to prevent infinite recursion. The listener may be sync or `async`; async ones are
/// awaited inside the failing listener's task, in order with the other dead-letter listeners.
///
/// ```rust,ignore
/// #[event_listener]
/// fn on_dead_letter(event: &DeadLetter) -> HandlerResult {
///     eprintln!("dead letter: {:?}", event);
///     Ok(())
/// }
/// ```
///
/// # Listener naming
///
/// By default the function name is used as the listener name (visible in traces,
/// dead-letter records, and `BusStats`). Override with `name = "..."` or opt
/// out with `name = ""`:
///
/// ```rust,ignore
/// #[event_listener(name = "order-processor")]
/// async fn handle_order(event: &OrderEvent) -> HandlerResult {
///     Ok(())
/// }
///
/// // Opt out — name() returns None
/// #[event_listener(name = "")]
/// async fn anonymous(event: &OrderEvent) -> HandlerResult {
///     Ok(())
/// }
/// ```
#[proc_macro_attribute]
pub fn event_listener(attr: TokenStream, item: TokenStream) -> TokenStream {
    let func = parse_macro_input!(item as ItemFn);
    let attrs = match syn::parse::<PolicyAttrs>(attr) {
        Ok(attrs) => attrs,
        Err(err) => return error_with_fn(&func, &err),
    };

    match expand_event_listener(attrs, func.clone()) {
        Ok(tokens) => tokens.into(),
        Err(err) => error_with_fn(&func, &err),
    }
}

fn expand_event_listener(attrs: PolicyAttrs, func: ItemFn) -> syn::Result<TokenStream2> {
    check_signature(&func.sig, "#[event_listener]", "at least one parameter (the event)")?;

    let is_async = func.sig.asyncness.is_some();
    let fn_name = &func.sig.ident;
    let fn_name_str = fn_name.unraw().to_string();

    let event_ty = extract_event_type(&func.sig, "`event: &EventType`")?;

    // Check if this is a DeadLetter listener (last path segment is "DeadLetter")
    let is_dead_letter = is_dead_letter_type(event_ty);

    // Subscription policy attributes are not supported on DeadLetter listeners
    // (subscribe_dead_letters hard-codes its own policy with dead_letter: false)
    if is_dead_letter {
        attrs.reject_subscription_policy("DeadLetter listeners")?;
    }

    if !is_dead_letter && !is_async {
        attrs.reject_async_only_on_sync()?;
    }

    // Parse remaining parameters as Component state
    let (state_params, bus_pos) = parse_state_params(&func.sig.inputs)?;
    let has_state = !state_params.is_empty();

    if is_dead_letter && bus_pos.is_some() {
        return Err(syn::Error::new_spanned(
            &func.sig,
            "DeadLetter listeners cannot declare a `bus: &EventBus` parameter",
        ));
    }

    // Build the generated code
    let call_ident = call_ident_at_return_type(fn_name, &func.sig.output);
    // Listener name: the `name` attribute, else the function name; `name = ""` opts out.
    let handler_trait_impl = gen_handler_impl(is_async, event_ty, &call_ident, &state_params, &attrs, bus_pos);

    let subscribe_call = gen_subscribe_call(event_ty, is_dead_letter, &attrs, &fn_name_str, has_state);

    let (handler_struct, registrar_struct, inventory_submit) = if has_state {
        gen_stateful_structs(&state_params, &fn_name_str, &subscribe_call)
    } else {
        gen_stateless_structs(&subscribe_call, &handler_trait_impl)
    };

    // For stateful, handler_trait_impl is separate from registrar
    let handler_impl_in_const = if has_state {
        handler_trait_impl
    } else {
        // Already included in gen_stateless_structs
        quote! {}
    };

    // `Component<T>` params become `Component<&T>`: the listener lends its fields instead of cloning per event.
    let mut func = func;
    borrow_wrapper_params(&mut func, "Component", quote! { ::summer::extractor::Component });

    Ok(quote! {
        #[allow(dead_code)]
        #func

        const _: () = {
            #handler_struct
            #handler_impl_in_const
            #registrar_struct
            #inventory_submit
        };
    })
}

fn error_with_fn(func: &ItemFn, err: &syn::Error) -> TokenStream {
    jaeb_macro_support::error_with_fn(func, err).into()
}
