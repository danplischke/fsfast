//! Header fields: names, values and the map of both.

mod map;
mod name;
mod value;

pub use map::{AsHeaderName, Entry, GetAll, HeaderMap, IntoHeaderName, IntoIter, Iter};
pub use name::{HeaderName, InvalidHeaderName};
pub use value::{HeaderValue, InvalidHeaderValue, ToStrError};

macro_rules! names {
    ($($name:ident $text:literal,)*) => {
        $(
            #[doc = concat!("`", $text, "`")]
            pub const $name: HeaderName = HeaderName::from_static($text);
        )*
    };
}

// The names fsfast uses; another one is a line here.
names! {
    ACCEPT_ENCODING "accept-encoding",
    ACCEPT_RANGES "accept-ranges",
    AUTHORIZATION "authorization",
    CONNECTION "connection",
    CONTENT_ENCODING "content-encoding",
    CONTENT_LENGTH "content-length",
    CONTENT_RANGE "content-range",
    CONTENT_TYPE "content-type",
    COOKIE "cookie",
    ETAG "etag",
    IF_MATCH "if-match",
    IF_NONE_MATCH "if-none-match",
    LOCATION "location",
    RANGE "range",
    RETRY_AFTER "retry-after",
}
