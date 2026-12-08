//! Validation and extraction helpers for event listener function signatures.

use syn::punctuated::Punctuated;
use syn::{FnArg, Ident, Pat, PatType, Token, Type};

use jaeb_macro_support::{extract_wrapper_inner_type, parse_injected_params};

/// A `Component(name): Component<Type>` parameter extracted from the function signature.
pub(crate) struct StateParam {
    /// The binding name (e.g. `db` from `Component(db): Component<DbPool>`)
    pub name: Ident,
    /// The inner type (e.g. `DbPool`)
    pub inner_ty: Type,
}

/// Parse `Component(name): Component<Type>` parameters from position 1 onwards.
///
/// Returns `(state_params, bus_pos)`. `bus_pos` is the index among the state
/// arguments where the (single) `&EventBus` parameter sits, so the call keeps the
/// declared argument order.
pub(crate) fn parse_state_params(inputs: &Punctuated<FnArg, Token![,]>) -> syn::Result<(Vec<StateParam>, Option<usize>)> {
    parse_injected_params(inputs, "event listener", parse_component_param)
}

/// Parse a single `Component(name): Component<Type>` parameter.
fn parse_component_param(pat_ty: &PatType) -> syn::Result<StateParam> {
    // Extract the binding name from the pattern `Component(name)`
    let name = extract_tuple_struct_binding(&pat_ty.pat).ok_or_else(|| {
        syn::Error::new_spanned(
            &pat_ty.pat,
            "state parameter must use `Component(name): Component<Type>` syntax (or be `bus: &EventBus`)",
        )
    })?;

    // Extract the inner type from `Component<Type>`
    let inner_ty = extract_wrapper_inner_type(&pat_ty.ty, "Component")
        .ok_or_else(|| syn::Error::new_spanned(&pat_ty.ty, "state parameter type must be `Component<Type>` (or `bus: &EventBus`)"))?;

    Ok(StateParam { name, inner_ty })
}

/// Extract `name` from pattern `Component(name)`.
fn extract_tuple_struct_binding(pat: &Pat) -> Option<Ident> {
    if let Pat::TupleStruct(pts) = pat
        && pts.elems.len() == 1
        && let Pat::Ident(pi) = &pts.elems[0]
    {
        return Some(pi.ident.clone());
    }
    None
}
