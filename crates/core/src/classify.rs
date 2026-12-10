//! Classify a document into a `DocType` with extracted fields (spec §7.3).
//!
//! `chain.rs` asks the model for structured output and walks the fallback chain of
//! spec §7; `heuristic.rs` is its last hop (`fallback_level` 3) and the no-LLM eval
//! baseline.

pub mod chain;
pub mod heuristic;

pub use chain::{
    CLASSIFY_PROMPT, CLASSIFY_PROMPT_VERSION, Classification, Classifier, ClassifyError,
    DEFAULT_RETRY_BACKOFF, classification_schema,
};
pub use heuristic::classify_heuristic;
