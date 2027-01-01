# Architecture: what the AI decides, and what it can't

For an engineer reading this code for the first time: who may do what, and the code or test that
proves it. For what the app does, step by step, read [how-it-works.md](how-it-works.md).

```mermaid
flowchart TD
    D[Your documents] --> T["Code: read the text inside a PDF"]
    D --> S{{"AI: type out scans and photos"}}
    T --> L{{"AI: label each document<br/>type, name, dates"}}
    S --> L
    L --> I[("Index<br/>on your Mac")]
    Y[You ask in the chat] --> C{{"AI: what do you want?"}}
    I <--> C
    C -->|"a question"| A{{"AI: write the answer"}}
    C -->|"a pack: its name or document types,<br/>what to leave out, add or swap,<br/>any exact file you asked for"| P["Code: rules pick the other files"]
    I --> P
    P --> R["Code: rules check every file<br/>and set each status"]
    R --> N["Plan<br/>ok / problem / missing / not checked"]
    N -->|"you press Apply"| K["Code: copy into the folder you choose"]
    K -->|"you undo"| U["Code: remove the unchanged copies"]
```

Boxes with pointed sides are the AI. No arrow goes from the AI to your files.

| The AI decides | The AI can't |
|---|---|
| What a scan or photo says | Set the result of a rule check. It does fill in the fields a rule reads |
| A document's type, name and dates | Copy, move, rename or delete a file |
| Which pack or types you mean, what to leave out, add or swap, and which exact file you named | Undo anything: it can only offer to |
| The words of its answer | Get a file name or path [from a tool](../crates/core/src/agent/tests.rs) (`no_answer_holds_a_path_text_beyond_the_excerpt_or_the_owner_profile`) |

## The two AIs

The user picks one. [`classify_setup`](../crates/app/src/agent_panel/run.rs) turns that
choice into a model for the chat, labels and scans. The tools and rules are the same for both.

- **Cloud: DeepSeek at Nebius.** The default ([`ProviderConfig::default`](../crates/core/src/provider/config.rs)).
  The app sends nothing until the user agrees: [`notice_gate`](../crates/app/src/consent.rs), test
  `the_first_text_send_waits_for_the_notice`. The `docpack` command does not ask
  ([`make_backend`](../crates/cli/src/classify_cmd.rs)).
- **On this Mac: Qwen** ([ADR 0011](decisions/0011-model-on-this-mac.md)). The app starts
  llama.cpp's `llama-server` itself: [`LocalModel::provider`](../crates/app/src/local_model.rs).
  Only this Mac can connect (`only_this_mac_can_connect`, same file), and calls
  [never go through a proxy](../crates/core/tests/provider_proxy.rs). `docpack` does not start Qwen: it
  reads [`provider.toml`](../crates/cli/src/pack_cmd/mod.rs) (`load_config`).

**Today the user installs llama.cpp and puts Qwen's two files in place by hand.** If one is missing, the
app says which and what to do (`a_missing_program_or_file_says_what_to_do`, in
[local_model.rs](../crates/app/src/local_model.rs)). The code that downloads them
([ADR 0012](decisions/0012-download-qwen-in-the-app.md)) is in core and tested
([`download`](../crates/core/src/qwen_files.rs)), but nothing in the app calls it yet.

## Who touches files?

| Who | What they can do | Code |
|---|---|---|
| Indexing | Read files in the folders you added. It follows no links out of them | [`walk_until`](../crates/core/src/index.rs), tests [`walks_only_the_given_roots` and `does_not_follow_symlinks_out_of_the_root`](../crates/core/src/index/tests.rs) |
| Reading | Open only a file that is in the index and has not changed since | [`Extractor::extract`](../crates/core/src/extract.rs), tests [`a_file_outside_the_index_is_refused` and `a_file_with_the_same_size_but_other_bytes_is_refused`](../crates/core/src/extract/tests.rs) |
| The AI | Call the tools in one list. None of them changes a file | [`definitions`](../crates/core/src/agent/tools/definitions.rs), [`Session::run`](../crates/core/src/agent/tools.rs) |
| You, with a plan | Copy its files, or export them as one PDF | [`apply_saved_plan` and `export_saved_plan`](../crates/app/src/apply_flow.rs) |
| You, in the file list | Move, rename and copy inside added folders. Copy a file in from Finder | [`move_files`, `rename_file`, `copy_files`, `copy_dropped_files`](../crates/core/src/file_actions.rs) |
| You, with a form | Save a filled copy next to the original | [`save_filled_copy`](../crates/core/src/file_actions.rs) |
| You, with undo | Remove the copies a plan or a paste made, or put a moved file back | [`undo`](../crates/core/src/apply.rs), [`undo_action`](../crates/core/src/file_actions.rs) |
| The app, when it starts | Remove what its own unfinished copies left behind | [`remove_unfinished_copies`](../crates/core/src/file_actions/copy.rs) |

