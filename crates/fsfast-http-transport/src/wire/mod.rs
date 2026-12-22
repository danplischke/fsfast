//! The boundary between the client's policy and the HTTP stack below it.
//! Above it are only the types of `fsfast-http-proto`; the stack's own types
//! are named below it.

pub(crate) mod legacy;
