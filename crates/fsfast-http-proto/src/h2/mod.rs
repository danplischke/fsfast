//! HTTP/2 (RFC 9113), without I/O: [`frame`] reads and writes the frames,
//! [`conn`] is the client's side of one connection.

pub mod conn;
pub mod frame;
