//! stable error codes. The message says what happened and how to fix it; the code lets a program
//! branch without reading English. Codes are part of the `--json` contract: add, never rename.

use std::fmt;

/// A tool that is needed is not installed.
pub const NOT_INSTALLED: &str = "not_installed";
/// Another program holds a port LitEnv needs.
pub const PORT_IN_USE: &str = "port_in_use";
/// There is no litenv.toml here or above.
pub const NO_PROJECT: &str = "no_project";
/// The action destroys data and was not confirmed (`--yes`).
pub const NEEDS_CONFIRMATION: &str = "needs_confirmation";
/// The named thing does not exist.
pub const NOT_FOUND: &str = "not_found";
/// Everything else.
pub const FAILED: &str = "failed";

#[derive(Debug)]
pub struct Coded {
    pub code: &'static str,
    message: String,
}

impl Coded {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for Coded {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Coded {}

pub fn code_of(error: &anyhow::Error) -> &'static str {
    error.downcast_ref::<Coded>().map_or(FAILED, |c| c.code)
}

/// Like `bail!`, with a code.
macro_rules! coded {
    ($code:ident, $($msg:tt)*) => {
        return Err($crate::error::Coded::new($crate::error::$code, format!($($msg)*)).into())
    };
}
pub(crate) use coded;

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn the_code_survives_added_context() {
        let e = anyhow::Result::<()>::Err(Coded::new(NOT_FOUND, "x").into())
            .context("while doing y")
            .unwrap_err();
        assert_eq!(code_of(&e), "not_found");
        assert_eq!(code_of(&anyhow::anyhow!("plain")), "failed");
    }
}
