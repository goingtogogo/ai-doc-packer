//! `change_pack`: changes the plan on the user's screen and keeps the rest. Asked to build
//! the whole pack again, a small model forgot one of two changes.

use serde_json::{Value, json};

use super::args::{AskedFile, AskedType, ChangeArgs, How};
use super::reasons::{type_words, why_empty};
use super::{LEFT_OUT, Proposal, Session, error, plan_item};
use crate::packs::{Pack, PackError, Packs, Requirement};
use crate::picker::pick;
use crate::planner::{PlanDoc, PlanItem};
use crate::provider::loose_doc_type;
use crate::rules::plain_words;
use crate::types::DocType;

impl Session {
    /// `asked`, with "photo ID" as the paper the user named, if they named one and wrote no
    /// "ID": for "my passport" a model gave `photo_id` and got the driving licence.
    pub(super) fn meant(&self, asked: &[AskedType]) -> Vec<AskedType> {
        let words = plain_words(&self.asked);
        let wrote = |options: &[&str]| words.iter().any(|word| options.contains(&word.as_str()));
        let named = match (wrote(&["passport"]), wrote(&["licence", "license"])) {
            _ if wrote(&["id"]) => None,
            (true, false) => Some(DocType::Passport),
            (false, true) => Some(DocType::DrivingLicence),
            _ => None,
        };
        let mut meant = Vec::new();
        for asked in asked {
            let asked = match (asked, named) {
                (AskedType::PhotoId(_), Some(named)) => AskedType::Type(named),
                _ => *asked,
            };
            // "ID" and "passport" are now the same, and a pack takes each type once.
            if !meant.contains(&asked) {
                meant.push(asked);
            }
        }
        meant
    }

    pub(super) fn change_pack(&self, args: &ChangeArgs) -> Value {
        self.changed_pack(args).unwrap_or_else(|answer| answer)
    }

    fn changed_pack(&self, args: &ChangeArgs) -> Result<Value, Value> {
        let documents = self.documents();
        let Some(before) = self.proposal().or_else(|| self.current.clone()) else {
            return Err(error(no_plan_yet(&args.take_out)));
        };
        let Some(packs) = &self.packs else {
            return Err(error("packs are not available here"));
        };
        if args.put_in.is_empty() && args.files.is_empty() && args.take_out.is_empty() {
            return Err(error("say what to put in or take out"));
        }
        let mut types = Vec::new();
        for paper in &args.put_in {
            let meant = self.meant(&[paper.doc_type]);
            types.extend(meant.into_iter().map(|doc_type| (doc_type, paper.how)));
        }
        let mut files = Vec::new();
        for file in &args.files {
            let asked = AskedFile::Quoted {
                id: file.id.clone(),
                user_words: file.user_words.clone(),
            };
            let found = self.asked_files(&[asked], &documents)?;
            files.extend(found.into_iter().map(|doc| (doc, file.how)));
        }

        let mut after = before.clone();
        for name in &args.take_out {
            take_out(&mut after, name, &documents)?;
        }
        // All swaps make room first, so papers of one call never push each other out.
        for (asked, how) in &types {
            if *how == How::Swap {
                empty_slot(&mut after, |req| takes_type(req, *asked));
            }
        }
        for (doc, how) in &files {
            if *how == How::Swap {
                // Also for a file that fails a check: it gets its own slot, and the old one goes.
                let doc_type = AskedType::Type(doc.fields.doc_type);
                empty_slot(&mut after, |req| {
                    req.count == 1 && takes_type(req, doc_type)
                });
            }
        }
        for (asked, _) in &types {
            self.put_in_type(&mut after, *asked, packs, &documents)?;
        }
        for (doc, _) in &files {
            self.put_in_file(&mut after, doc, packs, &documents)?;
        }
        let changed = differences(&before.items, &after.items, &documents);
        if changed.is_empty() {
            return Err(error(
                "that changes nothing: the plan already is what these arguments ask for",
            ));
        }
        self.accept(after.pack, after.items, after.target, &documents, &changed)
    }

