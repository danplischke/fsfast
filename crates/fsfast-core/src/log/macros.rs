//! The event macros. They are exported under hidden names at the crate's
//! root, where `#[macro_export]` puts them, and re-exported by [`crate::log`]
//! under their own.

/// Log an event at the level `ERROR`. The syntax is described in
/// [`fsfast_core::log`](crate::log).
#[doc(hidden)]
#[macro_export]
macro_rules! __log_error {
    (target: $target:expr, $($rest:tt)+) => {
        $crate::__log_event!(@ ERROR, $target, [] [] $($rest)+)
    };
    ($($rest:tt)+) => {
        $crate::__log_event!(@ ERROR, ::core::module_path!(), [] [] $($rest)+)
    };
}

/// Log an event at the level `WARN`. The syntax is described in
/// [`fsfast_core::log`](crate::log).
#[doc(hidden)]
#[macro_export]
macro_rules! __log_warn {
    (target: $target:expr, $($rest:tt)+) => {
        $crate::__log_event!(@ WARN, $target, [] [] $($rest)+)
    };
    ($($rest:tt)+) => {
        $crate::__log_event!(@ WARN, ::core::module_path!(), [] [] $($rest)+)
    };
}

/// Log an event at the level `INFO`. The syntax is described in
/// [`fsfast_core::log`](crate::log).
#[doc(hidden)]
#[macro_export]
macro_rules! __log_info {
    (target: $target:expr, $($rest:tt)+) => {
        $crate::__log_event!(@ INFO, $target, [] [] $($rest)+)
    };
    ($($rest:tt)+) => {
        $crate::__log_event!(@ INFO, ::core::module_path!(), [] [] $($rest)+)
    };
}

/// Log an event at the level `DEBUG`. The syntax is described in
/// [`fsfast_core::log`](crate::log).
#[doc(hidden)]
#[macro_export]
macro_rules! __log_debug {
    (target: $target:expr, $($rest:tt)+) => {
        $crate::__log_event!(@ DEBUG, $target, [] [] $($rest)+)
    };
    ($($rest:tt)+) => {
        $crate::__log_event!(@ DEBUG, ::core::module_path!(), [] [] $($rest)+)
    };
}

/// Log an event at the level `TRACE`. The syntax is described in
/// [`fsfast_core::log`](crate::log).
#[doc(hidden)]
#[macro_export]
macro_rules! __log_trace {
    (target: $target:expr, $($rest:tt)+) => {
        $crate::__log_event!(@ TRACE, $target, [] [] $($rest)+)
    };
    ($($rest:tt)+) => {
        $crate::__log_event!(@ TRACE, ::core::module_path!(), [] [] $($rest)+)
    };
}

/// Collects the fields one by one, names in the first list and values in the
/// second, and then expands to the event. The message goes first.
#[doc(hidden)]
#[macro_export]
macro_rules! __log_event {
    // Done.
    (@ $level:ident, $target:expr, [$($name:expr,)*] [$($value:expr,)*]) => {
        if $crate::log::__wanted($crate::log::Level::$level) {
            static METADATA: $crate::log::Metadata = $crate::log::Metadata::new(
                $crate::log::Level::$level,
                $target,
                &[$($name,)*],
            );
            if !$crate::log::__filtered_out(&METADATA)
                && let ::core::option::Option::Some(ready) = $crate::log::__ready(&METADATA)
            {
                ready.log(&[$($value,)*]);
            }
        }
    };
    // The message, with its format arguments. It ends the list.
    (@ $level:ident, $target:expr, [$($name:expr,)*] [$($value:expr,)*]
        $message:literal $($args:tt)*) => {
        $crate::__log_event!(@ $level, $target,
            ["message", $($name,)*]
            [$crate::log::Value::Display(&::core::format_args!($message $($args)*)), $($value,)*])
    };
    // `name = %value`, `name = ?value`, `name = value`.
    (@ $level:ident, $target:expr, [$($name:expr,)*] [$($value:expr,)*]
        $field:ident = %$new:expr $(, $($rest:tt)*)?) => {
        $crate::__log_event!(@ $level, $target,
            [$($name,)* ::core::stringify!($field),]
            [$($value,)* $crate::log::Value::Display(&$new),] $($($rest)*)?)
    };
    (@ $level:ident, $target:expr, [$($name:expr,)*] [$($value:expr,)*]
        $field:ident = ?$new:expr $(, $($rest:tt)*)?) => {
        $crate::__log_event!(@ $level, $target,
            [$($name,)* ::core::stringify!($field),]
            [$($value,)* $crate::log::Value::Debug(&$new),] $($($rest)*)?)
    };
    (@ $level:ident, $target:expr, [$($name:expr,)*] [$($value:expr,)*]
        $field:ident = $new:expr $(, $($rest:tt)*)?) => {
        $crate::__log_event!(@ $level, $target,
            [$($name,)* ::core::stringify!($field),]
            [$($value,)* $crate::log::ToValue::to_value(&$new),] $($($rest)*)?)
    };
    // `%name`, `?name`, `name`.
    (@ $level:ident, $target:expr, [$($name:expr,)*] [$($value:expr,)*]
        %$field:ident $(, $($rest:tt)*)?) => {
        $crate::__log_event!(@ $level, $target,
            [$($name,)* ::core::stringify!($field),]
            [$($value,)* $crate::log::Value::Display(&$field),] $($($rest)*)?)
    };
    (@ $level:ident, $target:expr, [$($name:expr,)*] [$($value:expr,)*]
        ?$field:ident $(, $($rest:tt)*)?) => {
        $crate::__log_event!(@ $level, $target,
            [$($name,)* ::core::stringify!($field),]
            [$($value,)* $crate::log::Value::Debug(&$field),] $($($rest)*)?)
    };
    (@ $level:ident, $target:expr, [$($name:expr,)*] [$($value:expr,)*]
        $field:ident $(, $($rest:tt)*)?) => {
        $crate::__log_event!(@ $level, $target,
            [$($name,)* ::core::stringify!($field),]
            [$($value,)* $crate::log::ToValue::to_value(&$field),] $($($rest)*)?)
    };
}
