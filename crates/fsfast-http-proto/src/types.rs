//! Methods, status codes and protocol versions.

use std::fmt;
use std::str::FromStr;

use crate::validate::is_token;

/// Defines an error without content: the input is not repeated, because it
/// may hold a credential.
macro_rules! error {
    ($(#[$doc:meta])* $name:ident, $text:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub struct $name(());

        impl $name {
            pub(crate) const fn new() -> Self {
                $name(())
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str($text)
            }
        }

        impl std::error::Error for $name {}
    };
}
pub(crate) use error;

error!(
    /// The octets are no method: they are not a `token`.
    InvalidMethod,
    "invalid HTTP method"
);
error!(
    /// The number is no status code: it is not in 100 to 999.
    InvalidStatusCode,
    "invalid status code"
);

/// A request method (RFC 9110, 9): one of the constants or any other token.
/// Methods are case-sensitive and are not folded.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Method(Repr);

// The known methods are variants, not text, so that the constants work as
// patterns and cloning one allocates nothing.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Repr {
    Get,
    Head,
    Post,
    Put,
    Delete,
    Connect,
    Options,
    Trace,
    Patch,
    /// A token that is none of the above.
    Other(Box<str>),
}

impl Method {
    /// `GET`
    pub const GET: Method = Method(Repr::Get);
    /// `HEAD`
    pub const HEAD: Method = Method(Repr::Head);
    /// `POST`
    pub const POST: Method = Method(Repr::Post);
    /// `PUT`
    pub const PUT: Method = Method(Repr::Put);
    /// `DELETE`
    pub const DELETE: Method = Method(Repr::Delete);
    /// `CONNECT`
    pub const CONNECT: Method = Method(Repr::Connect);
    /// `OPTIONS`
    pub const OPTIONS: Method = Method(Repr::Options);
    /// `TRACE`
    pub const TRACE: Method = Method(Repr::Trace);
    /// `PATCH` (RFC 5789)
    pub const PATCH: Method = Method(Repr::Patch);

    /// The method spelled by `src`, which must be a token.
    pub fn from_bytes(src: &[u8]) -> Result<Self, InvalidMethod> {
        Ok(match src {
            b"GET" => Method::GET,
            b"HEAD" => Method::HEAD,
            b"POST" => Method::POST,
            b"PUT" => Method::PUT,
            b"DELETE" => Method::DELETE,
            b"CONNECT" => Method::CONNECT,
            b"OPTIONS" => Method::OPTIONS,
            b"TRACE" => Method::TRACE,
            b"PATCH" => Method::PATCH,
            other if is_token(other) => {
                let text = std::str::from_utf8(other).map_err(|_| InvalidMethod::new())?;
                Method(Repr::Other(text.into()))
            }
            _ => return Err(InvalidMethod::new()),
        })
    }

    /// The method as it is written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Repr::Get => "GET",
            Repr::Head => "HEAD",
            Repr::Post => "POST",
            Repr::Put => "PUT",
            Repr::Delete => "DELETE",
            Repr::Connect => "CONNECT",
            Repr::Options => "OPTIONS",
            Repr::Trace => "TRACE",
            Repr::Patch => "PATCH",
            Repr::Other(text) => text,
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for Method {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq<str> for Method {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for Method {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl FromStr for Method {
    type Err = InvalidMethod;

    fn from_str(s: &str) -> Result<Self, InvalidMethod> {
        Method::from_bytes(s.as_bytes())
    }
}

/// The status code of a response (RFC 9110, 15): 100 to 999.
///
/// RFC 9110 defines 100 to 599. The codes above it are held, without a class,
/// so that a response with one can be reported with its number.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StatusCode(u16);

impl StatusCode {
    /// The status code `n`, which must be in 100 to 999.
    pub const fn from_u16(n: u16) -> Result<Self, InvalidStatusCode> {
        match n {
            100..=999 => Ok(StatusCode(n)),
            _ => Err(InvalidStatusCode::new()),
        }
    }

    /// The code as a number.
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self.0
    }

    /// 1xx: the request was received, the final response follows.
    #[must_use]
    pub const fn is_informational(self) -> bool {
        matches!(self.0, 100..=199)
    }

    /// 2xx: the request was received, understood and accepted.
    #[must_use]
    pub const fn is_success(self) -> bool {
        matches!(self.0, 200..=299)
    }

    /// 3xx: more must be done to complete the request.
    #[must_use]
    pub const fn is_redirection(self) -> bool {
        matches!(self.0, 300..=399)
    }

    /// 4xx: the request is wrong or cannot be fulfilled.
    #[must_use]
    pub const fn is_client_error(self) -> bool {
        matches!(self.0, 400..=499)
    }

    /// 5xx: the server failed.
    #[must_use]
    pub const fn is_server_error(self) -> bool {
        matches!(self.0, 500..=599)
    }
}

impl fmt::Debug for StatusCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

/// The number and the reason phrase: `404 Not Found`.
impl fmt::Display for StatusCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = self.canonical_reason().unwrap_or("<unknown status code>");
        write!(f, "{} {reason}", self.0)
    }
}

impl PartialEq<u16> for StatusCode {
    fn eq(&self, other: &u16) -> bool {
        self.0 == *other
    }
}

impl From<StatusCode> for u16 {
    fn from(s: StatusCode) -> u16 {
        s.0
    }
}

macro_rules! status_codes {
    ($($code:literal $name:ident $phrase:literal,)*) => {
        impl StatusCode {
            $(
                #[doc = concat!(stringify!($code), " ", $phrase)]
                pub const $name: StatusCode = StatusCode($code);
            )*

            /// The usual reason phrase of a registered code. It is for
            /// people: what the server sent may differ or be missing.
            #[must_use]
            pub const fn canonical_reason(self) -> Option<&'static str> {
                match self.0 {
                    $($code => Some($phrase),)*
                    _ => None,
                }
            }
        }
    };
}

