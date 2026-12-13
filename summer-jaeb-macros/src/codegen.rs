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
/// The listener is the `__jaeb_handler` local the registrar builds (state resolved at register time).
/// `DeadLetter` listeners go through the same call: the bus forces their `dead_letter` off.
pub(crate) fn gen_subscribe_call(event_ty: &Type, attrs: &PolicyAttrs, fn_name_str: &str) -> TokenStream2 {
    let subscribe_msg = format!("summer-jaeb: failed to subscribe listener '{fn_name_str}'");
    let policy = attrs.gen_subscription_policy();
    quote! {
        let _sub = __jaeb_bus.subscribe_with_policy::<#event_ty, _, _>(__jaeb_handler, #policy)
            .expect(#subscribe_msg);
    }
}

// ── Struct generation ────────────────────────────────────────────────────────

/// Generate the structs: `__JaebListener` (one field per Component param, possibly none) and
/// `__JaebRegistrar` (stateless, submitted to inventory).
pub(crate) fn gen_structs(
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
