// False positive on repeated `#[citygml(path = b"...")]` with different paths: the lint ignores
// byte string values. Every path is needed for parsing, so do not remove the "duplicates".
// Fixed upstream in https://github.com/rust-lang/rust-clippy/pull/17655; remove this once it
// reaches stable.
#![allow(clippy::duplicated_attributes)]

pub mod appearance;
pub mod codelist;
mod entity;
pub mod models;

pub use entity::Entity;