    /// Puts the rules' choice of this type in the slot that takes it, next to what it holds,
    /// or in a new slot.
    fn put_in_type(
        &self,
        plan: &mut Proposal,
        asked: AskedType,
        packs: &Packs,
        documents: &[PlanDoc],
    ) -> Result<(), Value> {
        let slot = match asked {
            AskedType::PhotoId(_) => packs.photo_id().map_err(|e| error(e.to_string()))?,
            AskedType::Type(doc_type) => {
                let known = plan
                    .pack
                    .requirements
                    .iter()
                    .find(|req| takes_type(req, asked));
                match known {
                    // Only this type, though the slot may take others: "my passport" in Photo ID.
                    Some(req) => Requirement {
                        doc_types: vec![doc_type],
                        ..req.clone()
                    },
                    None => packs.slot(doc_type).map_err(needs_file)?,
                }
            }
        };
        let picked = pick(&slot, &self.offered, self.as_of, &self.owner);
        let chosen: Vec<&PlanDoc> = picked
            .chosen
            .iter()
            .filter_map(|(o, _)| documents.iter().find(|doc| doc.hash == o.candidate.hash))
            .collect();
        if chosen.is_empty() {
            return Err(json!({
                "done": false,
                "next_step": "tell the user the plan did not change, and why",
                "why": why_empty(&slot, &picked, documents, &self.owner),
            }));
        }
        // An exact file the user asked for keeps its own slot, whatever its id.
        let is_known = |id: &str| {
            let mut slots = plan.pack.requirements.iter();
            slots.any(|req| req.id == id && !req.by_file)
        };
        let known = is_known(&slot.id);
        if !known {
            plan.pack = packs.with_slot(&plan.pack, slot.clone());
        }
        let slot = match plan.pack.requirements.last() {
            Some(added) if !known => added,
            _ => &slot,
        };
        let mut items = plan.items.iter_mut();
        match items.find(|item| item.requirement_id == slot.id) {
            Some(before) => {
                let docs = self.joined(before, &chosen, documents);
                *before = plan_item(slot, &docs, "The type you asked for.");
            }
            None => plan
                .items
                .push(plan_item(slot, &chosen, "The type you asked for.")),
        }
        Ok(())
    }

    /// What a slot holds, then `new`. A scan and its PDF are one document: the new one stays.
    fn joined<'a>(
        &self,
        before: &PlanItem,
        new: &[&'a PlanDoc],
        documents: &'a [PlanDoc],
    ) -> Vec<&'a PlanDoc> {
        let mut docs: Vec<&PlanDoc> = before
            .hashes
            .iter()
            .filter_map(|hash| documents.iter().find(|doc| &doc.hash == hash))
            .filter(|old| {
                !new.iter()
                    .any(|new| old.hash == new.hash || self.same_document(old, new))
            })
            .collect();
        docs.extend(new);
        docs
    }

    fn put_in_file(
        &self,
        plan: &mut Proposal,
        doc: &PlanDoc,
        packs: &Packs,
        documents: &[PlanDoc],
    ) -> Result<(), Value> {
        if plan
            .items
            .iter()
            .any(|item| item.hashes.contains(&doc.hash))
        {
            return Ok(());
        }
        let mut slots = plan.pack.requirements.iter();
        let doc_type = AskedType::Type(doc.fields.doc_type);
        let slot =
            slots.find(|req| req.count == 1 && takes_type(req, doc_type) && self.fits(req, doc));
        if let Some(slot) = slot
            && let Some(item) = plan
                .items
                .iter_mut()
                .find(|item| item.requirement_id == slot.id)
        {
            let docs = self.joined(item, &[doc], documents);
            *item = plan_item(slot, &docs, "The file you asked for.");
            return Ok(());
        }
        let pack = packs
            .with_files(Some(plan.pack.clone()), &[doc.fields.doc_type])
            .map_err(|e| error(e.to_string()))?;
        if let Some(slot) = pack.requirements.last() {
            plan.items
                .push(plan_item(slot, &[doc], "The file you asked for."));
        }
        plan.pack = pack;
        Ok(())
    }
}

/// True when a paper of this type goes in this slot. A slot made for one exact file takes no
/// other.
fn takes_type(req: &Requirement, asked: AskedType) -> bool {
    !req.by_file
        && match asked {
            AskedType::PhotoId(_) => req.id == "photo_id",
            AskedType::Type(doc_type) => req.doc_types.contains(&doc_type),
        }
}

/// Empties the slot a swapped paper goes in.
fn empty_slot(plan: &mut Proposal, takes: impl Fn(&Requirement) -> bool) {
    let Some(slot) = plan.pack.requirements.iter().find(|req| takes(req)) else {
        return;
    };
    for item in &mut plan.items {
        if item.requirement_id == slot.id {
            item.doc_ids.clear();
            item.hashes.clear();
            item.rationale = LEFT_OUT.to_string();
        }
    }
}

