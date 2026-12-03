//! Shared helper for the `Intl` members not built yet.

/// Defines natives that answer a `TypeError` naming what is missing.
macro_rules! unimplemented_natives {
    ($($name:ident),* $(,)?) => {
        $(
            pub(in crate::intl) extern "C" fn $name(
                _closure: u64,
                _this_value: u64,
                _new_target: u64,
                _argc: u64,
                _argv: *const u64,
            ) -> u64 {
                crate::intl::type_error(concat!(stringify!($name), " is not supported"))
            }
        )*
    };
}

pub(super) use unimplemented_natives;
