//! Packs by id, and custom packs of one slot per document type. A named pack gets type
//! defaults only for rules it doesn't name, so its stricter rules win.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_yaml_ng::Value;

use super::{Pack, PackError, Requirement, Rule, load_pack, parse_rule};
use crate::types::DocType;

/// The default rules file, relative to the packs folder. In a folder of its own, so a
/// reader that loads every `*.yaml` in the packs folder as a pack never sees it.
pub const DOC_TYPES_FILE: &str = "types/doc-types.yaml";

/// The id every custom pack has. Not a valid file name for a named pack (no `custom.yaml`
/// is shipped), and the plan records it like any pack id.
pub const CUSTOM_PACK_ID: &str = "custom";

/// The default rules of each document type.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DocTypeRules {
    rules: BTreeMap<DocType, Vec<Rule>>,
}

impl DocTypeRules {
    /// Parses the defaults file: `passport: [not_expired, most_recent]`, one line a type.
    pub fn parse(yaml: &str) -> Result<DocTypeRules, PackError> {
        let raw: BTreeMap<String, Vec<Value>> = serde_yaml_ng::from_str(yaml)?;
        let mut rules = BTreeMap::new();
        for (name, values) in raw {
            let Some(doc_type) = DocType::from_name(&name) else {
                return Err(PackError::UnknownDocType {
                    requirement: DOC_TYPES_FILE.to_string(),
                    doc_type: name,
                    valid: super::valid_doc_types(),
                });
            };
            let mut parsed: Vec<Rule> = Vec::new();
            for value in &values {
                let rule = parse_rule(&name, value)?;
                if parsed.iter().any(|r| r.name() == rule.name()) {
                    return Err(PackError::DuplicateRule {
                        requirement: name,
                        rule: rule.name().to_string(),
                    });
                }
                parsed.push(rule);
            }
            rules.insert(doc_type, parsed);
        }
        Ok(DocTypeRules { rules })
    }

    /// The default rules of `doc_type`, or `None` for a type that has no entry and so
    /// cannot be checked (e.g. `other`).
    pub fn of(&self, doc_type: DocType) -> Option<&[Rule]> {
        self.rules.get(&doc_type).map(Vec::as_slice)
    }

    /// `req` with the defaults that every one of its types shares added after its own
    /// rules, unless it already has a rule of that name.
    fn add_to(&self, req: &mut Requirement) {
        let Some((first, others)) = req.doc_types.split_first() else {
            return;
        };
        let shared: Vec<Rule> = self
            .of(*first)
            .unwrap_or_default()
            .iter()
            .filter(|rule| {
                others
                    .iter()
                    .all(|t| self.of(*t).unwrap_or_default().contains(rule))
            })
            .copied()
            .collect();
        for rule in shared {
            if !req.rules.iter().any(|r| r.name() == rule.name()) {
                req.rules.push(rule);
            }
        }
    }
}

/// The packs folder: its named packs and the default rules.
#[derive(Debug, Clone)]
pub struct Packs {
    dir: PathBuf,
    defaults: DocTypeRules,
}

