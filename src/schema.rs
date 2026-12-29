//! `litenv schema`. The JSON Schema of every `--json` output, so a program can check what it reads.

use anyhow::{Context, Result};
use serde_json::Value;

const SCHEMA: &str = include_str!("schema.json");

fn all() -> Result<Value> {
    serde_json::from_str(SCHEMA).context("the built-in schema is broken")
}

pub fn run(command: &[String]) -> Result<()> {
    let all = all()?;
    let name = command.join(" ");
    if name.is_empty() {
        println!("{all}");
        return Ok(());
    }
    let one = all.get(&name).with_context(|| {
        let names: Vec<_> = all
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        format!("no schema for '{name}'. Available: {}", names.join(", "))
    })?;
    println!("{one}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error;

    #[test]
    fn every_error_code_is_in_the_schema() {
        let all = all().unwrap();
        let codes = all["error"]["properties"]["code"]["enum"]
            .as_array()
            .unwrap();
        for code in [
            error::NOT_INSTALLED,
            error::PORT_IN_USE,
            error::NO_PROJECT,
            error::NEEDS_CONFIRMATION,
            error::NOT_FOUND,
            error::FAILED,
        ] {
            assert!(codes.iter().any(|c| c == code), "{code}");
        }
        assert_eq!(codes.len(), 6);
    }
}
