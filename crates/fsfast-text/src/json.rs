//! JSON (RFC 8259): a parser into a tree of borrowed values, and a writer.
//!
//! ```
//! use fsfast_text::json::{self, Value};
//!
//! let page = json::from_slice(br#"{"items":[{"name":"a","size":"3"}]}"#)?;
//! let item = page["items"][0].as_object().unwrap();
//! assert_eq!(item.get("name").and_then(Value::as_str), Some("a"));
//!
//! let body = fsfast_text::json!({"name": "b", "tags": ["x", null]});
//! assert_eq!(json::to_string(&body), r#"{"name":"b","tags":["x",null]}"#);
//! # Ok::<(), json::Error>(())
//! ```
//!
//! **Reading.** [`from_slice`] and [`from_str`] accept the grammar of the RFC
//! and nothing else: no byte order mark, no comments, no trailing commas, one
//! value per text. The limits the RFC lets a parser set (section 9):
//!
//! * nesting: [`limits::MAX_DEPTH`] arrays and objects inside each other;
//! * numbers: an integer that fits `u64` or `i64` is kept exactly, every
//!   other number is the nearest `f64`, and one beyond the range of `f64` is
//!   an error ([`Number`]);
//! * strings must decode to Unicode characters: an escaped surrogate without
//!   its other half is an error;
//! * size: none here. The caller bounds the bytes it reads.
//!
//! The time is linear in the length of the text, apart from sorting the
//! names of each object. A tree takes at most 16 bytes per byte of text (32
//! for each element of `[0,0,…]`), and 48 while it is built, because the
//! elements are collected in a buffer that grows by doubling and copied out
//! once. The caller takes that into account when it bounds the text.
//!
//! **Objects** are maps ([`Map`]): of members with the same name the last one
//! counts, and the members are iterated and written in the order of their
//! names, not of the text.
//!
//! **Secrets.** Documents hold keys and tokens. An [`Error`] says what is
//! wrong and where, never what the text was, and the `Debug` output of a
//! [`Value`] shows its shape and the names, not the values. (`Display` is the
//! JSON text.) A string without escapes is a slice of the input, so no copy
//! of it exists that wiping the input would miss. A string with escapes
//! (`private_key` in a service-account file) is one allocation, made once at
//! its final size: take it out with [`Map::remove`] and wipe it.

mod map;
mod number;
mod parse;
mod value;
mod write;

pub use map::Map;
pub use number::Number;
pub use parse::{Error, ErrorKind, from_slice, from_str};
pub use value::Value;
pub use write::{ObjectWriter, to_string, to_string_pretty, to_vec};

/// What the parser refuses although it is JSON (RFC 8259, 9).
pub mod limits {
    /// Arrays and objects that may be open at the same time. The parser, the
    /// writer and the drop of a tree recurse once per level.
    pub const MAX_DEPTH: usize = 127;
}

/// A [`Value`](crate::json::Value) written as JSON text with Rust expressions in it.
///
/// Names are string literals. A value is `null`, an object, an array, or any
/// expression with a conversion into `Value`; it is moved, so pass `&text` to
/// borrow a string.
///
/// ```
/// let (name, size) = (String::from("a"), 3u64);
/// let v = fsfast_text::json!({"name": &name, "size": size, "more": {"x": [1, null]}});
/// assert_eq!(v.to_string(), r#"{"more":{"x":[1,null]},"name":"a","size":3}"#);
/// ```
#[macro_export]
macro_rules! json {
    (null) => { $crate::json::Value::Null };
    ([ $($items:tt)* ]) => {{
        #[allow(unused_mut)]
        let mut items: ::std::vec::Vec<$crate::json::Value<'_>> = ::std::vec::Vec::new();
        $crate::json!(@items items $($items)*);
        $crate::json::Value::Array(items)
    }};
    ({ $($members:tt)* }) => {{
        #[allow(unused_mut)]
        let mut map = $crate::json::Map::new();
        $crate::json!(@members map $($members)*);
        $crate::json::Value::Object(map)
    }};

    (@items $v:ident) => {};
    (@items $v:ident null $(, $($rest:tt)*)?) => {
        $v.push($crate::json::Value::Null);
        $crate::json!(@items $v $($($rest)*)?);
    };
    (@items $v:ident [ $($inner:tt)* ] $(, $($rest:tt)*)?) => {
        $v.push($crate::json!([ $($inner)* ]));
        $crate::json!(@items $v $($($rest)*)?);
    };
    (@items $v:ident { $($inner:tt)* } $(, $($rest:tt)*)?) => {
        $v.push($crate::json!({ $($inner)* }));
        $crate::json!(@items $v $($($rest)*)?);
    };
    (@items $v:ident $item:expr $(, $($rest:tt)*)?) => {
        $v.push($crate::json::Value::from($item));
        $crate::json!(@items $v $($($rest)*)?);
    };

    (@members $m:ident) => {};
    (@members $m:ident $name:literal : null $(, $($rest:tt)*)?) => {
        $m.insert($name, $crate::json::Value::Null);
        $crate::json!(@members $m $($($rest)*)?);
    };
    (@members $m:ident $name:literal : [ $($inner:tt)* ] $(, $($rest:tt)*)?) => {
        $m.insert($name, $crate::json!([ $($inner)* ]));
        $crate::json!(@members $m $($($rest)*)?);
    };
    (@members $m:ident $name:literal : { $($inner:tt)* } $(, $($rest:tt)*)?) => {
        $m.insert($name, $crate::json!({ $($inner)* }));
        $crate::json!(@members $m $($($rest)*)?);
    };
    (@members $m:ident $name:literal : $value:expr $(, $($rest:tt)*)?) => {
        $m.insert($name, $crate::json::Value::from($value));
        $crate::json!(@members $m $($($rest)*)?);
    };

    ($value:expr) => { $crate::json::Value::from($value) };
}
