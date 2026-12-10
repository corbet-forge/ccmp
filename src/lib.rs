//! ccmp: one target table and one tool that builds a Rust project for one row of it.
//!
//! The table ([`table`]) says, per target, which driver builds it and whether its build is executed and by which
//! role. A driver ([`driver`]) turns a row and a project into one cargo invocation and checks what it produced.
//! Planning which rows a release builds and where tests run is the caller's (a CI planner); ccmp builds ONE project
//! for ONE row.

pub mod build;
pub mod bundle;
pub mod driver;
pub mod elf;
pub mod macho;
pub mod pe;
pub mod project;
pub mod shim;
pub mod suite;
pub mod table;
pub mod tools;

use std::fmt;

/// An error that carries its whole explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// An [`Error`] from any message.
pub fn fail(message: impl Into<String>) -> Error {
    Error(message.into())
}
