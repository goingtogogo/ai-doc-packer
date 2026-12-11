//! The Plan card (spec §7.6): one row per requirement, with the status the rules gave,
//! the chosen files, the model's reason and every check that did not pass.

use std::collections::HashMap;

use aidm_core::db::IndexDb;
use aidm_core::packs::Pack;
use aidm_core::rules::Outcome;
use aidm_core::verify::{ItemStatus, VerifiedPlan};
use anyhow::Context as _;
use chrono::NaiveDate;

#[derive(Debug, Clone, PartialEq)]
pub struct PlanCard {
    /// The saved plan's id in the local database, for Apply.
    pub plan_id: i64,
    /// For Apply (its labels go into README.txt). Kept whole: a custom pack has no file.
    pub pack: Pack,
    pub as_of: NaiveDate,
    pub items: Vec<CardItem>,
    /// Why the files were picked by the rules only, when the agent gave no plan.
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardItem {
    pub label: String,
    pub status: ItemStatus,
    /// File names (no folder) of the chosen files.
    pub files: Vec<String>,
    /// The model's reason. `None` when its plan had no item for this requirement.
    pub rationale: Option<String>,
    /// One line per check that did not pass.
    pub warnings: Vec<String>,
}

/// Saves a verified plan for Apply and builds its card.
pub fn saved_card(
    db: &mut IndexDb,
    pack: &Pack,
    plan: &VerifiedPlan,
    warning: Option<String>,
) -> anyhow::Result<PlanCard> {
    let plan_id = db.save_plan(plan).context("cannot save the plan")?;
    let names = file_names(db)?;
    Ok(plan_card(pack, plan, plan_id, &names, warning))
}

/// Hash → file name (no folder) of the first file in path order with that content.
pub fn file_names(db: &IndexDb) -> anyhow::Result<HashMap<String, String>> {
    let mut files = db.current_files().context("cannot read the index")?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut names = HashMap::new();
    for file in files {
        let name = file
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        names.entry(file.hash).or_insert(name);
    }
    Ok(names)
}

/// Turns a verified plan into the card's rows, in the pack's order.
pub fn plan_card(
    pack: &Pack,
    plan: &VerifiedPlan,
    plan_id: i64,
    names: &HashMap<String, String>,
    warning: Option<String>,
) -> PlanCard {
    let items = plan
        .items
        .iter()
        .map(|item| {
            let label = pack
                .requirements
                .iter()
                .find(|req| req.id == item.requirement_id)
                .map(|req| req.label.clone())
                .unwrap_or_else(|| item.requirement_id.clone());
            let files: Vec<String> = item
                .hashes
                .iter()
                .map(|hash| {
                    names
                        .get(hash)
                        .cloned()
                        .unwrap_or_else(|| "(file no longer indexed)".to_string())
                })
                .collect();
            let warnings = item
                .warnings
                .iter()
                .map(|warning| {
                    // An unknown result means the data was not found: the user decides.
                    let lead = match warning.outcome {
                        Outcome::Unknown => "could not check",
                        _ => "failed",
                    };
                    let file = warning
                        .file
                        .and_then(|n| files.get(n.saturating_sub(1)))
                        .map(|name| format!("{name}: "))
                        .unwrap_or_default();
                    format!("{file}{lead} {}: {}", warning.check, warning.reason)
                })
                .collect();
            CardItem {
                label,
                status: item.status,
                files,
                rationale: item.rationale.clone(),
                warnings,
            }
        })
        .collect();
    PlanCard {
        plan_id,
        pack: pack.clone(),
        as_of: plan.as_of,
        items,
        warning,
    }
}
