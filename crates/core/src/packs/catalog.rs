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

    /// The default rules of `doc_type`: empty for a type with nothing to check (`other`),
    /// `None` for one the file leaves out.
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
    /// nothing to check is refused here: `with_files` takes the exact file instead.
    pub fn custom(&self, doc_types: &[DocType]) -> Result<Pack, PackError> {
        if doc_types.is_empty() {
            return Err(PackError::NoRequirements {
                pack: CUSTOM_PACK_ID.to_string(),
            });
        }
        let mut requirements: Vec<Requirement> = Vec::new();
        for &doc_type in doc_types {
            let slot = self.slot(doc_type)?;
            if requirements.iter().any(|req| req.id == slot.id) {
                return Err(PackError::DuplicateRequirement {
                    requirement: slot.id,
                });
            }
            requirements.push(slot);
        }
        Ok(Pack {
            id: CUSTOM_PACK_ID.to_string(),
            name: custom_name(&requirements),
            requirements,
        })
    }

    /// A slot for one type with its default rules. A type with nothing to check is refused.
    pub fn slot(&self, doc_type: DocType) -> Result<Requirement, PackError> {
        let rules = self.default_rules(doc_type)?;
        let id = doc_type.as_str().to_string();
        if rules.is_empty() {
            return Err(PackError::NeedsExactFile { doc_type: id });
        }
        Ok(Requirement {
            label: id.replace('_', " "),
            id,
            doc_types: vec![doc_type],
            count: 1,
            optional: false,
            by_file: false,
            rules: rules.to_vec(),
        })
    }

    /// A slot for "ID": a passport or a driving licence, as in the rental pack.
    pub fn photo_id(&self) -> Result<Requirement, PackError> {
        Ok(Requirement {
            id: "photo_id".to_string(),
            label: "photo ID".to_string(),
            doc_types: vec![DocType::Passport, DocType::DrivingLicence],
            ..self.slot(DocType::Passport)?
        })
    }

    /// `pack` with one more slot, last. It gets another id if the pack already has this one.
    pub fn with_slot(&self, pack: &Pack, mut slot: Requirement) -> Pack {
        let mut pack = pack.clone();
        slot.id = free_id(&pack.requirements, &slot.id);
        pack.requirements.push(slot);
        if pack.id == CUSTOM_PACK_ID {
            pack.name = custom_name(&pack.requirements);
        }
        pack
    }

    /// `base` (`None`: an empty custom pack) with one more slot for each exact file the user
    /// asked for, given its type. A type that has checks keeps them.
    pub fn with_files(&self, base: Option<Pack>, files: &[DocType]) -> Result<Pack, PackError> {
        let mut pack = base.unwrap_or(Pack {
            id: CUSTOM_PACK_ID.to_string(),
            name: String::new(),
            requirements: Vec::new(),
        });
        for &doc_type in files {
            let rules = self.default_rules(doc_type)?;
            let name = if rules.is_empty() {
                "file"
            } else {
                doc_type.as_str()
            };
            pack.requirements.push(Requirement {
                id: free_id(&pack.requirements, name),
                label: name.replace('_', " "),
                doc_types: vec![doc_type],
                count: 1,
                optional: false,
                by_file: true,
                rules: rules.to_vec(),
            });
        }
        if pack.id == CUSTOM_PACK_ID {
            pack.name = custom_name(&pack.requirements);
        }
        Ok(pack)
    }

    fn default_rules(&self, doc_type: DocType) -> Result<&[Rule], PackError> {
        self.defaults
            .of(doc_type)
            .ok_or_else(|| PackError::NoDefaults {
                doc_type: doc_type.as_str().to_string(),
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

/// "Custom pack: passport, right to rent, 2 files": files with no checks are only counted.
fn custom_name(requirements: &[Requirement]) -> String {
    let (unchecked, checked): (Vec<_>, Vec<_>) = requirements
        .iter()
        .partition(|req| req.by_file && req.rules.is_empty());
    let mut parts: Vec<String> = checked.iter().map(|req| req.label.clone()).collect();
    match unchecked.len() {
        0 => {}
        1 => parts.push("1 file".to_string()),
        n => parts.push(format!("{n} files")),
    }
    format!("Custom pack: {}", parts.join(", "))
}

/// `name`, or `name-2`, `name-3`... if the pack already has a slot with that id.
fn free_id(requirements: &[Requirement], name: &str) -> String {
    let mut id = name.to_string();
    let mut n = 2;
    while requirements.iter().any(|req| req.id == id) {
        id = format!("{name}-{n}");
        n += 1;
    }
    id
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
    fn every_type_but_receipt_and_other_has_checks_and_each_names_the_owner() {
        let packs = shipped();
        for doc_type in DocType::ALL {
            let rules = packs.defaults().of(doc_type);
            let rules = rules.unwrap_or_else(|| panic!("{doc_type:?} has no defaults"));
            if doc_type == DocType::Receipt || doc_type == DocType::Other {
                assert!(rules.is_empty());
            } else {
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
            by_file: false,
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
            by_file: false,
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
    fn a_custom_pack_refuses_no_types_a_repeat_and_types_with_no_checks() {
        let packs = shipped();
        assert!(matches!(
            packs.custom(&[]),
            Err(PackError::NoRequirements { .. })
        ));
        assert!(matches!(
            packs.custom(&[DocType::P60, DocType::P60]),
            Err(PackError::DuplicateRequirement { .. })
        ));
        for doc_type in [DocType::Other, DocType::Receipt] {
            let error = packs.custom(&[doc_type]).unwrap_err().to_string();
            assert!(error.contains("ask in the chat for the exact"), "{error}");
        }
    }

    #[test]
    fn exact_files_get_a_slot_each_and_keep_their_types_checks() {
        let packs = shipped();
        let base = packs.custom(&[DocType::RightToRent]).unwrap();
        let pack = packs
            .with_files(
                Some(base),
                &[
                    DocType::Other,
                    DocType::Receipt,
                    DocType::Passport,
                    DocType::Passport,
                ],
            )
            .unwrap();
        let ids: Vec<&str> = pack.requirements.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            ["right_to_rent", "file", "file-2", "passport", "passport-2"]
        );
        assert_eq!(
            pack.name,
            "Custom pack: right to rent, passport, passport, 2 files"
        );
        assert!(pack.requirements[1].rules.is_empty());
        assert_eq!(
            pack.requirements[3].rules,
            packs.defaults().of(DocType::Passport).unwrap()
        );
    }

    #[test]
    fn exact_files_go_in_a_named_pack_or_alone() {
        let packs = shipped();
        let rental = packs.named("rental").unwrap();
        let slots = rental.requirements.len();
        let pack = packs.with_files(Some(rental), &[DocType::Other]).unwrap();
        assert_eq!(
            (pack.id.as_str(), pack.name.as_str()),
            ("rental", "Rental application")
        );
        assert_eq!(pack.requirements.len(), slots + 1);

        let alone = packs.with_files(None, &[DocType::Other]).unwrap();
        assert_eq!(alone.name, "Custom pack: 1 file");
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
            Err(PackError::NoDefaults { .. })
        ));
    }

    #[test]
    fn a_bad_defaults_file_is_refused() {
        assert!(DocTypeRules::parse("mortgage: [most_recent]").is_err());
        assert!(DocTypeRules::parse("passport: [most_recent, most_recent]").is_err());
        assert!(DocTypeRules::parse("passport: [newest]").is_err());
    }
}