One tool does write to the index: `classify_document` labels a document again and saves the new label
([`Session::classify`](../crates/core/src/agent/tools.rs)). The final check then uses the new fields.

## How do originals stay safe?

- **Apply only reads them.** [`copy_and_hash`](../crates/core/src/apply.rs) opens the original for
  reading. Test: [`apply_leaves_sources_untouched`](../crates/core/src/apply/tests.rs).
- **A changed file is not copied.** Before Apply copies anything, it compares each file with the one the
  rules checked: [`build_apply_plan`](../crates/app/src/apply_flow.rs), test
  `a_source_changed_since_indexing_copies_nothing`.
- **Nothing is overwritten.** A taken name gets a suffix. The last step is a rename that fails if the
  name is taken: [`rename_exclusive`](../crates/core/src/file_actions.rs). A disk without that rename gets
  a second copy, made only if the name is free: [`copy_to_final_name`](../crates/core/src/file_actions/copy.rs).
  Test: [`a_name_clash_gets_a_suffix_and_the_existing_file_is_not_overwritten`](../crates/core/src/apply/tests.rs).
- **Quitting half-way leaves no cut-off document.** A copy has a hidden name until all its bytes are on
  the disk: [`start_copy` and `finish_copy`](../crates/core/src/file_actions/copy.rs). On a disk without
  that rename, a cut-off copy can stay until the app's next start, and the index skips it. Tests:
  [`quitting_during_an_apply_leaves_only_whole_documents_that_undo_removes` and
  `quitting_during_the_second_write_on_exfat_never_makes_a_cut_off_document`](../crates/core/src/file_actions/tests/quit_half_way.rs).
- **Your own moves stay inside the folders you added.** Test:
  [`nothing_outside_the_added_folders_is_touched`](../crates/core/src/file_actions/tests.rs).

[ADR 0009](decisions/0009-user-moves-in-list.md) lists the known limits, such as a quit in the moment
between the rename and saving the log.

## How are AI answers kept apart from rule checks?

- **The AI fills in fields, and the rules read them.** A rule gets the fields, a date and the owner's
  name: [`check_single`](../crates/core/src/rules.rs) and [`check_requirement`](../crates/core/src/rules/set.rs).
  Rules call no model and never read the clock.
- **The rules pick the files.** The AI names the pack or the document types, what to leave out, add or
  swap, and any exact file the user asked for: [`definitions`](../crates/core/src/agent/tools/definitions.rs),
  test [`a_plan_is_changed_only_where_the_user_asked`](../crates/core/src/agent/tests.rs). For each slot,
  [`filled_slot`](../crates/core/src/agent/tools.rs) calls the rules' own [`pick`](../crates/core/src/picker.rs).
  An older form of the call, where the AI fills the slots, still works but is no longer offered to it.
- **The finished plan is checked again.** [`verify`](../crates/core/src/verify.rs) runs every rule and
  sets each status from the results alone. The AI's reason is kept in a separate field and clears nothing:
  [`an_expired_passport_is_a_problem_whatever_the_model_says`](../crates/core/src/verify/tests.rs).
- **An exact file is the user's choice, so it goes in even if a check fails,** with the warning:
  [`an_expired_passport_goes_in_with_its_warning_only_as_an_exact_file`](../crates/core/src/agent/tests.rs).
  The AI is asked to quote the user's own words for it, and a wrong quote is refused:
  [`asked_files` and `user_said`](../crates/core/src/agent/tools.rs), test
  `an_exact_file_needs_words_the_user_wrote`. An id alone, the older form in
  [`AskedFile`](../crates/core/src/agent/tools/args.rs), still gets in
  without that check. Code can't know that the AI took the right file, so the plan asks the user to
  check. A type with no rules is `not checked`, never `ok`: `an_exact_file_goes_in_as_that_file_only_and_not_checked`.

**A status informs, it does not block.** Apply also copies a plan with problems
([`a_plan_that_is_not_all_ok_is_copied_with_a_note`](../crates/app/src/apply_flow.rs)), and the pack's
`README.txt` ticks only what passed
([`the_readme_ticks_only_what_passed_its_checks`](../crates/core/src/apply/tests.rs)). In a slot filled by
type, [`is_copied`](../crates/core/src/verify.rs) always leaves out a wrong type, another person's
document and a second copy.

## What happens when the AI fails or is wrong?

### It fails

