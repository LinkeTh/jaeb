use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::ops::Deref;

use crate::error::EventBusError;

/// A type-map container for handler dependencies resolved at bus build time.
///
/// `Deps` maps Rust types to values by [`TypeId`]. It is populated once via
/// [`EventBusBuilder::deps`](crate::EventBusBuilder::deps) and consulted during
/// [`build`](crate::EventBusBuilder::build) to inject dependencies into each
/// registered handler. After `build` returns, `Deps` is dropped; there is no
/// runtime overhead on the publish/dispatch hot path.
///
/// # Type uniqueness
///
/// Each type `T` can appear **at most once** in a `Deps` instance: inserting a
/// second value of the same type makes [`build`](crate::EventBusBuilder::build) fail
/// with [`ConfigError::DuplicateDependency`](crate::ConfigError::DuplicateDependency).
/// `T` and `Arc<T>` are different types. If you need multiple values of the same
/// underlying type, wrap them in distinct newtypes:
///
/// ```rust
/// use jaeb::Deps;
///
/// struct ReadDb(String);
/// struct WriteDb(String);
///
/// let deps = Deps::new()
///     .insert(ReadDb("postgres://read".into()))
///     .insert(WriteDb("postgres://write".into()));
/// ```
///
/// # Examples
///
/// ```rust
/// use std::sync::Arc;
/// use jaeb::Deps;
///
/// struct Mailer;
/// struct DbPool;
///
/// let deps = Deps::new()
///     .insert(Arc::new(Mailer))
///     .insert(Arc::new(DbPool));
/// ```
#[derive(Default)]
pub struct Deps {
    map: HashMap<TypeId, (&'static str, Box<dyn Any + Send + Sync>)>,
    /// First type inserted twice; reported by `EventBusBuilder::build`.
    duplicate: Option<&'static str>,
}

impl Deps {
    /// Create an empty `Deps` container.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a value of type `T`. Returns `self` for chaining.
    ///
    /// Inserting a second value of the same type keeps the last one but is a
    /// wiring error: [`EventBusBuilder::build`](crate::EventBusBuilder::build) then fails with
    /// [`ConfigError::DuplicateDependency`](crate::ConfigError::DuplicateDependency).
    ///
    /// # Examples
    ///
    /// ```rust
    /// use jaeb::Deps;
    ///
    /// struct Config { timeout_secs: u64 }
    ///
    /// let deps = Deps::new().insert(Config { timeout_secs: 30 });
    /// ```
    pub fn insert<T: Send + Sync + 'static>(mut self, val: T) -> Self {
        if self.map.insert(TypeId::of::<T>(), (type_name::<T>(), Box::new(val))).is_some() {
            self.duplicate.get_or_insert(type_name::<T>());
        }
        self
    }

    /// Return a reference to the value of type `T`, or `None` if it was not
    /// inserted.
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.map.get(&TypeId::of::<T>()).and_then(|(_, v)| v.downcast_ref::<T>())
    }

    /// Return a reference to the value of type `T`.
    ///
    /// # Errors
    ///
    /// Returns [`EventBusError::InvalidConfig`] with [`ConfigError::MissingDependency`](crate::ConfigError::MissingDependency)
    /// when no value of type `T` has been registered. The error message includes the type name for
    /// diagnostics.
    pub fn get_required<T: Send + Sync + 'static>(&self) -> Result<&T, EventBusError> {
        self.get::<T>()
            .ok_or_else(|| crate::ConfigError::MissingDependency { type_name: type_name::<T>() }.into())
    }
}

impl Deps {
    pub(crate) fn duplicate(&self) -> Option<&'static str> {
        self.duplicate
    }

    pub(crate) fn merge(&mut self, other: Deps) {
        self.duplicate = self.duplicate.or(other.duplicate);
        for (id, val) in other.map {
            if let Some((name, _)) = self.map.insert(id, val) {
                self.duplicate.get_or_insert(name);
            }
        }
    }
}

impl std::fmt::Debug for Deps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Deps").field("count", &self.map.len()).finish()
    }
}

/// Newtype wrapper used in `#[handler]` / `#[dead_letter_handler]` function signatures to declare a
/// handler dependency: `Dep(name): Dep<MyType>` resolves `MyType` from [`Deps`] at build time.
///
/// Deprecated with those macros (removed before 1.0): a handler struct holds its dependencies as fields,
/// resolved from [`Deps`] in a [`HandlerDescriptor`](crate::HandlerDescriptor) if needed.
#[deprecated(
    since = "0.8.0",
    note = "`Dep<T>` only serves the deprecated `#[handler]` / `#[dead_letter_handler]` macros: hold dependencies as handler struct fields (resolve them from `Deps` in a `HandlerDescriptor`)"
)]
#[doc(hidden)]
pub struct Dep<T>(pub T);

/// `Dep<T>` for the parameter types the deprecated macros generate; not deprecated itself, so those
/// signatures add no warning beyond the macro's own.
#[doc(hidden)]
#[allow(deprecated)]
pub type __MacroDep<T> = Dep<T>;

#[allow(deprecated)]
impl<T> Deref for Dep<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

#[allow(deprecated)]
impl<T: std::fmt::Debug> std::fmt::Debug for Dep<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Dep").field(&self.0).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_and_get() {
        struct Foo(u32);
        let deps = Deps::new().insert(Foo(42));
        assert_eq!(deps.get::<Foo>().expect("Foo present").0, 42);
    }

    #[test]
    fn get_missing_returns_none() {
        struct Bar;
        let deps = Deps::new();
        assert!(deps.get::<Bar>().is_none());
    }

    #[test]
    fn get_required_missing_returns_error() {
        #[derive(Debug)]
        struct Baz;
        let deps = Deps::new();
        match deps.get_required::<Baz>() {
            Err(EventBusError::InvalidConfig {
                error: crate::ConfigError::MissingDependency { type_name: name, .. },
                ..
            }) => {
                assert!(name.contains("Baz"), "expected type name in error, got: {name}");
            }
            other => panic!("expected MissingDependency, got {other:?}"),
        }
    }

    #[test]
    fn insert_overwrites_same_type() {
        struct Num(u32);
        let deps = Deps::new().insert(Num(1)).insert(Num(2));
        assert_eq!(deps.get::<Num>().expect("Num present").0, 2);
    }

    #[test]
    fn multiple_types_independent() {
        struct A(u32);
        struct B(&'static str);
        let deps = Deps::new().insert(A(10)).insert(B("hello"));
        assert_eq!(deps.get::<A>().unwrap().0, 10);
        assert_eq!(deps.get::<B>().unwrap().0, "hello");
    }

    #[test]
    #[allow(deprecated)]
    fn dep_deref() {
        let d = Dep(99u32);
        assert_eq!(*d, 99u32);
    }
}
