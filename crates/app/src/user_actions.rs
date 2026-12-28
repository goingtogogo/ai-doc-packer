//! The user's own moves, renames, copies (ADR 0009), filled copies of forms (ADR 0010) and
//! hand-set types (#156): run on a background thread through core, and put into words for the
//! status.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context as _;
use doc_packer_core::apply::ApplyError;
use doc_packer_core::db::{DbError, IndexDb, LoggedAction};
use doc_packer_core::file_actions::{
    ActionError, ActionKind, ActionReport, ActionUndoReport, DoneFile, KeptAction, KeptCopy,
    SkipReason, SkippedFile, UndoKeep, copy_dropped_files, copy_files, move_files,
    remove_unfinished_copies, rename_file, save_filled_copy, undo_action,
};
use doc_packer_core::index::{file_name, hash_file};
use doc_packer_core::types::DocType;

use crate::footer::{Cause, FooterMessage, fit};

/// What the user asked the list to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAction {
    /// Drag onto a folder, or ⌘X then ⌘V.
    Move {
        files: Vec<PathBuf>,
        target: PathBuf,
    },
    /// ⌘C then ⌘V.
    Copy {
        files: Vec<PathBuf>,
        target: PathBuf,
    },
    /// Dropped from Finder: copied, from any folder.
    CopyDropped {
        files: Vec<PathBuf>,
        target: PathBuf,
    },
    /// Enter, a new name, Enter.
    Rename { file: PathBuf, new_name: String },
    /// A type picked from the tag's menu. Only the index changes, never the file.
    SetType { file: PathBuf, doc_type: DocType },
    /// "Save a filled copy" in the preview.
    SaveFilled { original: PathBuf, pdf: PdfBytes },
}

/// A PDF in memory: a form, empty or filled in.
#[derive(Clone, PartialEq, Eq)]
pub struct PdfBytes(pub Arc<Vec<u8>>);

/// What the user typed must never end up in a log.
impl std::fmt::Debug for PdfBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PdfBytes")
    }
}

impl FileAction {
    /// What the footer says while files are copied; `None` for what takes no time.
    pub fn copying_text(&self) -> Option<String> {
        let (FileAction::Copy { files, target } | FileAction::CopyDropped { files, target }) = self
        else {
            return None;
        };
        let copying = format!("Copying {}", count_text(files.len()));
        Some(fit(format!("{copying} to {}", file_name(target)), copying))
    }

    /// For the message if nothing was done.
    pub fn if_failed(&self) -> IfFailed {
        let choose_another = "the folder is gone; choose another folder";
        let (not_done, folder_gone) = match self {
            FileAction::Move { .. } => ("Not moved", choose_another),
            FileAction::Copy { .. } | FileAction::CopyDropped { .. } => {
                ("Not copied", choose_another)
            }
            FileAction::Rename { .. } => (
                "Not renamed",
                "its folder is gone; check its disk, then try again",
            ),
            FileAction::SetType { .. } => ("Type not saved", choose_another),
            FileAction::SaveFilled { .. } => (COPY_NOT_SAVED, choose_another),
        };
        IfFailed {
            not_done,
            folder_gone,
        }
    }
}

/// What to say about an action that did nothing at all.
#[derive(Debug, Clone, Copy)]
pub struct IfFailed {
    /// How the message starts.
    not_done: &'static str,
    /// What happened and what to do if its folder is no longer there.
    folder_gone: &'static str,
}

/// Drops from Finder that came while the index was in use, oldest first: they run after it.
#[derive(Debug, Default)]
pub struct WaitingDrops(VecDeque<FileAction>);

impl WaitingDrops {
    pub fn add(&mut self, action: FileAction) {
        self.0.push_back(action);
    }

    /// The drop to run now, if any; none while the index is `busy`.
    pub fn next(&mut self, busy: bool) -> Option<FileAction> {
        if busy { None } else { self.0.pop_front() }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// "2 files waiting to be copied", for the footer.
    pub fn text(&self) -> Option<String> {
        let count: usize = self
            .0
            .iter()
            .map(|action| match action {
                FileAction::CopyDropped { files, .. } => files.len(),
                _ => 0,
            })
            .sum();
        (count > 0).then(|| format!("{} waiting to be copied", count_text(count)))
    }
}

/// The path a file had, and the one it has now.
pub type Moved = (PathBuf, PathBuf);

/// Where the file is after these moves, which are in the order they were made.
pub fn new_path(path: PathBuf, moved: &[Moved]) -> PathBuf {
    let follow = |path, (from, to): &Moved| if path == *from { to.clone() } else { path };
    moved.iter().fold(path, follow)
}

/// What an action did, for the status line and ⌘Z.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionOutcome {
    /// Set when at least one file moved or was copied, so there is something to undo.
    pub operation_id: Option<i64>,
    /// The action's paths inside the added folders, so ⌘Z can forget it when one is removed.
    pub paths: Vec<PathBuf>,
    /// The files the user moved or renamed.
    pub moved: Vec<Moved>,
    pub message: FooterMessage,
    /// About files that were done, but another app changed them at once.
    pub kept: Option<FooterMessage>,
}

/// Runs `action` inside the added `roots`. Blocking: call it on a background thread.
pub fn run_action(
    db_path: &Path,
    roots: &[PathBuf],
    action: &FileAction,
) -> anyhow::Result<ActionOutcome> {
    let open = || IndexDb::open(db_path);
    let (verb, report) = match action {
        FileAction::SetType { file, doc_type } => return set_type(&open()?, file, *doc_type),
        FileAction::Move { files, target } => {
            ("Moved", move_files(&open()?, roots, files, target)?)
        }
        FileAction::Copy { files, target } => {
            ("Copied", copy_files(&open()?, roots, files, target)?)
        }
        FileAction::CopyDropped { files, target } => {
            return Ok(run_drop(db_path, roots, files, target));
        }
        FileAction::SaveFilled { original, pdf } => {
            let saved = open()
                .map_err(ActionError::from)
                .and_then(|db| save_filled(&db, roots, original, &pdf.0));
            return Ok(saved.unwrap_or_else(|err| ActionOutcome {
                operation_id: None,
                paths: Vec::new(),
                moved: Vec::new(),
                message: save_error(&err),
                kept: None,
            }));
        }
        FileAction::Rename { file, new_name } => {
            ("Renamed", rename_file(&open()?, roots, file, new_name)?)
        }
    };
    let mut outcome = outcome(verb, &report);
    if matches!(action, FileAction::Move { .. } | FileAction::Rename { .. }) {
        let done = report.done.into_iter();
        outcome.moved = done.map(|file| (file.from, file.to)).collect();
    }
    Ok(outcome)
}

fn save_filled(
    db: &IndexDb,
    roots: &[PathBuf],
    original: &Path,
    pdf: &[u8],
) -> Result<ActionOutcome, ActionError> {
    let report = save_filled_copy(db, roots, original, pdf)?;
    Ok(filled_outcome(&report, original))
}

fn filled_outcome(report: &ActionReport, original: &Path) -> ActionOutcome {
    let mut outcome = outcome("Saved", report);
    let name = file_name(original);
    if let [saved] = report.done.as_slice() {
        let copy = file_name(&saved.to);
        outcome.message = FooterMessage::done(
            Cause::FileAction,
            "Copy saved next to the form",
            format!("Saved {copy} next to {name}"),
        );
    }
    if let [skipped] = report.skipped.as_slice() {
        if let SkipReason::ChangedMeanwhile(copy) = &skipped.reason {
            outcome.message = FooterMessage::problem(
                Cause::KeptFile,
                "There is a copy, but another app changed it; check it in Finder",
                format!(
                    "There is a filled copy of {name}, but another app changed it at the same \
                     time, and ⌘Z can't undo it. Check it in Finder: {}",
                    copy.display()
                ),
            );
            return outcome;
        }
        // The copy always goes next to the form, so there is no other folder to choose.
        let (short, why) = match skipped.reason {
            SkipReason::FolderRefused => (
                "allow saving in its folder in Finder (⌘I)",
                "not saved, files can't be saved in its folder; change the folder's permissions \
                 in Finder (⌘I), then try again"
                    .to_string(),
            ),
            SkipReason::FolderMoved => (
                "its folder is gone; check its disk, then try again",
                "not saved, its folder is no longer there; check that its disk is connected, \
                 then try again"
                    .to_string(),
            ),
            _ => (
                short_skip("Saved", &skipped.reason),
                full_skip("Saved", &skipped.reason),
            ),
        };
        outcome.message = FooterMessage::problem(
            Cause::FileAction,
            format!("{COPY_NOT_SAVED}: {short}"),
            format!("The filled copy of {name}: {why}"),
        );
    }
    outcome
}

