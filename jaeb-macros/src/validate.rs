//! Validation and extraction helpers for handler function signatures.

use jaeb_macro_support::{extract_wrapper_inner_type, parse_injected_params};
use syn::punctuated::Punctuated;
use syn::{FnArg, Ident, Pat, PatType, Token, Type};

// ── Dep<T> parameters ────────────────────────────────────────────────────────

/// A `Dep<T>` parameter extracted from a handler function signature.
///
/// Supports two syntax forms:
/// - `Dep(name): Dep<T>` — destructured; `name` binds directly to the inner `T`.
/// - `name: Dep<T>` — plain identifier; also binds to the inner `T`.
pub(crate) struct DepParam {
    /// The binding name (e.g. `db` from `Dep(db): Dep<DbPool>`).
    pub name: Ident,
    /// The inner dependency type (e.g. `DbPool`).
    pub inner_ty: Type,
}

/// Parse `Dep<T>` parameters from parameter position 1 onwards.
///
/// Returns `(dep_params, bus_pos)`. `bus_pos` is the index among the `Dep<T>`
/// arguments where the (single) `&EventBus` parameter sits, so the call keeps the
/// declared argument order. A compile error is returned if a
/// parameter at position 1+ is neither `Dep<T>` nor `&EventBus`.
pub(crate) fn parse_dep_params(inputs: &Punctuated<FnArg, Token![,]>) -> syn::Result<(Vec<DepParam>, Option<usize>)> {
    parse_injected_params(inputs, "handler", parse_dep_param)
}

fn parse_dep_param(pat_ty: &PatType) -> syn::Result<DepParam> {
    // Verify the type annotation is `Dep<T>` and extract `T`.
    let inner_ty = extract_wrapper_inner_type(&pat_ty.ty, "Dep").ok_or_else(|| {
        syn::Error::new_spanned(
            &pat_ty.ty,
            "handler dependency parameter type must be `Dep<T>` (or `bus: &EventBus`); \
             add `use jaeb::Dep` and annotate as `Dep(name): Dep<MyType>` or `name: Dep<MyType>`",
        )
    })?;

    // Extract the binding name from the pattern.
    let name = extract_dep_binding_name(&pat_ty.pat).ok_or_else(|| {
        syn::Error::new_spanned(
            &pat_ty.pat,
            "handler dependency parameter must use `Dep(name): Dep<T>` \
             (destructured) or `name: Dep<T>` (plain identifier) syntax",
        )
    })?;

    Ok(DepParam { name, inner_ty })
}

/// Extract the binding name from a `Dep(name)` tuple-struct pattern or a
/// plain `name` identifier pattern.
fn extract_dep_binding_name(pat: &Pat) -> Option<Ident> {
    match pat {
        // `Dep(name)` form — TupleStruct pattern with one element where the struct path is `Dep`
        Pat::TupleStruct(pts) if pts.elems.len() == 1 && pts.path.segments.last().is_some_and(|s| s.ident == "Dep") => {
            if let Pat::Ident(pi) = &pts.elems[0] {
                Some(pi.ident.clone())
            } else {
                None
            }
        }
        // `name` form — plain identifier
        Pat::Ident(pi) => Some(pi.ident.clone()),
        _ => None,
    }
}
