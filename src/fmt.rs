//! Formatting of types that give access to a value.

/// Makes `$type<T>` look like the `T` to which it dereferences.
macro_rules! format_like_target {
    ($type:ident $(<$sized:ident>)?) => {
        impl<T: $(?$sized +)? core::fmt::Debug> core::fmt::Debug for $type<T> {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                (**self).fmt(f)
            }
        }

        impl<T: $(?$sized +)? core::fmt::Display> core::fmt::Display for $type<T> {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                (**self).fmt(f)
            }
        }

        #[cfg(feature = "defmt")]
        impl<T: $(?$sized +)? defmt::Format> defmt::Format for $type<T> {
            fn format(&self, f: defmt::Formatter<'_>) {
                (**self).format(f);
            }
        }
    };
}