/// Removes what a copy left behind if the app quit half-way, and says what it kept because
/// the original is gone. Blocking: call it at start, on a background thread.
pub fn clean_up(db_path: &Path, roots: &[PathBuf]) -> anyhow::Result<Option<FooterMessage>> {
    let kept = remove_unfinished_copies(&IndexDb::open(db_path)?, roots)?;
    Ok(kept_message(&kept))
}

fn kept_message(kept: &[KeptCopy]) -> Option<FooterMessage> {
    let short = match kept.len() {
        0 => return None,
        1 => "An unfinished copy is in a hidden file. Point here to find it.".to_string(),
        many => format!("{many} unfinished copies are in hidden files. Point here to find them."),
    };
    // What to do is the same for many files, so it is said once, before their paths.
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for copy in kept {
        add_to_group(&mut groups, what_to_do(copy), where_it_is(copy));
    }
    let lines = groups
        .into_iter()
        .map(|(to_do, places)| format!("{to_do}\n{}", places.join("\n")));
    let full = lines.collect::<Vec<_>>().join("\n");
    Some(FooterMessage::problem(Cause::KeptFile, short, full))
}

fn where_it_is(kept: &KeptCopy) -> String {
    let name = file_name(&kept.original);
    let what = match (kept.filled, &kept.cut_off) {
        (_, Some(_)) if kept.is_pack_pdf => "The whole pack PDF".to_string(),
        (_, None) if kept.is_pack_pdf => "What was saved of a pack PDF".to_string(),
        (true, _) => format!("The filled copy of {name}"),
        (false, Some(_)) => format!("The whole copy of {name}"),
        // It may be cut off too, so it is not called whole.
        (false, None) => format!("What was copied of {name}"),
    };
    let cut_off = match &kept.cut_off {
        Some(cut_off) => format!(" (cut off: {})", file_name(cut_off)),
        None => String::new(),
    };
    format!("{what}{cut_off}: {}", kept.hidden.display())
}

fn what_to_do(kept: &KeptCopy) -> String {
    let why = if kept.is_pack_pdf {
        format!(
            "The app quit while saving a pack PDF, and {}, a document in it, can't be read or has \
             changed, so the PDF is in a hidden file.",
            file_name(&kept.original)
        )
    } else if kept.filled {
        "The app quit while saving a filled copy, so it is in a hidden file.".to_string()
    } else {
        "The app quit while copying, and the original can't be read or has changed, so the copy \
         is in a hidden file."
            .to_string()
    };
    let to_keep = match (&kept.cut_off, kept.filled) {
        (Some(_), _) => {
            "delete the cut-off file next to it, then rename the hidden file to that name. If you \
             don't need it, delete both."
        }
        (None, _) if kept.is_pack_pdf => {
            "rename it to pack.pdf and check that it opens. If you don't need it, delete it."
        }
        (None, true) => "rename it to a name that ends in .pdf. If you don't need it, delete it.",
        (None, false) => {
            "rename it to its old name and check that it opens. If you don't need it, delete it."
        }
    };
    format!("{why} To keep it, show hidden files in Finder (⌘⇧.), {to_keep}")
}

/// Copies files dropped from Finder. A failure is a plain message, never the raw error.
fn run_drop(db_path: &Path, roots: &[PathBuf], files: &[PathBuf], target: &Path) -> ActionOutcome {
    let report = IndexDb::open(db_path)
        .map_err(ActionError::from)
        .and_then(|db| copy_dropped_files(&db, roots, files, target));
    match report {
        Ok(report) => {
            let mut outcome = outcome("Copied", &report);
            // The originals may be outside the added folders, and ⌘Z must not forget those.
            outcome.paths = report.done.into_iter().map(|done| done.to).collect();
            outcome
        }
        Err(err) => ActionOutcome {
            operation_id: None,
            paths: Vec::new(),
            moved: Vec::new(),
            message: drop_error(&err, target),
            kept: None,
        },
    }
}

const INDEX_BUSY: &str = "another copy of the app or docpack is using the index; wait for it to \
     finish, then try again";

/// [`INDEX_BUSY`] for the footer.
const BUSY_SHORT: &str = "another copy of the app is busy; try again soon";

const COPY_NOT_SAVED: &str = "Copy not saved";

/// An error for the footer: `what` went wrong and what to do `next`. The error is on hover.
pub fn failure(cause: Cause, what: &str, next: &str, err: &anyhow::Error) -> FooterMessage {
    if is_busy(err) {
        return FooterMessage::problem(
            cause,
            format!("{what}: {BUSY_SHORT}"),
            format!("{what}: {INDEX_BUSY}"),
        );
    }
    let short = format!("{what}: {next}");
    let full = format!("{short}. The reason: {err:#}");
    FooterMessage::problem(cause, short, full)
}

pub fn undo_failure(err: &anyhow::Error) -> FooterMessage {
    let next = "something went wrong; press ⌘Z to try again";
    failure(Cause::FileAction, "Not undone", next, err)
}

/// An action that did nothing at all.
pub fn action_failure(if_failed: IfFailed, err: &anyhow::Error) -> FooterMessage {
    let next = match err.downcast_ref() {
        Some(ActionError::BadName(_)) => "a file can't have this name; choose another",
        Some(ActionError::TargetOutside { .. } | ActionError::TargetNotFolder { .. }) => {
            if_failed.folder_gone
        }
        _ => "something went wrong; try again",
    };
    failure(Cause::FileAction, if_failed.not_done, next, err)
}

/// An error of a move, copy, Apply or undo for the user: plain words if the index was busy.
pub(crate) fn error_text(err: &anyhow::Error) -> String {
    if is_busy(err) {
        INDEX_BUSY.into()
    } else {
        format!("{err:#}")
    }
}

/// Another app or `docpack` was using the index for longer than we wait.
pub(crate) fn is_busy(err: &anyhow::Error) -> bool {
    let db = if let Some(ActionError::Db(db)) = err.downcast_ref() {
        Some(db)
    } else if let Some(ApplyError::Db(db)) = err.downcast_ref() {
        Some(db)
    } else {
        err.downcast_ref::<DbError>()
    };
    db.is_some_and(DbError::is_busy)
}

fn save_error(err: &ActionError) -> FooterMessage {
    let (short, why) = match err {
        ActionError::TargetOutside { .. } | ActionError::TargetNotFolder { .. } => (
            "its folder is gone; bring it back or add it (⌘O)",
            "the form's folder is gone or no longer added; bring it back or add it again (⌘O), \
             then save again",
        ),
        ActionError::Db(err) if err.is_busy() => (BUSY_SHORT, INDEX_BUSY),
        _ => (
            "something went wrong; save it again",
            "something went wrong in the app; save it again",
        ),
    };
    FooterMessage::problem(
        Cause::FileAction,
        format!("{COPY_NOT_SAVED}: {short}"),
        format!("The filled copy was not saved: {why}"),
    )
}

fn drop_error(err: &ActionError, target: &Path) -> FooterMessage {
    let (short, why) = match err {
        ActionError::TargetOutside { .. } | ActionError::TargetNotFolder { .. } => (
            "the folder is gone; drop on another folder",
            format!(
                "the folder {} is gone or no longer added; drop the files on another folder",
                file_name(target)
            ),
        ),
        ActionError::Db(err) if err.is_busy() => (BUSY_SHORT, INDEX_BUSY.into()),
        _ => (
            "something went wrong; drop the files again",
            "something went wrong in the app; drop the files again".into(),
        ),
    };
    FooterMessage::problem(
        Cause::FileAction,
        format!("Not copied: {short}"),
        format!("Not copied: {why}"),
    )
}

/// Saves `doc_type` for `file`'s content, so every copy of it shows the new type. There is
/// no undo step: picking again from the tag changes it back.
fn set_type(db: &IndexDb, file: &Path, doc_type: DocType) -> anyhow::Result<ActionOutcome> {
    let indexed = db
        .files()?
        .into_iter()
        .find(|indexed| indexed.path == file)
        .ok_or_else(|| anyhow::anyhow!("{} is not in the index", file_name(file)))?;
    // Types are kept by content: saved under an old hash, the pick would be lost unseen.
    let now = hash_file(file).with_context(|| format!("cannot read {}", file_name(file)))?;
    let name = file_name(file);
    let message = if now.hash != indexed.hash {
        FooterMessage::problem(
            Cause::FileAction,
            "Type not saved: the file has changed; try again in a moment",
            format!(
                "{name} changed since it was indexed, so its type was not saved; wait a moment, \
                 then pick it again"
            ),
        )
    } else {
        db.set_user_type(&indexed.hash, doc_type)?;
        let label = crate::rows::type_label(doc_type);
        let full = format!("{name} is now tagged {label}");
        FooterMessage::done(Cause::FileAction, "Type changed", full)
    };
    Ok(ActionOutcome {
        operation_id: None,
        paths: Vec::new(),
        moved: Vec::new(),
        message,
        kept: None,
    })
}

