//! All logic for ai-doc-packer lives here: index, extract, classify, packs, rules,
//! planner, apply/undo, providers, telemetry. No UI dependencies.

pub mod agent;
pub mod app_dir;
pub mod apply;
pub mod classify;
pub mod db;
pub mod dupes;
pub mod extract;
pub mod file_actions;
pub mod index;
pub mod packs;
pub mod picker;
pub mod planner;
pub mod preview;
pub mod pricing;
pub mod provider;
pub mod qwen_files;
pub mod rules;
pub mod telemetry;
pub mod types;
pub mod verify;

/// Errors returned by the core library. Binaries wrap these with `anyhow` at the edge.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Almost every later feature touches the filesystem, so IO errors get a variant now.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// The version of the core library, taken from the workspace `Cargo.toml`.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_error_converts_into_core_error() {
        let io = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
        let err: Error = io.into();
        assert!(err.to_string().starts_with("I/O error:"));
    }
}
