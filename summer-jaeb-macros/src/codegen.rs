//! Code generation for handler trait impls, subscribe calls, and inventory registration.

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::{Ident, Type};

use jaeb_macro_support::PolicyAttrs;

use crate::validate::StateParam;

// ── Handler trait implementation ─────────────────────────────────────────────

/// `EventHandler<E>`/`SyncEventHandler<E>` impl for `__JaebListener`. Generated names are
/// `__jaeb_*`/`__Jaeb*` so they cannot shadow user functions or types. Each state param is
/// lent as `Component(&self.field)` (the kept function's params are rewritten to `Component<&T>`).
pub(crate) fn gen_handler_impl(
    is_async: bool,
    event_ty: &Type,
    fn_name: &Ident,
    state_params: &[StateParam],
    attrs: &PolicyAttrs,
    bus_pos: Option<usize>,
) -> TokenStream2 {
    let args = state_params
        .iter()
        .map(|sp| {
            let name = &sp.name;
            quote! { ::summer::extractor::Component(&self.#name) }
        })
        .collect();
    jaeb_macro_support::gen_handler_impl(is_async, quote! { __JaebListener }, event_ty, fn_name, args, attrs, bus_pos)
}

// ── Subscribe call generation ────────────────────────────────────────────────

/// Generate the subscribe call for the registrar's `register` method.
pub(crate) fn gen_subscribe_call(event_ty: &Type, is_dead_letter: bool, attrs: &PolicyAttrs, fn_name_str: &str, has_state: bool) -> TokenStream2 {
    let handler_expr = if has_state {
        // State resolved at register-time, construct the listener with fields
        quote! { __jaeb_handler }
    } else {
        quote! { __JaebListener }
    };

    let subscribe_msg = format!("summer-jaeb: failed to subscribe listener '{fn_name_str}'");

    if is_dead_letter {
        // DeadLetter listeners always use subscribe_dead_letters (sync or async)
        quote! {
            let _sub = __jaeb_bus.subscribe_dead_letters(#handler_expr)
                .expect(#subscribe_msg);
        }
    } else {
        let policy = attrs.gen_subscription_policy();
        quote! {
            let _sub = __jaeb_bus.subscribe_with_policy::<#event_ty, _, _>(#handler_expr, #policy)
                .expect(#subscribe_msg);
        }
    }
}

// ── Struct generation ────────────────────────────────────────────────────────

/// Generate structs for stateless listeners (no Component params).
/// Single `__JaebListener` struct implements both the handler trait and `TypedListenerRegistrar`.
pub(crate) fn gen_stateless_structs(subscribe_call: &TokenStream2, handler_trait_impl: &TokenStream2) -> (TokenStream2, TokenStream2, TokenStream2) {
    let handler_struct = quote! {
        struct __JaebListener;

        #handler_trait_impl
    };

    let registrar_struct = quote! {
        impl ::summer_jaeb::_private::TypedListenerRegistrar for __JaebListener {
            fn register(&self, __jaeb_bus: &::jaeb::EventBus, _: &::summer::app::AppBuilder) {
                #subscribe_call
            }
        }
    };

    let inventory_submit = quote! {
        ::summer_jaeb::_private::inventory::submit! {
            &__JaebListener as &dyn ::summer_jaeb::_private::TypedListenerRegistrar
        }
    };

    // handler_struct already contains the trait impl, so handler_impl_in_const will be empty
    (handler_struct, registrar_struct, inventory_submit)
}

/// Generate structs for stateful listeners (with Component params).
/// Separate `__JaebListener` (with state fields) and `__JaebRegistrar` (stateless, submitted to inventory).
pub(crate) fn gen_stateful_structs(
    state_params: &[StateParam],
    fn_name_str: &str,
    subscribe_call: &TokenStream2,
) -> (TokenStream2, TokenStream2, TokenStream2) {
    let field_defs: Vec<TokenStream2> = state_params
        .iter()
        .map(|sp| {
            let name = &sp.name;
            let ty = &sp.inner_ty;
            quote! { #name: #ty }
        })
        .collect();

    // `__jaeb_*` locals: a plain `app`/`bus`/`handler` would capture a user path spliced
    // into the subscribe call (e.g. `retry_if = handler`).
    let field_inits: Vec<TokenStream2> = state_params
        .iter()
        .map(|sp| {
            let name = &sp.name;
            let ty = &sp.inner_ty;
            let err_msg = format!("summer-jaeb: missing component {} for listener '{}'", quote! { #ty }, fn_name_str);
            quote! {
                #name: ::summer::plugin::ComponentRegistry::get_component::<#ty>(__jaeb_app).expect(#err_msg)
            }
        })
        .collect();

    let handler_struct = quote! {
        struct __JaebListener {
            #(#field_defs,)*
        }
    };

    let registrar_struct = quote! {
        struct __JaebRegistrar;

        impl ::summer_jaeb::_private::TypedListenerRegistrar for __JaebRegistrar {
            fn register(&self, __jaeb_bus: &::jaeb::EventBus, __jaeb_app: &::summer::app::AppBuilder) {
                let __jaeb_handler = __JaebListener { #(#field_inits,)* };
                #subscribe_call
            }
        }
    };

    let inventory_submit = quote! {
        ::summer_jaeb::_private::inventory::submit! {
            &__JaebRegistrar as &dyn ::summer_jaeb::_private::TypedListenerRegistrar
        }
    };

    (handler_struct, registrar_struct, inventory_submit)
}
