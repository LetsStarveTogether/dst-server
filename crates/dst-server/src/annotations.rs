//! Generate Lua language-server declarations from native game scripts.

use anyhow::Result;
use std::path::Path;

pub fn parse_component(
    content: &str,
    filename: &str,
    class_name: &str,
    folder_name: &str,
) -> Result<(Vec<String>, Vec<String>)> {
    todo!()
}

pub fn parse_modutil(content: &str, filename: &str) -> Result<Vec<String>> {
    todo!()
}

pub fn generate_components(input_dir: impl AsRef<Path>) -> Result<String> {
    todo!()
}

pub fn generate_modutil(input_file: impl AsRef<Path>) -> Result<String> {
    todo!()
}
