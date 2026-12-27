//! Vault: safe filesystem primitives for the markdown vault.

pub mod index;
pub mod markdown;
pub mod path;
pub mod policy;
pub(crate) mod private;
pub mod reader;

pub mod audit;
pub mod writer;
