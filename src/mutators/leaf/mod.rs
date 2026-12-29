//! Mutations of single ABI values that keep them valid for their type.
//!
//! Every function returns or writes a value that still
//! [`conform`](crate::conforms)s to the type of its input.

mod bytes;
mod number;

pub use bytes::{mutate_address, mutate_bytes, mutate_fixed_bytes, mutate_function, mutate_string};
pub use number::{mutate_int, mutate_uint};