/// What an undo did, for the status line and ⌘Z.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub message: FooterMessage,
    /// The files it moved back.
    pub moved: Vec<Moved>,
    /// A file was kept only because the OS refused or its original can't be read right now,
    /// so ⌘Z may try again.
    pub retry_possible: bool,
}

/// Undoes action `operation_id`. Blocking: call it on a background thread.
pub fn undo(db_path: &Path, roots: &[PathBuf], operation_id: i64) -> anyhow::Result<UndoOutcome> {
    let db = IndexDb::open(db_path)?;
    let report = undo_action(&db, roots, operation_id)?;
    let moved = match report.kind {
        ActionKind::Move | ActionKind::Rename => {
            let undone = report.undone.iter().cloned();
            undone.map(|file| (file.to, file.from)).collect()
        }
        ActionKind::Copy | ActionKind::Fill => Vec::new(),
    };
    let logged = db.action_files(operation_id)?;
    let files = logged.map(|(_, files)| files).unwrap_or_default();
    Ok(UndoOutcome {
        message: undo_message(&report, &files),
        moved,
        retry_possible: may_retry(&report),
    })
}

fn may_retry(report: &ActionUndoReport) -> bool {
    report.kept.iter().any(|kept| can_retry(&kept.reason))
}

fn can_retry(reason: &UndoKeep) -> bool {
    matches!(
        reason,
        UndoKeep::Failed(_)
            | UndoKeep::SourceUnreadable
            | UndoKeep::SourceNoPermission
            | UndoKeep::DriveMissing
            | UndoKeep::DiskChanged
            | UndoKeep::Unreadable
            | UndoKeep::IndexBusy
    )
}

fn outcome(verb: &str, report: &ActionReport) -> ActionOutcome {
    let is_changed = |reason: &SkipReason| matches!(reason, SkipReason::ChangedMeanwhile(_));
    let (changed, refused): (Vec<&SkippedFile>, Vec<&SkippedFile>) = report
        .skipped
        .iter()
        .partition(|skip| is_changed(&skip.reason));
    let mut kept = changed_message(&changed);
    let message = match &kept {
        // There is nothing else to tell.
        Some(_) if report.done.is_empty() && refused.is_empty() => kept.take(),
        _ => None,
    };
    ActionOutcome {
        operation_id: (!report.done.is_empty()).then_some(report.operation_id),
        paths: report
            .done
            .iter()
            .flat_map(|done| [done.from.clone(), done.to.clone()])
            .collect(),
        moved: Vec::new(),
        message: message.unwrap_or_else(|| action_message(verb, &report.done, &refused)),
        kept,
    }
}

/// These files were moved or copied, but ⌘Z can't undo them, so nothing else tells the user.
fn changed_message(changed: &[&SkippedFile]) -> Option<FooterMessage> {
    let short = match changed.len() {
        0 => return None,
        1 => "Another app changed the file; check it in Finder".to_string(),
        many => format!("Another app changed {many} files; check them in Finder"),
    };
    let mut lines = vec![
        "Another app changed this at the same time, so it was left as it is and ⌘Z can't undo it. \
         Check it in Finder:"
            .to_string(),
    ];
    lines.extend(changed.iter().map(|skip| match &skip.reason {
        SkipReason::ChangedMeanwhile(now) => now.display().to_string(),
        _ => skip.path.display().to_string(),
    }));
    let full = lines.join("\n");
    Some(FooterMessage::problem(Cause::KeptFile, short, full))
}

/// How many names of files that were only refused show for each reason.
const REFUSED_NAMES: usize = 10;

fn add_to_group(groups: &mut Vec<(String, Vec<String>)>, group: String, item: String) {
    match groups.iter_mut().find(|(name, _)| *name == group) {
        Some((_, items)) => items.push(item),
        None => groups.push((group, vec![item])),
    }
}

