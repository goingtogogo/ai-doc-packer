//! Classify a document into a `DocType` with fields (spec §7.3): `chain.rs` asks the
//! model; `heuristic.rs` is the last hop and the no-LLM eval baseline.

pub mod chain;
pub(crate) mod dates;
pub mod heuristic;

pub use chain::{
    CLASSIFY_PROMPT, CLASSIFY_PROMPT_VERSION, Classification, Classifier, ClassifyError,
    DEFAULT_RETRY_BACKOFF, classification_schema,
};
pub use heuristic::classify_heuristic;
