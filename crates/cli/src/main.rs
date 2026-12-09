//! `aidm`: the command-line front end to `aidm-core`.
//!
//! For now it only prints its version. Subcommands (index, classify, pack, dupes) arrive in
//! later tickets; their `--json` output becomes the contract the eval harness relies on.

fn main() -> anyhow::Result<()> {
    // No argument parsing yet: every invocation (`aidm`, `aidm --version`) prints the version.
    println!("aidm {}", aidm_core::version());
    Ok(())
}
