//! Model prices and the cost of one call (spec §9).
//!
//! Prices come from `pricing.toml` at the repo root, in $ per token as the provider's
//! catalogue gives them. The file is built into the binary, so cost works with no setup;
//! `load` reads another copy for when the catalogue changes before a release.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// The bundled price list.
const BUNDLED_PRICING: &str = include_str!("../../../pricing.toml");

/// Why a price list could not be read.
#[derive(Debug, thiserror::Error)]
pub enum PricingError {
    #[error("could not read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("pricing file is not valid: {0}")]
    Parse(#[from] toml::de::Error),
    /// A negative or non-finite price would make every cost after it wrong.
    #[error("price for model {model} must be a finite number of zero or more")]
    BadPrice { model: String },
}

/// One model's prices, in US dollars.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPrice {
    /// Per input token.
    pub prompt: f64,
    /// Per output token.
    pub completion: f64,
    /// Per image sent. Nebius bills images as prompt tokens, so this is 0 today; a missing
    /// field means 0.
    #[serde(default)]
    pub image: f64,
}

/// The file's shape: `[models."<model id>"]` tables.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PricingFile {
    #[serde(default)]
    models: HashMap<String, ModelPrice>,
}

/// A price list, keyed by full model id.
#[derive(Debug, Clone)]
pub struct Pricing {
    models: HashMap<String, ModelPrice>,
}

impl Pricing {
    /// The price list built into this binary from the repo's `pricing.toml`.
    pub fn bundled() -> Result<Pricing, PricingError> {
        Pricing::from_toml(BUNDLED_PRICING)
    }

    /// Reads a price list file.
    pub fn load(path: &Path) -> Result<Pricing, PricingError> {
        let text = std::fs::read_to_string(path).map_err(|source| PricingError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Pricing::from_toml(&text)
    }

    pub fn from_toml(text: &str) -> Result<Pricing, PricingError> {
        let file: PricingFile = toml::from_str(text)?;
        for (model, price) in &file.models {
            let all = [price.prompt, price.completion, price.image];
            if all.iter().any(|value| !value.is_finite() || *value < 0.0) {
                return Err(PricingError::BadPrice {
                    model: model.clone(),
                });
            }
        }
        Ok(Pricing {
            models: file.models,
        })
    }

    /// The prices for `model`, if the list has it.
    pub fn price(&self, model: &str) -> Option<ModelPrice> {
        self.models.get(model).copied()
    }

    /// What one call cost in US dollars. `None` when the model is not in the list: an
    /// unknown cost is stored as NULL, never as 0, so it can't pass for a free call.
    pub fn cost_usd(
        &self,
        model: &str,
        input_tokens: u32,
        output_tokens: u32,
        images: u32,
    ) -> Option<f64> {
        let price = self.price(model)?;
        Some(
            f64::from(input_tokens) * price.prompt
                + f64::from(output_tokens) * price.completion
                + f64::from(images) * price.image,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    #[test]
    fn the_bundled_list_parses_and_has_both_default_models() {
        let pricing = Pricing::bundled().unwrap();
        let primary = pricing.price("MiniMaxAI/MiniMax-M3.1-Flash").unwrap();
        assert!(close(primary.prompt, 0.15 / 1_000_000.0));
        assert!(close(primary.completion, 0.60 / 1_000_000.0));
        assert_eq!(primary.image, 0.0);
        assert!(pricing.price("Qwen/Qwen3.8-27B").is_some());
    }

    #[test]
    fn the_bundled_list_covers_the_default_config_models() {
        // A default model with no price would trace every call with no cost.
        let pricing = Pricing::bundled().unwrap();
        for model in [
            crate::provider::config::DEFAULT_MODEL,
            crate::provider::config::DEFAULT_SECONDARY_MODEL,
        ] {
            assert!(pricing.price(model).is_some(), "{model} has no price");
        }
    }

    #[test]
    fn cost_adds_input_output_and_images() {
        let pricing = Pricing::from_toml(
            r#"
            [models."m/one"]
            prompt = 0.000001
            completion = 0.000002
            image = 0.01
            "#,
        )
        .unwrap();
        let cost = pricing.cost_usd("m/one", 1000, 500, 2).unwrap();
        assert!(close(cost, 0.001 + 0.001 + 0.02), "{cost}");
    }

    #[test]
    fn a_missing_image_price_means_zero() {
        let pricing =
            Pricing::from_toml("[models.\"m/one\"]\nprompt = 0.000001\ncompletion = 0.0\n")
                .unwrap();
        let cost = pricing.cost_usd("m/one", 10, 0, 5).unwrap();
        assert!(close(cost, 0.00001));
    }

    #[test]
    fn an_unknown_model_has_no_cost() {
        let pricing = Pricing::bundled().unwrap();
        assert_eq!(pricing.cost_usd("someone/unknown-model", 100, 100, 0), None);
    }

    #[test]
    fn negative_or_unknown_fields_are_refused() {
        let negative = "[models.\"m\"]\nprompt = -1.0\ncompletion = 0.0\n";
        assert!(matches!(
            Pricing::from_toml(negative),
            Err(PricingError::BadPrice { .. })
        ));
        let typo = "[models.\"m\"]\nprompt = 0.0\ncompletion = 0.0\nimages = 0.0\n";
        assert!(matches!(
            Pricing::from_toml(typo),
            Err(PricingError::Parse(_))
        ));
    }

    #[test]
    fn load_reads_a_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("pricing.toml");
        std::fs::write(&path, "[models.\"m\"]\nprompt = 0.5\ncompletion = 1.0\n").unwrap();
        let pricing = Pricing::load(&path).unwrap();
        assert!(close(pricing.cost_usd("m", 2, 1, 0).unwrap(), 2.0));
    }
}