// The phrases are those of the `http` crate: error messages quote them, and
// they stay what they were. RFC 9110 words 203, 413 and 422 differently;
// 428, 429, 431 and 511 are from RFC 6585.
status_codes! {
    100 CONTINUE "Continue",
    101 SWITCHING_PROTOCOLS "Switching Protocols",
    102 PROCESSING "Processing",
    103 EARLY_HINTS "Early Hints",
    200 OK "OK",
    201 CREATED "Created",
    202 ACCEPTED "Accepted",
    203 NON_AUTHORITATIVE_INFORMATION "Non Authoritative Information",
    204 NO_CONTENT "No Content",
    205 RESET_CONTENT "Reset Content",
    206 PARTIAL_CONTENT "Partial Content",
    207 MULTI_STATUS "Multi-Status",
    208 ALREADY_REPORTED "Already Reported",
    226 IM_USED "IM Used",
    300 MULTIPLE_CHOICES "Multiple Choices",
    301 MOVED_PERMANENTLY "Moved Permanently",
    302 FOUND "Found",
    303 SEE_OTHER "See Other",
    304 NOT_MODIFIED "Not Modified",
    305 USE_PROXY "Use Proxy",
    307 TEMPORARY_REDIRECT "Temporary Redirect",
    308 PERMANENT_REDIRECT "Permanent Redirect",
    400 BAD_REQUEST "Bad Request",
    401 UNAUTHORIZED "Unauthorized",
    402 PAYMENT_REQUIRED "Payment Required",
    403 FORBIDDEN "Forbidden",
    404 NOT_FOUND "Not Found",
    405 METHOD_NOT_ALLOWED "Method Not Allowed",
    406 NOT_ACCEPTABLE "Not Acceptable",
    407 PROXY_AUTHENTICATION_REQUIRED "Proxy Authentication Required",
    408 REQUEST_TIMEOUT "Request Timeout",
    409 CONFLICT "Conflict",
    410 GONE "Gone",
    411 LENGTH_REQUIRED "Length Required",
    412 PRECONDITION_FAILED "Precondition Failed",
    413 PAYLOAD_TOO_LARGE "Payload Too Large",
    414 URI_TOO_LONG "URI Too Long",
    415 UNSUPPORTED_MEDIA_TYPE "Unsupported Media Type",
    416 RANGE_NOT_SATISFIABLE "Range Not Satisfiable",
    417 EXPECTATION_FAILED "Expectation Failed",
    418 IM_A_TEAPOT "I'm a teapot",
    421 MISDIRECTED_REQUEST "Misdirected Request",
    422 UNPROCESSABLE_ENTITY "Unprocessable Entity",
    423 LOCKED "Locked",
    424 FAILED_DEPENDENCY "Failed Dependency",
    425 TOO_EARLY "Too Early",
    426 UPGRADE_REQUIRED "Upgrade Required",
    428 PRECONDITION_REQUIRED "Precondition Required",
    429 TOO_MANY_REQUESTS "Too Many Requests",
    431 REQUEST_HEADER_FIELDS_TOO_LARGE "Request Header Fields Too Large",
    451 UNAVAILABLE_FOR_LEGAL_REASONS "Unavailable For Legal Reasons",
    500 INTERNAL_SERVER_ERROR "Internal Server Error",
    501 NOT_IMPLEMENTED "Not Implemented",
    502 BAD_GATEWAY "Bad Gateway",
    503 SERVICE_UNAVAILABLE "Service Unavailable",
    504 GATEWAY_TIMEOUT "Gateway Timeout",
    505 HTTP_VERSION_NOT_SUPPORTED "HTTP Version Not Supported",
    506 VARIANT_ALSO_NEGOTIATES "Variant Also Negotiates",
    507 INSUFFICIENT_STORAGE "Insufficient Storage",
    508 LOOP_DETECTED "Loop Detected",
    510 NOT_EXTENDED "Not Extended",
    511 NETWORK_AUTHENTICATION_REQUIRED "Network Authentication Required",
}

/// The protocol version of a message (RFC 9110, 2.5).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(u8, u8);

impl Version {
    /// `HTTP/0.9`
    pub const HTTP_09: Version = Version(0, 9);
    /// `HTTP/1.0`
    pub const HTTP_10: Version = Version(1, 0);
    /// `HTTP/1.1`
    pub const HTTP_11: Version = Version(1, 1);
    /// `HTTP/2.0`: HTTP/2 has no minor versions, which reads as 0.
    pub const HTTP_2: Version = Version(2, 0);
    /// `HTTP/3.0`
    pub const HTTP_3: Version = Version(3, 0);
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HTTP/{}.{}", self.0, self.1)
    }
}

impl fmt::Debug for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