/// Repeats what to leave out: told only to build a plan first, the model forgot it, and
/// said the P60 was out while it was in.
fn no_plan_yet(take_out: &[String]) -> String {
    if take_out.is_empty() {
        return "there is no plan to change yet: call propose_pack to build one".to_string();
    }
    format!(
        "there is no plan to change yet: call propose_pack to build it, with leave_out {}",
        json!(take_out)
    )
}

fn needs_file(problem: PackError) -> Value {
    match problem {
        PackError::NeedsExactFile { doc_type } => error(format!(
            "find the exact `{doc_type}` with search_documents and put its id in `files`"
        )),
        problem => error(problem.to_string()),
    }
}

/// Takes out one document (`d7`), a whole slot ("bank statements") or the documents of one
/// type ("driving licence").
fn take_out(plan: &mut Proposal, name: &str, documents: &[PlanDoc]) -> Result<(), Value> {
    let doc_type = loose_doc_type(name).or_else(|| loose_doc_type(name.trim_end_matches('s')));
    let words = plain_words(name);
    let is_slot = |req: &Requirement| {
        let id = plain_words(&req.id);
        !words.is_empty() && words.iter().all(|word| id.contains(word))
    };
    let is_document = |hash: &str| {
        documents.iter().any(|doc| {
            doc.hash == hash && (doc.id == name || Some(doc.fields.doc_type) == doc_type)
        })
    };
    let mut found = false;
    for item in &mut plan.items {
        let whole_slot = plan
            .pack
            .requirements
            .iter()
            .any(|req| req.id == item.requirement_id && is_slot(req));
        let kept: Vec<(String, String)> = item
            .doc_ids
            .iter()
            .cloned()
            .zip(item.hashes.iter().cloned())
            .filter(|(_, hash)| !whole_slot && !is_document(hash))
            .collect();
        if whole_slot || kept.len() < item.hashes.len() {
            found = true;
            (item.doc_ids, item.hashes) = kept.into_iter().unzip();
            if item.hashes.is_empty() {
                item.rationale = LEFT_OUT.to_string();
            }
        }
    }
    if !found {
        return Err(error(format!(
            "`{name}` is not in the plan; its slots are {}",
            slot_ids(&plan.pack)
        )));
    }
    // A slot made for one exact file has no meaning without it.
    let empty: Vec<String> = plan
        .items
        .iter()
        .filter(|item| item.hashes.is_empty())
        .map(|item| item.requirement_id.clone())
        .collect();
    plan.pack
        .requirements
        .retain(|req| !req.by_file || !empty.contains(&req.id));
    let slots = &plan.pack.requirements;
    plan.items
        .retain(|item| slots.iter().any(|req| req.id == item.requirement_id));
    Ok(())
}

pub(super) fn slot_ids(pack: &Pack) -> String {
    let ids: Vec<&str> = pack
        .requirements
        .iter()
        .map(|req| req.id.as_str())
        .collect();
    ids.join(", ")
}

/// What really changed, from the two plans: "took out the driving licence [d7]".
fn differences(before: &[PlanItem], after: &[PlanItem], documents: &[PlanDoc]) -> Vec<String> {
    let has = |items: &[PlanItem], hash: &str| {
        items
            .iter()
            .any(|item| item.hashes.iter().any(|known| known == hash))
    };
    let said = |verb: &str, doc: &PlanDoc| {
        format!(
            "{verb} the {} [{}]",
            type_words(doc.fields.doc_type),
            doc.id
        )
    };
    let mut changed = Vec::new();
    for doc in documents {
        match (has(before, &doc.hash), has(after, &doc.hash)) {
            (true, false) => changed.push(said("took out", doc)),
            (false, true) => changed.push(said("put in", doc)),
            _ => {}
        }
    }
    changed
}

/// The types `change_pack` and `propose_pack` take: a document type, or `photo_id`.
pub(super) fn split_types(asked: &[AskedType]) -> (Vec<DocType>, bool) {
    let types: Vec<DocType> = asked
        .iter()
        .filter_map(|asked| match asked {
            AskedType::Type(doc_type) => Some(*doc_type),
            AskedType::PhotoId(_) => None,
        })
        .collect();
    // "ID, my passport" is one paper, not two.
    let photo_id = types.len() < asked.len()
        && !types.contains(&DocType::Passport)
        && !types.contains(&DocType::DrivingLicence);
    (types, photo_id)
}