| What fails | What happens | Code or test |
|---|---|---|
| Labelling | A retry (not for a cut-off reply), then a second model, then a guess from keywords and the file name. With Qwen, the second model is Qwen again | [`run_chain`](../crates/core/src/classify/chain.rs), [`ProviderConfig::local`](../crates/core/src/provider/config.rs) |
| Reading a scan | No retry. The file gets no label, and nothing is saved, so a later run can try again | [`classify_files`](../crates/app/src/classify_step.rs), [`a_provider_error_is_traced_and_not_cached`](../crates/core/src/extract/tests.rs) |
| The chat, on a ready pack (`Request::Pack`) | The rules pick the files without the AI, and the plan says so. `docpack pack` does the same | [`a_failed_agent_run_on_a_pack_falls_back_to_the_rules_with_a_warning`](../crates/app/src/pipeline/tests.rs), [`run_agent`](../crates/cli/src/pack_cmd/mod.rs) |
| The chat, on a typed message (`Request::Question`) | An error and no plan, also if the message asked for a pack | [`a_failed_question_is_an_error_with_no_fallback`, `typed_text_always_goes_to_the_agent_as_a_question`](../crates/app/src/pipeline/tests.rs) |
| Qwen can't start | An error. Nothing goes to Nebius instead | [`ClassifySetup::provider`](../crates/app/src/classify_step.rs) |
| Qwen stops, or the user presses Stop | The call ends as cancelled, and no guess is saved | [`calls_end_as_cancelled_once_the_program_is_gone`](../crates/app/src/local_model.rs), [`stop_as_the_last_model_fails_saves_no_guess`](../crates/core/src/classify/chain/tests.rs) |
| The chat never finishes | It stops after `MAX_TURNS` model turns | [`the_run_stops_after_10_turns`](../crates/core/src/agent/engine/tests.rs) |

A keyword guess has a type but no name or dates
([`level_3_the_heuristic_answers_when_every_model_fails`](../crates/core/src/classify/chain/tests.rs)). A
missing expiry date is `unknown`, which is not a pass
([`a_missing_expiry_date_is_an_unknown_warning_not_a_pass`](../crates/core/src/verify/tests.rs)). The guess
is stored like any label, so the app does not ask the AI again by itself
([`unclassified_files`](../crates/app/src/classify_step.rs)). Issue
[#209](https://github.com/goingtogogo/ai-doc-packer/issues/209) is about this gap.

### It is wrong

- **A label in the wrong shape** is refused and counts as a failure: [`parse_fields`](../crates/core/src/classify/chain.rs).
- **A date in an answer that no tool gave** is sent back once. If it is still wrong, code writes the
  documents' dates instead, or asks the user to check: [`ask_about_plan`](../crates/core/src/agent.rs), test
  [`a_date_no_document_has_is_sent_back_once_and_never_shown`](../crates/core/src/agent/tests.rs). This
  second try has its own `MAX_TURNS`.
- **A wrong type** can be corrected by the user, and no later AI answer replaces it:
  [`a_type_set_by_hand_wins_over_a_new_model_answer`](../crates/core/src/classify/chain/tests.rs).
- **A wrong name or date is the weak spot.** The rules trust the fields, so a misread expiry date can
  pass. If code finds dates in the text, it asks the AI to choose from those
  ([`classification_schema`](../crates/core/src/classify/chain.rs)), but
  [`parse_fields`](../crates/core/src/classify/chain.rs) does not check the reply against them (issue
  [#208](https://github.com/goingtogogo/ai-doc-packer/issues/208)). The user can correct only the type:
  [`set_user_type`](../crates/core/src/db/classifications.rs).

## How does undo work?

1. **Every copy is logged** with its path, original, hash, device and inode:
   [`log_created_file`](../crates/core/src/db/operations.rs). The log is saved in the same step as the
   copy gets its name: [`move_logged`](../crates/core/src/file_actions.rs).
2. **Undo checks before it deletes.** [`remove_copy`](../crates/core/src/file_actions.rs) removes a copy
   only if it is the same file with the same bytes, and the original still has those bytes too. Test:
   [`undo_keeps_a_copy_whose_source_is_gone_or_changed`](../crates/core/src/apply/tests.rs). An exported
   PDF goes only if every document in it is unchanged:
   [`undo_keeps_the_pdf_when_an_original_is_gone_or_changed`](../crates/core/src/file_actions/tests/export_safety.rs).
3. **If not, the copy stays,** and the user is told why: [`KeepReason`](../crates/core/src/apply.rs). The
   other copies are still removed, and the folder itself stays:
   [`undo_removes_every_created_file_and_keeps_the_folder`](../crates/core/src/apply/tests.rs).

- **Moves and renames** are put back after the same check of the file, if the old name is still free:
  [`undo_action`](../crates/core/src/file_actions.rs).
- **A filled form is never removed,** as no other file holds what the user typed:
  [`undo_never_touches_a_filled_copy`](../crates/core/src/file_actions/tests/filled_copy.rs).
- **Only the user starts an undo.** The AI can offer one, and nothing is removed until the user confirms:
  [`undo_last_apply_only_proposes_and_removes_nothing`](../crates/core/src/agent/tests.rs).
- **After a restart,** the app's own undo no longer knows the last Apply ([`last_apply`](../crates/app/src/agent_panel.rs)
  is for this session). The log is on disk, so the chat can still offer it
  ([`latest_apply`](../crates/core/src/db/operations.rs)), and so can [`docpack undo`](cli.md).

A known gap: an edit in the instant between the last check and the delete is lost
([ADR 0004](decisions/0004-copy-not-move.md)).