/// "Why: a.pdf, b.pdf", one line for each reason. The reason comes first, as the end of a
/// very long text may not fit on the screen.
fn by_reason(files: impl Iterator<Item = (String, String)>, most: usize) -> Vec<String> {
    let mut groups = Vec::new();
    for (name, why) in files {
        add_to_group(&mut groups, why, name);
    }
    let line = |(why, names): (String, Vec<String>)| {
        let shown = &names[..names.len().min(most)];
        let more = match names.len() - shown.len() {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        format!("{}: {}{more}", capitalised(&why), shown.join(", "))
    };
    groups.into_iter().map(line).collect()
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn action_message(verb: &str, done: &[DoneFile], refused: &[&SkippedFile]) -> FooterMessage {
    let mut lines = Vec::new();
    match done {
        [] => {}
        [one] => lines.push(format!(
            "{verb} {} to {}",
            file_name(&one.from),
            where_to(verb, &one.from, &one.to)
        )),
        [first, ..] => lines.push(format!(
            "{verb} {} files to {}",
            done.len(),
            folder_name(&first.to)
        )),
    }
    let named = |skip: &&SkippedFile| (file_name(&skip.path), full_skip(verb, &skip.reason));
    lines.extend(by_reason(refused.iter().map(named), REFUSED_NAMES));
    if !done.is_empty() {
        lines.push("⌘Z undoes it".to_string());
    }
    let full = lines.join("\n");

    if !refused.is_empty() {
        let reasons: Vec<&SkipReason> = refused.iter().map(|skip| &skip.reason).collect();
        let short = skipped_short(verb, !done.is_empty(), &reasons);
        return FooterMessage::problem(Cause::FileAction, short, full);
    }
    let count = count_text(done.len());
    let short = match done {
        _ if verb == "Renamed" => verb.to_string(),
        [one] => fit(format!("{verb} to {}", folder_name(&one.to)), verb),
        [first, ..] => {
            let did = format!("{count} {}", verb.to_lowercase());
            fit(format!("{did} to {}", folder_name(&first.to)), did)
        }
        [] => "Nothing to do".to_string(),
    };
    let full = if full.is_empty() { short.clone() } else { full };
    FooterMessage::done(Cause::FileAction, short, full)
}

/// What was not done and why, if there is one reason for all of it.
fn skipped_short(verb: &str, some_done: bool, reasons: &[&SkipReason]) -> String {
    let first = reasons[0];
    let what = match reasons.len() {
        1 if !some_done => format!("Not {}", verb.to_lowercase()),
        count => format!("{} not {}", count_text(count), verb.to_lowercase()),
    };
    // The kinds are compared, as two reasons may hold different paths.
    let same_kind = |reason: &&SkipReason| short_skip(verb, reason) == short_skip(verb, first);
    if reasons.iter().all(same_kind) {
        format!("{what}: {}", short_skip(verb, first))
    } else {
        format!("{what}. Point here to see why.")
    }
}

/// [`full_skip`] for the footer: fits one file and several.
fn short_skip(verb: &str, reason: &SkipReason) -> &'static str {
    // No `_ =>` arm on purpose: a new reason must get its own words.
    match reason {
        SkipReason::NotAFile => "this works for files only, not folders",
        SkipReason::Link => "this is a link; use the original file",
        SkipReason::Missing => "not found; check the disk, then try again",
        SkipReason::NoPermission => "no permission to read; allow it in Finder (⌘I)",
        SkipReason::FolderRefused => "can't save in this folder; choose another",
        SkipReason::DiskFull => "the disk is full; free some space, then try again",
        SkipReason::FolderMoved => "the folder is gone; check its disk, then try again",
        SkipReason::ChangedMeanwhile(_) => "another app changed it; check it in Finder",
        SkipReason::OutsideFolders => "not in a folder you added; add it first (⌘O)",
        SkipReason::NotADocument => "only PDFs and photos can be added",
        SkipReason::HiddenName => "the name is hidden; rename it, then drop it again",
        SkipReason::NotUtf8 => "the name has unusual characters; rename it first",
        SkipReason::AlreadyThere => "already there",
        SkipReason::OtherDisk => "it goes to another disk; use ⌘C, then ⌘V",
        SkipReason::DiskCannotMove if verb == "Renamed" => {
            "this disk can't rename files safely; do it in Finder"
        }
        SkipReason::DiskCannotMove => "this disk can't move files safely; use ⌘C, then ⌘V",
        SkipReason::IndexBusy => BUSY_SHORT,
        SkipReason::Failed(_) => "can't read or save it; check it in Finder",
    }
}

/// A rename names the new file; a move or copy names the folder, and the new name if a
/// clash gave it a suffix.
fn where_to(verb: &str, from: &Path, to: &Path) -> String {
    if verb == "Renamed" {
        file_name(to)
    } else if file_name(from) == file_name(to) {
        folder_name(to)
    } else {
        format!("{} as {}", folder_name(to), file_name(to))
    }
}

/// [`skip_text`] for the hover, with what to do also where the Plan card says less.
fn full_skip(verb: &str, reason: &SkipReason) -> String {
    let not_done = format!("not {}", verb.to_lowercase());
    match reason {
        SkipReason::OutsideFolders => format!(
            "{not_done}, not in a folder you added; add its folder first (⌘O), then try again"
        ),
        SkipReason::NotUtf8 => format!(
            "{not_done}, the name of the file or its folder has unusual characters; rename it in \
             Finder first"
        ),
        SkipReason::DiskCannotMove if verb == "Renamed" => format!(
            "{not_done}, this disk can't rename files without risking an overwrite; rename it in \
             Finder"
        ),
        _ => skip_text(verb, reason),
    }
}

pub(crate) fn skip_text(verb: &str, reason: &SkipReason) -> String {
    let verb = verb.to_lowercase();
    match reason {
        SkipReason::NotAFile => format!("not {verb}, only files can be {verb}"),
        SkipReason::Link => format!("not {verb}, it is a link; use the original file instead"),
        SkipReason::Missing => format!(
            "not {verb}, it could not be found; check that its disk is connected, then try again"
        ),
        SkipReason::NoPermission => format!(
            "not {verb}, the app is not allowed to read it; change its permissions in Finder \
             (⌘I), then try again"
        ),
        SkipReason::FolderRefused => {
            format!("not {verb}, files can't be saved in this folder; choose another folder")
        }
        SkipReason::DiskFull => {
            format!("not {verb}, the disk is full; free some space, then try again")
        }
        SkipReason::FolderMoved => {
            format!(
                "not {verb}, its new folder is no longer there; it was moved or renamed, or its \
                 disk was disconnected; check it, then try again"
            )
        }
        SkipReason::ChangedMeanwhile(path) => format!(
            "another app changed {} at the same time, so it was left as it is and ⌘Z can't undo \
             it; check it in Finder",
            file_name(path)
        ),
        SkipReason::OutsideFolders => "not in a folder you added".into(),
        SkipReason::NotADocument => {
            format!("not {verb}, only PDFs and photos (PNG, JPG, HEIC) can be added")
        }
        SkipReason::HiddenName => format!(
            "not {verb}, a name that starts with \".\" or \"~$\" is hidden, so it would not show \
             in the list; rename it, then drop it again"
        ),
        SkipReason::NotUtf8 => "its path is not plain text".into(),
        SkipReason::AlreadyThere => "already there".into(),
        SkipReason::OtherDisk => "on another disk; copy it instead (⌘C, ⌘V)".into(),
        SkipReason::DiskCannotMove => {
            "this disk cannot move files without risking an overwrite; copy it instead (⌘C, ⌘V)"
                .into()
        }
        SkipReason::IndexBusy => format!("not {verb}, {INDEX_BUSY}"),
        SkipReason::Failed(_) => format!(
            "not {verb}, it could not be read or saved; check that it opens in Finder, \
             then try again"
        ),
    }
}

/// `files` is what the action did, as logged.
fn undo_message(report: &ActionUndoReport, files: &[LoggedAction]) -> FooterMessage {
    let kept: Vec<KeptNote> = report
        .kept
        .iter()
        .map(|kept| match old_folder_gone(report.kind, kept, files) {
            Some(folder) => folder_gone_note(kept, &folder),
            None => KeptNote {
                name: file_name(&kept.path),
                short: short_keep(&kept.reason),
                why: keep_text(&kept.reason),
            },
        })
        .collect();
    let full = undo_text(report, &kept);
    let Some(first) = kept.first() else {
        return FooterMessage::done(Cause::FileAction, "Undone", full);
    };
    let what = match kept.len() {
        1 if report.undone.is_empty() => "Not undone".to_string(),
        count => format!("{} not undone", count_text(count)),
    };
    let short = if kept.iter().all(|note| note.short == first.short) {
        format!("{what}: {}", first.short)
    } else {
        format!("{what}. Point here to see why.")
    };
    // With no retry the next ⌘Z goes on to another step, so nothing tells the user again.
    let is_left = report.kept.iter().any(|kept| kept.reason != UndoKeep::Gone);
    let cause = match is_left && !may_retry(report) {
        true => Cause::KeptFile,
        false => Cause::FileAction,
    };
    FooterMessage::problem(cause, short, full)
}

/// A file undo left alone, for the footer.
struct KeptNote {
    name: String,
    short: &'static str,
    why: String,
}

/// The name of the folder a moved file was in, if that folder is gone. macOS only says "no such
/// file" then.
fn old_folder_gone(kind: ActionKind, kept: &KeptAction, files: &[LoggedAction]) -> Option<String> {
    let is_move = matches!(kind, ActionKind::Move | ActionKind::Rename);
    if !is_move || !matches!(kept.reason, UndoKeep::Failed(_)) {
        return None;
    }
    let file = files.iter().find(|file| file.to == kept.path)?;
    let folder = file.from.parent()?;
    (!folder.exists()).then(|| file_name(folder))
}

fn folder_gone_note(kept: &KeptAction, folder: &str) -> KeptNote {
    KeptNote {
        name: file_name(&kept.path),
        short: "the old folder is gone; make it again, then press ⌘Z",
        why: format!(
            "kept, its old folder {folder} is gone; make it again in Finder, then press ⌘Z; \
             {SKIP_BY_RESTART}"
        ),
    }
}

/// [`keep_text`] for the footer: fits one file and several.
fn short_keep(reason: &UndoKeep) -> &'static str {
    match reason {
        UndoKeep::Gone => "no longer there",
        UndoKeep::OnlyCopy => "your filled copy was kept; you can delete it in Finder",
        UndoKeep::Changed => "edited since then, so left as it is",
        UndoKeep::Replaced => "another file is there now",
        UndoKeep::Unreadable => "no permission to read; allow it in Finder (⌘I)",
        UndoKeep::SourceGone => "the original is gone or changed; the copy stays",
        UndoKeep::SourceUnreadable => "can't read the original; connect its disk, then ⌘Z",
        UndoKeep::SourceNoPermission => "can't read the original; allow it in Finder (⌘I)",
        UndoKeep::DriveMissing => "the disk is missing; connect it, then press ⌘Z",
        UndoKeep::DiskChanged => "the disk has changed; undo it yourself in Finder",
        UndoKeep::IndexBusy => BUSY_SHORT,
        UndoKeep::OldPlaceTaken => "another file has the old name now",
        UndoKeep::OutsideFolders => "the folder is no longer added",
        UndoKeep::Failed(_) => "it didn't work. Point here to see what to do.",
    }
}

fn undo_text(report: &ActionUndoReport, kept: &[KeptNote]) -> String {
    let count = count_text(report.undone.len());
    let did = match report.kind {
        ActionKind::Copy => format!("removed the copy of {count}"),
        ActionKind::Fill => "removed nothing".to_string(),
        ActionKind::Move | ActionKind::Rename => format!("put back {count}"),
    };
    let mut parts = vec![format!("Undo {did}")];
    let named = kept
        .iter()
        .map(|note| (note.name.clone(), note.why.clone()));
    // Every name, as these files are still there.
    parts.extend(by_reason(named, usize::MAX));
    parts.join("\n")
}

const SKIP_THIS_STEP: &str = "earlier steps wait for this one; to skip it, move the copy to the \
     Trash, then press ⌘Z";

/// For a file the user may want to keep where it is.
const SKIP_BY_RESTART: &str = "earlier steps wait for this one; to skip it, restart the app";

const BY_HAND: &str = "if you still want to undo it, do it in Finder";

