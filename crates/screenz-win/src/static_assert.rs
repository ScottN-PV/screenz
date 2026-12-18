//! Compile-time trait checks on concrete types.

/// Fails to compile when the concrete type implements the trait.
///
/// The check works only because the type is concrete: both blanket impls apply to a type that
/// implements the trait, so the inferred parameter is ambiguous and the build stops.
macro_rules! assert_not_impl {
    ($ty:ty: $tr:path) => {
        const _: fn() = || {
            trait AmbiguousIfImpl<A> {
                fn some_item() {}
            }
            impl<T: ?Sized> AmbiguousIfImpl<()> for T {}
            struct Implements;
            impl<T: ?Sized + $tr> AmbiguousIfImpl<Implements> for T {}
            let _ = <$ty as AmbiguousIfImpl<_>>::some_item;
        };
    };
}

pub(crate) use assert_not_impl;