impl Packs {
    /// Opens the packs folder and reads its default rules file. A folder without one
    /// has no defaults: its named packs work, and custom packs are refused.
    pub fn open(dir: &Path) -> Result<Packs, PackError> {
        let path = dir.join(DOC_TYPES_FILE);
        let defaults = match std::fs::read_to_string(&path) {
            Ok(text) => DocTypeRules::parse(&text)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => DocTypeRules::default(),
            Err(source) => return Err(PackError::Read { path, source }),
        };
        Ok(Packs {
            dir: dir.to_path_buf(),
            defaults,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn defaults(&self) -> &DocTypeRules {
        &self.defaults
    }

    /// Loads `<dir>/<id>.yaml`, with the defaults added. Read at run time, not built in,
    /// so an edited or new pack takes effect without a rebuild (spec §5).
    pub fn named(&self, id: &str) -> Result<Pack, PackError> {
        // Only plain ids, so an id like `../x` can never read a file outside the folder.
        let plain = !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !plain {
            return Err(PackError::BadPackId { id: id.to_string() });
        }
        let path = self.dir.join(format!("{id}.yaml"));
        if !path.is_file() {
            return Err(PackError::UnknownPack {
                id: id.to_string(),
                dir: self.dir.clone(),
                available: self.ids()?.join(", "),
            });
        }
        let mut pack = load_pack(&path).map_err(|source| PackError::InvalidPack {
            id: id.to_string(),
            source: Box::new(source),
        })?;
        // The file name is how a pack is asked for; a different `id:` inside would mean
        // evals and the app could name the same pack two ways.
        if pack.id != id {
            return Err(PackError::IdMismatch { path, id: pack.id });
        }
        for req in &mut pack.requirements {
            self.defaults.add_to(req);
        }
        Ok(pack)
    }

    /// A pack with one slot per type, each with its default rules (spec §5). A type with
    /// no defaults cannot be checked, so it is refused.
    pub fn custom(&self, doc_types: &[DocType]) -> Result<Pack, PackError> {
        if doc_types.is_empty() {
            return Err(PackError::NoRequirements {
                pack: CUSTOM_PACK_ID.to_string(),
            });
        }
        let mut requirements: Vec<Requirement> = Vec::new();
        for &doc_type in doc_types {
            let Some(rules) = self.defaults.of(doc_type) else {
                return Err(PackError::NotCheckable {
                    doc_type: doc_type.as_str().to_string(),
                });
            };
            let id = doc_type.as_str().to_string();
            if requirements.iter().any(|req| req.id == id) {
                return Err(PackError::DuplicateRequirement { requirement: id });
            }
            requirements.push(Requirement {
                label: id.replace('_', " "),
                id,
                doc_types: vec![doc_type],
                count: 1,
                optional: false,
                rules: rules.to_vec(),
            });
        }
        let labels: Vec<&str> = requirements.iter().map(|req| req.label.as_str()).collect();
        Ok(Pack {
            id: CUSTOM_PACK_ID.to_string(),
            name: format!("Custom pack: {}", labels.join(", ")),
            requirements,
        })
    }

    /// The ids of the named packs (`*.yaml` in the folder), sorted.
    pub fn ids(&self) -> Result<Vec<String>, PackError> {
        let entries = std::fs::read_dir(&self.dir).map_err(|source| PackError::Read {
            path: self.dir.clone(),
            source,
        })?;
        let mut ids = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|source| PackError::Read {
                    path: self.dir.clone(),
                    source,
                })?
                .path();
            if path.extension().is_some_and(|ext| ext == "yaml")
                && let Some(stem) = path.file_stem()
            {
                ids.push(stem.to_string_lossy().into_owned());
            }
        }
        ids.sort();
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipped() -> Packs {
        Packs::open(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs")).unwrap()
    }

    #[test]
    fn the_defaults_add_nothing_to_the_shipped_packs() {
        let packs = shipped();
        for id in ["uk-visa", "rental"] {
            let as_written = load_pack(&packs.dir().join(format!("{id}.yaml"))).unwrap();
            assert_eq!(packs.named(id).unwrap(), as_written, "{id}");
        }
    }

    #[test]
    fn no_shipped_pack_asks_for_a_receipt() {
        let packs = shipped();
        for id in ["uk-visa", "rental"] {
            for req in packs.named(id).unwrap().requirements {
                assert!(
                    !req.doc_types.contains(&DocType::Receipt),
                    "{id}: {}",
                    req.id
                );
            }
        }
    }

    #[test]
    fn every_type_but_receipt_and_other_has_defaults_and_each_names_the_owner() {
        let packs = shipped();
        for doc_type in DocType::ALL {
            let rules = packs.defaults().of(doc_type);
            if doc_type == DocType::Receipt || doc_type == DocType::Other {
                assert!(rules.is_none());
            } else {
                let rules = rules.unwrap_or_else(|| panic!("{doc_type:?} has no defaults"));
                assert!(rules.contains(&Rule::NameMatchesOwner), "{doc_type:?}");
            }
        }
    }

    #[test]
    fn a_named_pack_gets_shared_defaults_after_its_own_rules() {
        let defaults = DocTypeRules::parse(
            "passport: [not_expired, most_recent, name_matches_owner]\n\
             driving_licence: [not_expired, name_matches_owner]\n\
             utility_bill: [{ max_age_days: 90 }, name_matches_owner]\n",
        )
        .unwrap();
        let mut id = Requirement {
            id: "photo_id".into(),
            label: "Photo ID".into(),
            doc_types: vec![DocType::Passport, DocType::DrivingLicence],
            count: 1,
            optional: false,
            rules: vec![Rule::MostRecent],
        };
        defaults.add_to(&mut id);
        // most_recent is not shared by both types; the pack's own stays first.
        assert_eq!(
            id.rules,
            [Rule::MostRecent, Rule::NotExpired, Rule::NameMatchesOwner]
        );
        // A stricter rule of the same name is kept, not doubled.
        let mut bill = Requirement {
            id: "bill".into(),
            label: "Bill".into(),
            doc_types: vec![DocType::UtilityBill],
            count: 1,
            optional: false,
            rules: vec![Rule::MaxAgeDays(30)],
        };
        defaults.add_to(&mut bill);
        assert_eq!(bill.rules, [Rule::MaxAgeDays(30), Rule::NameMatchesOwner]);
    }

    #[test]
    fn a_custom_pack_has_one_slot_per_type_with_its_defaults() {
        let packs = shipped();
        let pack = packs.custom(&[DocType::Passport, DocType::Evisa]).unwrap();
        assert_eq!(pack.id, CUSTOM_PACK_ID);
        assert_eq!(pack.name, "Custom pack: passport, evisa");
        let bill = packs.custom(&[DocType::UtilityBill]).unwrap();
        assert_eq!(bill.name, "Custom pack: utility bill");
        let ids: Vec<&str> = pack.requirements.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["passport", "evisa"]);
        let passport = &pack.requirements[0];
        assert_eq!(passport.count, 1);
        assert_eq!(passport.doc_types, [DocType::Passport]);
        assert_eq!(
            passport.rules,
            [Rule::NotExpired, Rule::MostRecent, Rule::NameMatchesOwner]
        );
    }

    #[test]
    fn a_custom_pack_refuses_no_types_a_repeat_and_unchecked_types() {
        let packs = shipped();
        assert!(matches!(
            packs.custom(&[]),
            Err(PackError::NoRequirements { .. })
        ));
        assert!(matches!(
            packs.custom(&[DocType::P60, DocType::P60]),
            Err(PackError::DuplicateRequirement { .. })
        ));
        let error = packs.custom(&[DocType::Other]).unwrap_err().to_string();
        assert!(error.contains("`other` cannot be checked"), "{error}");
        let error = packs.custom(&[DocType::Receipt]).unwrap_err().to_string();
        assert!(error.contains("`receipt` cannot be checked"), "{error}");
    }

    #[test]
    fn named_refuses_odd_ids_and_lists_the_packs_for_an_unknown_one() {
        let packs = shipped();
        for id in ["../packs/uk-visa", "UK-visa", "uk_visa", ""] {
            let error = packs.named(id).unwrap_err().to_string();
            assert!(
                error.contains("may only hold a-z, 0-9 and `-`"),
                "{id}: {error}"
            );
        }
        let error = packs.named("mortgage").unwrap_err().to_string();
        assert!(error.contains("(available: rental, uk-visa)"), "{error}");
    }

    #[test]
    fn a_folder_without_defaults_has_named_packs_but_no_custom_ones() {
        let dir = tempfile::tempdir().unwrap();
        let shipped = shipped();
        std::fs::copy(
            shipped.dir().join("rental.yaml"),
            dir.path().join("rental.yaml"),
        )
        .unwrap();
        let packs = Packs::open(dir.path()).unwrap();
        assert_eq!(packs.named("rental").unwrap().id, "rental");
        assert!(matches!(
            packs.custom(&[DocType::Passport]),
            Err(PackError::NotCheckable { .. })
        ));
    }

    #[test]
    fn a_bad_defaults_file_is_refused() {
        assert!(DocTypeRules::parse("mortgage: [most_recent]").is_err());
        assert!(DocTypeRules::parse("passport: [most_recent, most_recent]").is_err());
        assert!(DocTypeRules::parse("passport: [newest]").is_err());
    }
}