fn keep_text(reason: &UndoKeep) -> String {
    let why = match reason {
        UndoKeep::Gone => return "it is no longer there".into(),
        UndoKeep::OnlyCopy => {
            "what you typed is only there; if you don't need it, delete it in Finder".into()
        }
        UndoKeep::Changed => format!("it was edited after; {BY_HAND}"),
        UndoKeep::Replaced => format!("another file is there now; {BY_HAND}"),
        UndoKeep::Unreadable => format!(
            "it could not be read; change its permissions in Finder (⌘I), then press ⌘Z again; \
             {SKIP_BY_RESTART}"
        ),
        UndoKeep::SourceGone => format!("its original is gone or changed; {BY_HAND}"),
        UndoKeep::SourceUnreadable => format!(
            "its original can't be read right now; connect its disk, then press ⌘Z again; \
             {SKIP_THIS_STEP}"
        ),
        UndoKeep::SourceNoPermission => format!(
            "the app is not allowed to read its original; change the original's permissions in \
             Finder (⌘I), then press ⌘Z again; {SKIP_THIS_STEP}"
        ),
        UndoKeep::DriveMissing => {
            format!("its disk is not connected; connect it, then press ⌘Z again; {SKIP_BY_RESTART}")
        }
        UndoKeep::DiskChanged => format!(
            "macOS counts its disk as another one since it was reconnected or the Mac restarted, \
             so the app can't be sure it is still the same file; undo this one yourself in Finder, \
             then press ⌘Z again; {SKIP_BY_RESTART}"
        ),
        UndoKeep::IndexBusy => "another copy of the app or docpack is using the index; wait for \
             it to finish, then press ⌘Z again"
            .into(),
        UndoKeep::OldPlaceTaken => format!("another file now has its old name; {BY_HAND}"),
        UndoKeep::OutsideFolders => format!("its folder is no longer added; {BY_HAND}"),
        UndoKeep::Failed(message) => format!(
            "it didn't work ({message}); press ⌘Z to try again, or undo it yourself in Finder; \
             {SKIP_BY_RESTART}"
        ),
    };
    format!("kept, {why}")
}

/// "1 file" or "3 files".
pub(crate) fn count_text(count: usize) -> String {
    if count == 1 {
        "1 file".to_string()
    } else {
        format!("{count} files")
    }
}

fn folder_name(path: &Path) -> String {
    path.parent().map(file_name).unwrap_or_default()
}

/// `count` files undo could not remove, with the longest reason.
#[cfg(test)]
pub fn kept_by_undo_for_test(count: usize) -> FooterMessage {
    let kept = (0..count).map(|n| KeptAction {
        path: format!("/docs/bank-statement-2026-{n}.pdf").into(),
        reason: UndoKeep::DiskChanged,
    });
    let report = ActionUndoReport {
        kind: ActionKind::Copy,
        undone: Vec::new(),
        kept: kept.collect(),
        already_undone: 0,
    };
    undo_message(&report, &[])
}

/// `count` dropped files refused for the same reason, and one for another.
#[cfg(test)]
pub fn refused_for_test(count: usize) -> FooterMessage {
    let mut skipped: Vec<SkippedFile> = (0..count)
        .map(|n| SkippedFile {
            path: format!("/docs/meeting-notes-2026-{n}.txt").into(),
            reason: SkipReason::NotADocument,
        })
        .collect();
    skipped.push(SkippedFile {
        path: "/docs/lease.pdf".into(),
        reason: SkipReason::DiskFull,
    });
    let report = ActionReport {
        operation_id: 1,
        done: Vec::new(),
        skipped,
    };
    outcome("Copied", &report).message
}

