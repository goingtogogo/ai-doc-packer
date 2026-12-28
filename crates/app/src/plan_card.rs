//! The Plan card (spec §7.6): one row per requirement, with the status the rules gave,
//! the files Apply will copy, the model's reason and a problem's reason.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use chrono::NaiveDate;
use doc_packer_core::db::IndexDb;
use doc_packer_core::index::file_name;
use doc_packer_core::packs::Pack;
use doc_packer_core::picker::preferred_file_paths;
use doc_packer_core::rules::Outcome;
use doc_packer_core::verify::{ItemStatus, VerifiedItem, VerifiedPlan, files_to_copy};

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
    /// Names (see `file_names`) of the files Apply will copy. Empty for a missing item.
    pub files: Vec<String>,
    /// The model's reason. `None` for a missing item, or when the plan had none.
    pub rationale: Option<String>,
    /// A problem item's first failed check, in plain words. The full list is in the CLI.
    pub reason: Option<String>,
}

impl PlanCard {
    /// How many files Apply will copy: the same files the rows list.
    pub fn file_count(&self) -> usize {
        self.items.iter().map(|item| item.files.len()).sum()
    }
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

/// Hash → name of the copy Apply takes for that content. Files with the same name also show
/// their folder: "form.pdf (Visa)".
pub fn file_names(db: &IndexDb) -> anyhow::Result<HashMap<String, String>> {
    let files = db.current_files().context("cannot read the index")?;
    let paths = preferred_file_paths(&files);
    let mut same_name: HashMap<String, Vec<&Path>> = HashMap::new();
    for path in paths.values().map(Path::new) {
        same_name.entry(file_name(path)).or_default().push(path);
    }
    let names = paths
        .iter()
        .map(|(hash, path)| {
            let path = Path::new(path);
            let name = file_name(path);
            let shown = match folder_to_tell_apart(path, &same_name[&name]) {
                Some(folder) => format!("{name} ({folder})"),
                None => name,
            };
            (hash.clone(), shown)
        })
        .collect();
    Ok(names)
}

/// As little of the end of `path`'s folder as no other of these paths has; `None` if `path`
/// is the only one.
fn folder_to_tell_apart(path: &Path, same_name: &[&Path]) -> Option<String> {
    let end_of_folder = |path: &Path, length: usize| -> PathBuf {
        let folders: Vec<_> = path
            .parent()
            .into_iter()
            .flat_map(Path::components)
            .collect();
        folders[folders.len().saturating_sub(length)..]
            .iter()
            .collect()
    };
    let others: Vec<&&Path> = same_name.iter().filter(|other| **other != path).collect();
    if others.is_empty() {
        return None;
    }
    let folder = (1..=path.components().count())
        .map(|length| (length, end_of_folder(path, length)))
        .find(|(length, end)| {
            others
                .iter()
                .all(|other| end_of_folder(other, *length) != *end)
        });
    folder.map(|(_, end)| end.display().to_string())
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
            let req = pack
                .requirements
                .iter()
                .find(|req| req.id == item.requirement_id);
            let label = req.map_or(&item.requirement_id, |req| &req.label).clone();
            let by_file = req.is_some_and(|req| req.by_file);
            card_item(label, by_file, item, names)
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

/// A missing item is its label alone: the reasons why would only repeat "not found".
fn card_item(
    label: String,
    by_file: bool,
    item: &VerifiedItem,
    names: &HashMap<String, String>,
) -> CardItem {
    let name_of = |hash: &String| {
        names
            .get(hash)
            .cloned()
            .unwrap_or_else(|| "(file no longer indexed)".to_string())
    };
    let copied = files_to_copy(item);
    let (rationale, reason) = match item.status {
        ItemStatus::Missing => (None, None),
        _ => {
            let every_failure = if by_file { failed_reasons(item) } else { None };
            let reason = every_failure.or_else(|| problem_reason(item, &copied, &name_of));
            (item.rationale.clone(), reason)
        }
    };
    let files: Vec<String> = copied.iter().map(name_of).collect();
    let label = match item.status {
        // Its slot says only "file".
        ItemStatus::NotChecked => files.join(", "),
        _ => label,
    };
    CardItem {
        label,
        status: item.status,
        files,
        rationale,
        reason,
    }
}

/// Every failed check of an exact file: it goes in whatever fails, so the row hides nothing.
fn failed_reasons(item: &VerifiedItem) -> Option<String> {
    let failed: Vec<&str> = item
        .warnings
        .iter()
        .filter(|w| w.outcome == Outcome::Fail)
        .map(|w| w.reason.as_str())
        .collect();
    (!failed.is_empty()).then(|| failed.join("; "))
}

/// The first failed check on the set or on a copied file (an unchecked one if none failed).
/// If only files left out had checks, the row says which one was left out and why.
fn problem_reason(
    item: &VerifiedItem,
    copied: &[String],
    name_of: &dyn Fn(&String) -> String,
) -> Option<String> {
    // Warnings with their file's hash; a check on the whole set has none.
    let mut on_copied = Vec::new();
    let mut on_dropped = Vec::new();
    for warning in &item.warnings {
        let hash = warning
            .file
            .and_then(|n| item.hashes.get(n.saturating_sub(1)));
        match hash {
            Some(hash) if !copied.contains(hash) => on_dropped.push((hash, warning)),
            _ => on_copied.push((hash, warning)),
        }
    }
    let shown = on_copied
        .iter()
        .find(|(_, w)| w.outcome == Outcome::Fail)
        .or_else(|| on_copied.first());
    if let Some((hash, warning)) = shown {
        return Some(match hash {
            Some(hash) => format!("{}: {}", name_of(hash), warning.reason),
            None => warning.reason.clone(),
        });
    }
    let (hash, warning) = on_dropped.first()?;
    Some(format!(
        "{} is not copied: {}",
        name_of(hash),
        warning.reason
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use doc_packer_core::packs::parse_pack;
    use doc_packer_core::verify::Warning;

    const PACK_YAML: &str = "
id: test
name: Test pack
requirements:
  - id: passport
    label: Passport
    doc_types: [passport]
    count: 1
  - id: payslips
    label: Payslips, last 3 months
    doc_types: [payslip]
    count: 3
";

    fn warning(check: &str, outcome: Outcome, reason: &str, file: Option<usize>) -> Warning {
        Warning {
            check: check.into(),
            outcome,
            reason: reason.into(),
            file,
        }
    }

    fn card(items: Vec<VerifiedItem>) -> PlanCard {
        let plan = VerifiedPlan {
            pack_id: "test".into(),
            as_of: "2026-12-11".parse().unwrap(),
            items,
        };
        let names = HashMap::from([
            ("h-passport".to_string(), "passport.pdf".to_string()),
            ("h-payslip".to_string(), "payslip.pdf".to_string()),
        ]);
        plan_card(&parse_pack(PACK_YAML).unwrap(), &plan, 1, &names, None)
    }

    #[test]
    fn files_with_the_same_name_show_as_much_folder_as_it_takes() {
        let dir = tempfile::TempDir::new().unwrap();
        let files = [
            ("visa/form.pdf", "form.pdf (visa)"),
            ("old/2024/form.pdf", "form.pdf (old/2024)"),
            ("new/2024/form.pdf", "form.pdf (new/2024)"),
            ("visa/letter.pdf", "letter.pdf"),
        ];
        for (path, content) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let mut db = IndexDb::open_in_memory().unwrap();
        db.reindex(&[dir.path()]).unwrap();
        let mut shown: Vec<String> = file_names(&db).unwrap().into_values().collect();
        shown.sort();
        let mut expected = files.map(|(_, name)| name);
        expected.sort();
        assert_eq!(shown, expected);
    }

    #[test]
    fn a_missing_item_is_its_label_only() {
        let card = card(vec![VerifiedItem {
            requirement_id: "payslips".into(),
            status: ItemStatus::Missing,
            hashes: vec!["h-passport".into()],
            rationale: Some("The closest match.".into()),
            warnings: vec![
                warning("doc_type", Outcome::Fail, "is a passport", Some(1)),
                warning("count", Outcome::Fail, "0 of 3 files", None),
            ],
        }]);

        let item = &card.items[0];
        assert_eq!(item.label, "Payslips, last 3 months");
        assert!(item.files.is_empty());
        assert_eq!(item.rationale, None);
        assert_eq!(item.reason, None);
        assert_eq!(card.file_count(), 0);
    }

    #[test]
    fn a_problem_item_gets_one_reason_about_a_file_it_copies() {
        let card = card(vec![VerifiedItem {
            requirement_id: "payslips".into(),
            status: ItemStatus::Problem,
            hashes: vec!["h-passport".into(), "h-payslip".into()],
            rationale: None,
            warnings: vec![
                warning("doc_type", Outcome::Fail, "is a passport", Some(1)),
                warning("period_end", Outcome::Unknown, "no end date found", Some(2)),
                warning("count", Outcome::Fail, "1 of 3 files", None),
            ],
        }]);

        let item = &card.items[0];
        assert_eq!(item.files, ["payslip.pdf"]);
        assert_eq!(item.reason.as_deref(), Some("1 of 3 files"));
        assert_eq!(card.file_count(), 1);
    }

    #[test]
    fn an_exact_file_shows_every_failed_check() {
        let mut pack = parse_pack(PACK_YAML).unwrap();
        pack.requirements[0].by_file = true;
        let plan = VerifiedPlan {
            pack_id: "test".into(),
            as_of: "2026-12-11".parse().unwrap(),
            items: vec![VerifiedItem {
                requirement_id: "passport".into(),
                status: ItemStatus::Problem,
                hashes: vec!["h-passport".into()],
                rationale: None,
                warnings: vec![
                    warning("not_expired", Outcome::Fail, "expired 2021-04-01", None),
                    warning("issued", Outcome::Unknown, "no issue date found", None),
                    warning("name", Outcome::Fail, "is in another name", None),
                ],
            }],
        };
        let card = plan_card(&pack, &plan, 1, &HashMap::new(), None);
        assert_eq!(
            card.items[0].reason.as_deref(),
            Some("expired 2021-04-01; is in another name")
        );
    }

    #[test]
    fn an_unchecked_file_is_the_reason_when_nothing_failed() {
        let card = card(vec![VerifiedItem {
            requirement_id: "passport".into(),
            status: ItemStatus::Problem,
            hashes: vec!["h-passport".into()],
            rationale: None,
            warnings: vec![warning(
                "not_expired",
                Outcome::Unknown,
                "no expiry date found",
                Some(1),
            )],
        }]);

        assert_eq!(
            card.items[0].reason.as_deref(),
            Some("passport.pdf: no expiry date found")
        );
    }

    #[test]
    fn a_problem_from_a_file_left_out_still_gets_a_reason() {
        // Three good payslips and a passport: only the passport failed, and it is dropped.
        let card = card(vec![VerifiedItem {
            requirement_id: "payslips".into(),
            status: ItemStatus::Problem,
            hashes: vec!["h-payslip".into(), "h-passport".into()],
            rationale: None,
            warnings: vec![warning(
                "doc_type",
                Outcome::Fail,
                "passport is not an accepted type (accepts: payslip)",
                Some(2),
            )],
        }]);

        let item = &card.items[0];
        assert_eq!(item.files, ["payslip.pdf"]);
        assert_eq!(
            item.reason.as_deref(),
            Some("passport.pdf is not copied: passport is not an accepted type (accepts: payslip)")
        );
    }
}