/// `count` hidden files a quit left, of every sort.
#[cfg(test)]
pub fn hidden_copies_for_test(count: usize) -> FooterMessage {
    let kept: Vec<KeptCopy> = (0..count)
        .map(|n| KeptCopy {
            original: format!("/Users/sam/Documents/visa/bank-statement-2026-{n}.pdf").into(),
            hidden: format!(
                "/Users/sam/Documents/visa/.doc-packer-0b8f6c1e-52b0-4d0e-9a57-3c1f0a7e{n:04}.part"
            )
            .into(),
            cut_off: (n % 2 == 1).then(|| format!("/Users/sam/Documents/visa/copy-{n}.pdf").into()),
            filled: n % 4 > 1,
            is_pack_pdf: false,
        })
        .collect();
    kept_message(&kept).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::footer::assert_short;
    use std::fs;
    use tempfile::TempDir;

    /// An added folder `docs/` with `passport.pdf` and `visa/`, and its index database.
    fn setup() -> (TempDir, PathBuf, PathBuf) {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap().join("docs");
        fs::create_dir_all(root.join("visa")).unwrap();
        fs::write(root.join("passport.pdf"), b"passport").unwrap();
        let db_path = dir.path().join("index.sqlite");
        IndexDb::open(&db_path).unwrap().reindex(&[&root]).unwrap();
        (dir, root, db_path)
    }

    #[test]
    fn a_move_says_where_the_file_went_and_undo_puts_it_back() {
        let (_dir, root, db) = setup();
        let action = FileAction::Move {
            files: vec![root.join("passport.pdf")],
            target: root.join("visa"),
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert_eq!(done.message.short, "Moved to visa");
        assert_eq!(
            done.message.full,
            "Moved passport.pdf to visa\n⌘Z undoes it"
        );
        assert!(root.join("visa/passport.pdf").exists());

        let undone = undo(&db, std::slice::from_ref(&root), done.operation_id.unwrap()).unwrap();
        assert_eq!(undone.message.short, "Undone");
        assert_eq!(undone.message.full, "Undo put back 1 file");
        assert!(!undone.retry_possible);
        assert!(root.join("passport.pdf").exists());
    }

    #[test]
    fn a_copy_and_a_rename_go_through_core() {
        let (_dir, root, db) = setup();
        let roots = std::slice::from_ref(&root);
        let copy = FileAction::Copy {
            files: vec![root.join("passport.pdf")],
            target: root.clone(),
        };
        let copied = run_action(&db, roots, &copy).unwrap();
        assert!(
            copied.message.full.contains("as passport-2.pdf"),
            "{}",
            copied.message.full
        );
        let undone = undo(&db, roots, copied.operation_id.unwrap()).unwrap();
        assert_eq!(undone.message.full, "Undo removed the copy of 1 file");
        let copied = run_action(&db, roots, &copy).unwrap();
        assert!(copied.operation_id.is_some());

        let rename = FileAction::Rename {
            file: root.join("passport-2.pdf"),
            new_name: "spare.pdf".into(),
        };
        let renamed = run_action(&db, roots, &rename).unwrap();
        assert!(
            renamed
                .message
                .full
                .starts_with("Renamed passport-2.pdf to spare.pdf"),
            "{}",
            renamed.message.full
        );
        assert_eq!(renamed.message.short, "Renamed");
        assert_eq!(fs::read(root.join("spare.pdf")).unwrap(), b"passport");
    }

    #[test]
    fn a_copy_or_move_of_several_files_acts_on_all_of_them() {
        let (_dir, root, db) = setup();
        let roots = std::slice::from_ref(&root);
        fs::write(root.join("lease.pdf"), b"lease").unwrap();
        IndexDb::open(&db).unwrap().reindex(&[&root]).unwrap();
        let files = vec![root.join("passport.pdf"), root.join("lease.pdf")];

        let copy = FileAction::Copy {
            files: files.clone(),
            target: root.join("visa"),
        };
        let copied = run_action(&db, roots, &copy).unwrap();
        assert_eq!(copied.message.short, "2 files copied to visa");
        assert_eq!(copied.message.full, "Copied 2 files to visa\n⌘Z undoes it");
        assert!(root.join("visa/passport.pdf").exists() && root.join("passport.pdf").exists());
        undo(&db, roots, copied.operation_id.unwrap()).unwrap();

        let r#move = FileAction::Move {
            files,
            target: root.join("visa"),
        };
        let moved = run_action(&db, roots, &r#move).unwrap();
        assert_eq!(moved.message.short, "2 files moved to visa");
        assert_eq!(moved.message.full, "Moved 2 files to visa\n⌘Z undoes it");
        assert!(root.join("visa/lease.pdf").exists() && !root.join("lease.pdf").exists());
    }

    #[test]
    fn a_type_picked_by_hand_is_saved_and_the_row_shows_it() {
        let (_dir, root, db) = setup();
        let action = FileAction::SetType {
            file: root.join("passport.pdf"),
            doc_type: DocType::BankStatement,
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert_eq!(done.operation_id, None);
        assert_eq!(
            done.message.full,
            "passport.pdf is now tagged bank statement"
        );

        // The list shows a type once the file has a model answer; the hand-set one wins.
        let index = IndexDb::open(&db).unwrap();
        let hash = index.files().unwrap()[0].hash.clone();
        index
            .store_classification(&hash, &passport_answer())
            .unwrap();
        let rows = crate::indexer::read_rows(&db, None).unwrap();
        assert_eq!(rows[0].doc_type, "bank statement");
        assert_eq!(rows[0].confidence, crate::rows::Confidence::ByHand);
        assert_eq!(fs::read(root.join("passport.pdf")).unwrap(), b"passport");
    }

    #[test]
    fn a_file_changed_since_the_index_keeps_no_type_and_says_so() {
        let (_dir, root, db) = setup();
        fs::write(root.join("passport.pdf"), b"edited").unwrap();
        let action = FileAction::SetType {
            file: root.join("passport.pdf"),
            doc_type: DocType::BankStatement,
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert!(
            done.message.full.contains("changed since it was indexed"),
            "{}",
            done.message.full
        );
        let index = IndexDb::open(&db).unwrap();
        for file in index.files().unwrap() {
            assert_eq!(index.user_type(&file.hash).unwrap(), None);
        }
    }

    fn passport_answer() -> doc_packer_core::classify::Classification {
        doc_packer_core::classify::Classification {
            fields: doc_packer_core::types::DocumentFields {
                doc_type: DocType::Passport,
                confidence: 0.4,
                person_name: None,
                issue_date: None,
                expiry_date: None,
                period_start: None,
                period_end: None,
                issuer: None,
                evidence: None,
            },
            fallback_level: 0,
            model: "m".into(),
            prompt_version: None,
            by_hand: false,
        }
    }

    #[test]
    fn a_folder_in_the_selection_is_named_and_nothing_is_left_to_undo() {
        let (_dir, root, db) = setup();
        let action = FileAction::Move {
            files: vec![root.join("visa")],
            target: root.clone(),
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert_eq!(done.operation_id, None);
        assert_eq!(
            done.message.full,
            "Not moved, only files can be moved: visa"
        );
    }

    #[test]
    fn a_drop_from_finder_says_what_was_copied_and_what_was_not() {
        let (dir, root, db) = setup();
        let desktop = dir.path().join("desktop");
        fs::create_dir_all(desktop.join("scans")).unwrap();
        fs::write(desktop.join("lease.pdf"), b"lease").unwrap();
        fs::write(desktop.join("notes.txt"), b"notes").unwrap();
        let action = FileAction::CopyDropped {
            files: ["lease.pdf", "scans", "notes.txt"]
                .map(|name| desktop.join(name))
                .to_vec(),
            target: root.join("visa"),
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert_eq!(
            done.message.full,
            "Copied lease.pdf to visa\nNot copied, only files can be copied: scans\n\
             Not copied, only PDFs and photos (PNG, JPG, HEIC) can be added: notes.txt\n\
             ⌘Z undoes it"
        );
        // Only the copy: a path outside the added folders would make ⌘Z forget the drop.
        assert_eq!(done.paths, vec![root.join("visa/lease.pdf")]);
        assert!(desktop.join("lease.pdf").exists());
    }

    #[test]
    fn a_hidden_file_dropped_in_is_refused_with_what_to_do() {
        let (dir, root, db) = setup();
        let hidden = dir.path().join(".scan.pdf");
        fs::write(&hidden, b"scan").unwrap();
        let action = FileAction::CopyDropped {
            files: vec![hidden],
            target: root.join("visa"),
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert_eq!(
            done.message.full,
            "Not copied, a name that starts with \".\" or \"~$\" is hidden, so it would not show \
             in the list; rename it, then drop it again: .scan.pdf"
        );
    }

    #[test]
    fn a_step_that_waits_says_what_to_connect_and_how_to_skip_it() {
        let text = keep_text(&UndoKeep::SourceUnreadable);
        assert!(text.contains("connect its disk"), "{text}");
        assert!(
            text.contains("to skip it, move the copy to the Trash"),
            "{text}"
        );
        let text = keep_text(&UndoKeep::DriveMissing);
        assert!(text.contains("to skip it, restart the app"), "{text}");
    }

    #[test]
    fn a_busy_index_is_told_in_plain_words() {
        let (_dir, root, db) = setup();
        let roots = std::slice::from_ref(&root);
        let copy = FileAction::Copy {
            files: vec![root.join("passport.pdf")],
            target: root.join("visa"),
        };
        let other_app = rusqlite::Connection::open(&db).unwrap();
        other_app.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (copied, dropped) = std::thread::scope(|scope| {
            let copied = scope.spawn(|| run_action(&db, roots, &copy).unwrap_err());
            let dropped = FileAction::CopyDropped {
                files: vec![root.join("passport.pdf")],
                target: root.join("visa"),
            };
            let dropped = run_action(&db, roots, &dropped).unwrap();
            (copied.join().unwrap(), dropped)
        });
        assert_eq!(error_text(&copied), INDEX_BUSY);
        for message in [
            action_failure(copy.if_failed(), &copied),
            failure(Cause::Watching, "Not watched", "restart the app", &copied),
            dropped.message.clone(),
        ] {
            assert!(message.short.ends_with(BUSY_SHORT), "{message:?}");
            assert_short(&message);
        }
        assert_eq!(dropped.message.full, format!("Not copied: {INDEX_BUSY}"));
        assert_eq!(error_text(&anyhow::anyhow!("other")), "other");
    }

    #[test]
    fn a_filled_copy_is_saved_and_undone_in_plain_words() {
        let (_dir, root, db) = setup();
        let roots = std::slice::from_ref(&root);
        let save = FileAction::SaveFilled {
            original: root.join("passport.pdf"),
            pdf: PdfBytes(Arc::new(b"filled".to_vec())),
        };
        assert!(
            !format!("{save:?}").contains("102"),
            "f is byte 102: {save:?}"
        );
        let done = run_action(&db, roots, &save).unwrap();
        assert_eq!(
            done.message.full,
            "Saved passport (filled).pdf next to passport.pdf"
        );
        assert_short(&done.message);
        let copy = root.join("passport (filled).pdf");
        assert_eq!(fs::read(&copy).unwrap(), b"filled");
        let operation = done.operation_id.unwrap();
        let undone = undo(&db, roots, operation).unwrap();
        assert_eq!(
            undone.message.full,
            "Undo removed nothing\nKept, what you typed is only there; if you don't need it, \
             delete it in Finder: passport (filled).pdf"
        );
        assert!(!undone.retry_possible && copy.exists());
        assert_eq!(undone.message.cause, Cause::KeptFile);
        fs::remove_file(&copy).unwrap();
        let gone = undo(&db, roots, operation).unwrap().message;
        assert_eq!(
            gone.full,
            "Undo removed nothing\nIt is no longer there: passport (filled).pdf"
        );
        assert_eq!(gone.cause, Cause::FileAction, "nothing was kept");
    }

    #[test]
    fn a_filled_copy_that_cannot_be_saved_says_what_to_do() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, root, db) = setup();
        let set_mode = |mode| fs::set_permissions(&root, fs::Permissions::from_mode(mode)).unwrap();
        let save = FileAction::SaveFilled {
            original: root.join("passport.pdf"),
            pdf: PdfBytes(Arc::default()),
        };
        set_mode(0o555);
        let failed = run_action(&db, std::slice::from_ref(&root), &save).unwrap();
        set_mode(0o755);
        assert_eq!(failed.operation_id, None);
        assert_short(&failed.message);
        assert_eq!(
            failed.message.full,
            "The filled copy of passport.pdf: not saved, files can't be saved in its folder; \
             change the folder's permissions in Finder (⌘I), then try again"
        );

        let gone = FileAction::SaveFilled {
            original: root.join("old/passport.pdf"),
            pdf: PdfBytes(Arc::default()),
        };
        let failed = run_action(&db, std::slice::from_ref(&root), &gone).unwrap();
        assert_short(&failed.message);
        assert_eq!(
            failed.message.full,
            "The filled copy was not saved: the form's folder is gone or no longer added; bring \
             it back or add it again (⌘O), then save again"
        );
    }

    #[test]
    fn a_kept_last_copy_is_named_with_what_to_do() {
        let mut kept = KeptCopy {
            is_pack_pdf: false,
            original: "/docs/letter.pdf".into(),
            hidden: "/stick/.doc-packer-1.part".into(),
            cut_off: Some("/stick/01-letter.pdf".into()),
            filled: false,
        };
        let text = |kept: &KeptCopy| kept_message(std::slice::from_ref(kept)).unwrap().full;
        let whole = text(&kept);
        assert!(
            whole.ends_with(
                "The whole copy of letter.pdf (cut off: 01-letter.pdf): /stick/.doc-packer-1.part"
            ),
            "{whole}"
        );
        assert!(whole.contains("delete the cut-off file next to it, then rename"));
        assert!(whole.contains("If you don't need it, delete both"));
        kept.cut_off = None;
        // It may be cut off too, so it is not called whole.
        let unsure = text(&kept);
        assert!(unsure.contains("What was copied of letter.pdf: /stick/"));
        assert!(unsure.contains("check that it opens"));
        kept.filled = true;
        let filled = text(&kept);
        assert!(filled.contains("The filled copy of letter.pdf: /stick/"));
        assert!(!filled.contains("cut off") && !filled.contains("cut-off"));
        kept.cut_off = Some("/stick/letter (filled).pdf".into());
        let both = text(&kept);
        assert!(both.contains("(cut off: letter (filled).pdf)"));

        assert_eq!(kept_message(&[]), None);
        let many = vec![kept.clone(); 12];
        for kept in [&many[..1], &many] {
            let message = kept_message(kept).unwrap();
            assert_short(&message);
            assert_eq!(
                message.full.matches(".doc-packer-1.part").count(),
                kept.len()
            );
            assert_eq!(message.full.matches("show hidden files").count(), 1);
        }
    }

    #[test]
    fn a_copy_that_fails_because_of_its_folder_does_not_blame_the_original() {
        let moved = skip_text("Copied", &SkipReason::FolderMoved);
        assert!(
            moved.contains("its new folder is no longer there"),
            "{moved}"
        );
        let changed = SkipReason::ChangedMeanwhile("/docs/letter-2.pdf".into());
        let changed = skip_text("Copied", &changed);
        assert!(changed.contains("changed letter-2.pdf"), "{changed}");
    }

    #[test]
    fn undo_can_be_tried_again_when_the_original_could_not_be_read() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, root, db) = setup();
        let roots = std::slice::from_ref(&root);
        let letter = dir.path().join("letter.pdf");
        fs::write(&letter, b"letter").unwrap();
        let action = FileAction::CopyDropped {
            files: vec![letter.clone()],
            target: root.join("visa"),
        };
        let operation = run_action(&db, roots, &action)
            .unwrap()
            .operation_id
            .unwrap();

        fs::set_permissions(&letter, fs::Permissions::from_mode(0o000)).unwrap();
        let undone = undo(&db, roots, operation).unwrap();
        assert!(undone.retry_possible);
        assert_eq!(
            undone.message.full,
            "Undo removed the copy of 0 files\nKept, the app is not allowed to read its original; \
             change the original's permissions in Finder (⌘I), then press ⌘Z again; earlier \
             steps wait for this one; to skip it, move the copy to the Trash, then press ⌘Z: \
             letter.pdf"
        );

        fs::set_permissions(&letter, fs::Permissions::from_mode(0o644)).unwrap();
        // The copy itself: the same.
        let copy = root.join("visa/letter.pdf");
        fs::set_permissions(&copy, fs::Permissions::from_mode(0o000)).unwrap();
        let undone = undo(&db, roots, operation).unwrap();
        assert!(undone.retry_possible, "{}", undone.message.full);
        assert!(
            undone
                .message
                .full
                .contains("Kept, it could not be read; change its")
        );

        fs::set_permissions(&copy, fs::Permissions::from_mode(0o644)).unwrap();
        let undone = undo(&db, roots, operation).unwrap();
        assert!(!undone.retry_possible);
        assert!(!root.join("visa/letter.pdf").exists());
    }

    #[test]
    fn a_drop_on_its_own_folder_says_the_file_is_already_there() {
        let (_dir, root, db) = setup();
        let action = FileAction::CopyDropped {
            files: vec![root.join("passport.pdf")],
            target: root.clone(),
        };
        let done = run_action(&db, std::slice::from_ref(&root), &action).unwrap();
        assert_eq!(done.message.full, "Already there: passport.pdf");
        assert_eq!(done.operation_id, None);
        assert!(!root.join("passport-2.pdf").exists());
    }

    #[test]
    fn a_failed_drop_never_shows_the_raw_error_or_a_path() {
        let raw = SkipReason::Failed("I/O error at /secret/a.pdf: (os error 5)".into());
        let text = skip_text("Copied", &raw);
        assert!(
            !text.contains("/secret") && !text.contains("os error"),
            "{text}"
        );

        // The folder was taken off the list while the drop waited.
        let (dir, root, db) = setup();
        let action = FileAction::CopyDropped {
            files: vec![root.join("passport.pdf")],
            target: root.join("visa"),
        };
        let done = run_action(&db, &[dir.path().join("other")], &action).unwrap();
        assert_eq!(done.operation_id, None);
        assert_eq!(
            done.message.full,
            "Not copied: the folder visa is gone or no longer added; drop the files on another folder"
        );

        // A database that can't be opened.
        let roots = std::slice::from_ref(&root);
        let done = run_action(&root, roots, &action).unwrap();
        assert_eq!(
            done.message.full,
            "Not copied: something went wrong in the app; drop the files again"
        );
    }

    #[test]
    fn drops_wait_while_the_index_is_busy_and_then_run_in_order() {
        let drop_of = |names: &[&str]| FileAction::CopyDropped {
            files: names.iter().map(PathBuf::from).collect(),
            target: "/docs/visa".into(),
        };
        let mut waiting = WaitingDrops::default();
        assert_eq!(waiting.text(), None);
        waiting.add(drop_of(&["/a.pdf"]));
        waiting.add(drop_of(&["/b.pdf", "/c.pdf"]));

        assert_eq!(waiting.next(true), None);
        assert_eq!(waiting.text().unwrap(), "3 files waiting to be copied");
        let first = waiting.next(false).unwrap();
        assert_eq!(first.copying_text().unwrap(), "Copying 1 file to visa");
        let second = waiting.next(false).unwrap();
        assert_eq!(second.copying_text().unwrap(), "Copying 2 files to visa");
        let long = FileAction::CopyDropped {
            files: vec!["/a.pdf".into()],
            target: Path::new("/docs").join(LONG),
        };
        assert_eq!(long.copying_text().unwrap(), "Copying 1 file");
        assert_eq!(waiting.next(false), None);
        assert!(waiting.is_empty());
    }

    #[test]
    fn a_target_outside_the_added_folders_is_an_error() {
        let (dir, root, db) = setup();
        let action = FileAction::Move {
            files: vec![root.join("passport.pdf")],
            target: dir.path().to_path_buf(),
        };
        let err = run_action(&db, std::slice::from_ref(&root), &action).unwrap_err();
        assert!(
            format!("{err:#}").contains("not a folder you added"),
            "{err:#}"
        );
        assert!(root.join("passport.pdf").exists());
    }

    #[test]
    fn a_kept_pack_pdf_says_where_it_is_and_never_takes_an_originals_name() {
        let mut kept = KeptCopy {
            is_pack_pdf: true,
            original: PathBuf::from("/docs/p60.jpg"),
            hidden: PathBuf::from("/out/.doc-packer-1.part"),
            cut_off: None,
            filled: false,
        };
        let text = kept_message(std::slice::from_ref(&kept)).unwrap().full;
        assert!(
            text.contains("What was saved of a pack PDF: /out/.doc-packer-1.part"),
            "{text}"
        );
        assert!(text.contains("p60.jpg, a document in it, can't be read"));
        assert!(text.contains("rename it to pack.pdf"));
        kept.cut_off = Some(PathBuf::from("/out/uk-visa.pdf"));
        let text = kept_message(std::slice::from_ref(&kept)).unwrap().full;
        assert!(
            text.contains("The whole pack PDF (cut off: uk-visa.pdf): /out/"),
            "{text}"
        );
        assert!(text.contains("delete the cut-off file next to it"));
    }

    #[test]
    fn a_file_is_followed_through_all_its_moves() {
        let moved = [("/a", "/b"), ("/x", "/y"), ("/b", "/c")];
        let moved = moved.map(|(from, to)| (PathBuf::from(from), PathBuf::from(to)));
        assert_eq!(new_path("/a".into(), &moved), Path::new("/c"));
        assert_eq!(new_path("/other".into(), &moved), Path::new("/other"));
    }

    const LONG: &str = "a folder with a name that is far too long for the footer";

    fn done_files(count: usize, folder: &str) -> Vec<DoneFile> {
        let file = |n| DoneFile {
            from: format!("/docs/{n}.pdf").into(),
            to: format!("/docs/{folder}/{n}.pdf").into(),
        };
        (0..count).map(file).collect()
    }

    #[test]
    fn a_success_is_a_few_words_with_no_file_name_or_shortcut() {
        for (verb, count, folder, short) in [
            ("Copied", 1, "123", "Copied to 123"),
            ("Copied", 3, "123", "3 files copied to 123"),
            ("Moved", 1, "visa", "Moved to visa"),
            ("Renamed", 1, "visa", "Renamed"),
            ("Copied", 1, LONG, "Copied"),
            ("Moved", 1234, LONG, "1234 files moved"),
        ] {
            let report = ActionReport {
                operation_id: 1,
                done: done_files(count, folder),
                skipped: Vec::new(),
            };
            let message = outcome(verb, &report).message;
            assert_eq!(message.short, short);
            assert!(!message.is_problem);
            assert!(message.full.contains("⌘Z undoes it"));
            assert_short(&message);
        }
    }

    fn every_skip_reason() -> Vec<SkipReason> {
        vec![
            SkipReason::NotAFile,
            SkipReason::Link,
            SkipReason::Missing,
            SkipReason::NoPermission,
            SkipReason::FolderRefused,
            SkipReason::DiskFull,
            SkipReason::FolderMoved,
            SkipReason::ChangedMeanwhile("/docs/a.pdf".into()),
            SkipReason::OutsideFolders,
            SkipReason::NotADocument,
            SkipReason::HiddenName,
            SkipReason::NotUtf8,
            SkipReason::AlreadyThere,
            SkipReason::OtherDisk,
            SkipReason::DiskCannotMove,
            SkipReason::IndexBusy,
            SkipReason::Failed("raw".into()),
        ]
    }

    fn skipped(reasons: &[SkipReason], done: usize) -> ActionOutcome {
        let skipped = reasons.iter().enumerate().map(|(n, reason)| SkippedFile {
            path: format!("/docs/skipped-{n}.pdf").into(),
            reason: reason.clone(),
        });
        let report = ActionReport {
            operation_id: 1,
            done: done_files(done, "visa"),
            skipped: skipped.collect(),
        };
        outcome("Copied", &report)
    }

    #[test]
    fn a_skipped_file_wins_over_the_copied_ones_and_is_named_on_hover() {
        for reason in every_skip_reason() {
            for (count, done) in [(1, 0), (1, 2), (999, 2)] {
                let outcome = skipped(&vec![reason.clone(); count], done);
                let message = outcome.kept.unwrap_or(outcome.message);
                assert!(message.is_problem);
                assert_short(&message);
                match (&reason, count) {
                    (SkipReason::ChangedMeanwhile(_), _) => {
                        assert_eq!(message.full.matches("/docs/a.pdf").count(), count)
                    }
                    (_, 1) => assert!(message.full.contains("skipped-0.pdf")),
                    (_, _) => assert!(message.full.contains("and 989 more")),
                }
            }
        }
        let full = [SkipReason::DiskFull];
        assert_eq!(
            skipped(&full, 0).message.short,
            "Not copied: the disk is full; free some space, then try again"
        );
        assert!(
            skipped(&full, 2)
                .message
                .short
                .starts_with("1 file not copied: ")
        );
        assert_eq!(
            skipped(&[SkipReason::DiskFull, SkipReason::Link], 0)
                .message
                .short,
            "2 files not copied. Point here to see why."
        );
    }

    #[test]
    fn many_files_whose_old_folder_is_gone_still_read_at_a_glance() {
        let files = done_files(999, "visa");
        let report = ActionUndoReport {
            kind: ActionKind::Move,
            undone: Vec::new(),
            kept: files
                .iter()
                .map(|file| KeptAction {
                    path: file.to.clone(),
                    reason: UndoKeep::Failed("raw".into()),
                })
                .collect(),
            already_undone: 0,
        };
        let logged: Vec<LoggedAction> = files
            .into_iter()
            .map(|file| LoggedAction {
                from: Path::new("/no-such-folder").join(file_name(&file.from)),
                to: file.to,
                hash: String::new(),
                dev: 0,
                ino: 0,
                done: true,
            })
            .collect();
        let message = undo_message(&report, &logged);
        assert!(message.short.contains("the old folder is gone"));
        assert_short(&message);
    }

    #[test]
    fn a_rename_never_says_to_copy_and_paste_or_choose_another_folder() {
        for reason in [SkipReason::DiskCannotMove, SkipReason::Missing] {
            let texts = [
                short_skip("Renamed", &reason).to_string(),
                full_skip("Renamed", &reason),
            ];
            for text in texts {
                assert!(!text.contains("⌘V") && !text.contains("another folder"));
            }
        }
    }

    #[test]
    fn a_file_another_app_changed_was_copied_so_the_footer_never_says_it_was_not() {
        let changed = SkipReason::ChangedMeanwhile("/docs/visa/b.pdf".into());
        let one = std::slice::from_ref(&changed);
        for done in [0, 2] {
            let outcome = skipped(one, done);
            let messages = [Some(outcome.message), outcome.kept];
            let messages: Vec<FooterMessage> = messages.into_iter().flatten().collect();
            for message in &messages {
                assert!(!message.short.contains("not copied"), "{message:?}");
            }
            let kept = messages.iter().find(|m| m.cause == Cause::KeptFile);
            assert!(kept.unwrap().full.contains("/docs/visa/b.pdf"));
            assert_eq!(messages.len(), done.min(1) + 1);
        }
        let both = skipped(&[changed, SkipReason::DiskFull], 1);
        assert!(
            both.message
                .short
                .starts_with("1 file not copied: the disk")
        );
        assert!(!both.message.full.contains("b.pdf"));
    }

    #[test]
    fn a_filled_copy_another_app_changed_is_there_so_the_footer_says_so() {
        let report = ActionReport {
            operation_id: 1,
            done: Vec::new(),
            skipped: vec![SkippedFile {
                path: "/docs/form.pdf".into(),
                reason: SkipReason::ChangedMeanwhile("/docs/form (filled).pdf".into()),
            }],
        };
        let message = filled_outcome(&report, Path::new("/docs/form.pdf")).message;
        assert!(!message.short.contains("not saved"), "{message:?}");
        assert_eq!(message.cause, Cause::KeptFile);
        assert_short(&message);
        assert!(message.full.contains("form (filled).pdf"), "{message:?}");
    }

    #[test]
    fn the_reason_comes_before_the_names_and_many_refused_names_are_counted() {
        let message = skipped(&vec![SkipReason::NotADocument; 50], 0).message;
        let reason = message.full.find("only PDFs and photos").unwrap();
        let name = message.full.find("skipped-0.pdf").unwrap();
        assert!(reason < name, "{message:?}");
        assert!(message.full.contains("and 40 more"), "{message:?}");
    }

    #[test]
    fn what_undo_kept_is_short_and_named_on_hover() {
        let reasons = [
            UndoKeep::Gone,
            UndoKeep::Changed,
            UndoKeep::OnlyCopy,
            UndoKeep::Replaced,
            UndoKeep::Unreadable,
            UndoKeep::SourceGone,
            UndoKeep::SourceUnreadable,
            UndoKeep::SourceNoPermission,
            UndoKeep::DriveMissing,
            UndoKeep::DiskChanged,
            UndoKeep::IndexBusy,
            UndoKeep::OldPlaceTaken,
            UndoKeep::OutsideFolders,
            UndoKeep::Failed("raw".into()),
        ];
        let message = |reasons: &[UndoKeep], undone| {
            let kept = reasons.iter().map(|reason| KeptAction {
                path: "/docs/kept.pdf".into(),
                reason: reason.clone(),
            });
            let report = ActionUndoReport {
                kind: ActionKind::Copy,
                undone: done_files(undone, "visa"),
                kept: kept.collect(),
                already_undone: 0,
            };
            undo_message(&report, &[])
        };
        for reason in &reasons {
            for (count, undone) in [(1, 0), (999, 1)] {
                let message = message(&vec![reason.clone(); count], undone);
                assert!(message.is_problem);
                assert_short(&message);
                assert_eq!(message.full.matches("kept.pdf").count(), count);
                assert_eq!(message.full.lines().count(), 2, "each reason once");
                let is_left = !can_retry(reason) && *reason != UndoKeep::Gone;
                assert_eq!(message.cause == Cause::KeptFile, is_left, "{reason:?}");
                if *reason != UndoKeep::Gone {
                    let has_step =
                        ["press ⌘Z", "in Finder"].map(|step| message.full.contains(step));
                    assert!(has_step.contains(&true), "{message:?}");
                }
            }
        }
        assert_eq!(
            message(&reasons, 0).short,
            "14 files not undone. Point here to see why."
        );
        assert_eq!(message(&[], 3).short, "Undone");
    }

    #[test]
    fn every_failure_is_short_and_says_what_to_do() {
        let gone = || ActionError::TargetOutside {
            path: "/docs".into(),
        };
        let other = || ActionError::UnknownOperation(1);
        let mut messages = Vec::new();
        for err in [gone(), other(), ActionError::BadName("..".into())] {
            messages.push(save_error(&err));
            messages.push(drop_error(&err, Path::new(LONG)));
            let action = FileAction::Rename {
                file: "/docs/a.pdf".into(),
                new_name: "b.pdf".into(),
            };
            messages.push(action_failure(action.if_failed(), &err.into()));
        }
        for reason in every_skip_reason() {
            for (verb, start) in [("Saved", COPY_NOT_SAVED), ("Renamed", "Not renamed")] {
                let short = format!("{start}: {}", short_skip(verb, &reason));
                messages.push(FooterMessage::problem(Cause::FileAction, short, "full"));
            }
        }
        let raw = anyhow::anyhow!("raw");
        messages.push(undo_failure(&raw));
        for message in &messages {
            assert!(message.is_problem);
            assert_short(message);
        }
    }
}
