//! The steps before the documents: a folder, then a name. The AI is in `ai_step`.

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use doc_packer_core::provider::{ChatRequest, MockProvider, MockStep, Provider};
use gpui_kit::Focusable as _;

use super::*;
use crate::consent::notice_gate;
use crate::indexer::check_disk;
use crate::settings::OnboardingStep;

mod ai_step;

const NORMAL: f32 = 1040.0;
const SMALLEST: f32 = 700.0;

/// The AI is chosen already, so the name is the last step.
fn no_folder() -> Settings {
    Settings {
        model: ModelSetting::Chosen(ModelChoice::Hosted),
        ..Settings::default()
    }
}

impl TestWindow {
    /// A start with these settings; the documents folder holds these files.
    fn first_start(cx: &mut TestAppContext, settings: &Settings, files: &[&str]) -> TestWindow {
        let (docs, data) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        for name in files {
            // Each with its own content, as the app counts copies once.
            fs::write(docs.path().join(name), name).unwrap();
        }
        settings.save(&settings_path(data.path())).unwrap();
        TestWindow::start(cx, NORMAL, [docs, data])
    }

    /// Quits and starts again with the same folders.
    fn restart(self, cx: &mut TestAppContext) -> TestWindow {
        let TestWindow { _dirs, .. } = self;
        TestWindow::start(cx, NORMAL, _dirs)
    }

    fn step(&mut self) -> Option<OnboardingStep> {
        let workspace = self.workspace.clone();
        self.cx
            .update(|_, cx| workspace.update(cx, |workspace, cx| workspace.onboarding_step(cx)))
    }

    fn saved(&self) -> Settings {
        Settings::load(&settings_path(self._dirs[1].path())).unwrap()
    }

    /// "Choose a folder", then this folder in the dialog.
    fn choose_folder(&mut self, folder: PathBuf) {
        self.click("choose-folder");
        assert!(self.cx.did_prompt_for_paths());
        self.cx
            .simulate_path_prompt_response(|_| Some(vec![folder]));
        self.wait_for("the folder", |window| window.index_is_free());
    }

    fn index_is_free(&mut self) -> bool {
        let workspace = self.workspace.clone();
        self.cx
            .update(|_, cx| workspace.update(cx, |workspace, cx| !workspace.index_in_use(cx)))
    }

    fn type_in_step(&mut self, name: &str) {
        self.cx.update(|window, cx| window.input(name, cx));
        self.cx.run_until_parked();
    }

    fn shows(&mut self, name: &'static str) -> bool {
        self.cx.update(|window, cx| window.render_frame(cx));
        self.cx.debug_bounds(name).is_some()
    }

    fn has(&mut self, id: &'static str) -> bool {
        self.cx.update(|window, cx| {
            window.render_frame(cx);
            window.try_find(id).is_some()
        })
    }

    fn chat_is_on_screen(&mut self) -> bool {
        let workspace = self.workspace.clone();
        self.cx
            .update(|_, cx| workspace.update(cx, |workspace, cx| workspace.chat_shows(cx)))
    }

    fn is_labelling(&mut self) -> bool {
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.read(cx);
            library.job().is_some_and(|job| job.classifying)
        })
    }

    fn name_has_keyboard(&mut self) -> bool {
        self.cx.update(|window, cx| {
            let name = &self.workspace.read(cx).onboarding.name;
            name.read(cx).focus_handle(cx).is_focused(window)
        })
    }

    fn listed_files(&mut self) -> Vec<String> {
        self.cx.update(|_, cx| {
            let rows = self.workspace.read(cx).library.read(cx).rows();
            rows.iter().map(|row| row.name.clone()).collect()
        })
    }

    /// The files the user agreed to by adding their folder.
    fn agreed(&mut self) -> HashSet<String> {
        let files = self
            .cx
            .update(|_, cx| self.workspace.read(cx).follower.within_limit());
        match files {
            FilesToLabel::WithinLimit { agreed, .. } => agreed,
            FilesToLabel::Only(_) => panic!("a batch"),
        }
    }

    /// Long enough for the folder watcher and the wait before new files are labelled.
    fn time_passes(&mut self) {
        for _ in 0..20 {
            self.cx.executor().advance_clock(Duration::from_millis(300));
            self.cx.run_until_parked();
        }
    }

    fn paper_left(&mut self) -> Pixels {
        self.bounds("front-paper").left()
    }
}

#[gpui_kit::test]
fn with_no_folder_only_the_first_step_shows(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &[]);
    assert_eq!(window.step(), Some(OnboardingStep::Folder));
    assert!(window.has("choose-folder") && window.shows("what-happens-next"));
    assert!(window.shows("onboarding-step"));
    assert!(!window.has("onboarding-back"));
    assert!(!window.shows("file-card") && !window.shows("top-search"));
    assert!(!window.has("toggle-chat"));
}

#[gpui_kit::test]
fn the_steps_add_the_folder_save_the_name_and_open_the_documents(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &[]);
    let folder = window.path_of("");
    window.choose_folder(folder.clone());
    assert_eq!(window.step(), Some(OnboardingStep::Name));
    assert!(window.has("onboarding-back") && !window.has("choose-folder"));
    assert!(!window.shows("file-card"));
    assert_eq!(window.saved().folders, [folder.canonicalize().unwrap()]);
    assert!(window.saved().onboarding);

    // The box has the keyboard already.
    window.type_in_step("  Jordan Sample ");
    window.press("enter");
    assert_eq!(window.step(), None);
    assert!(window.shows("file-card") && window.list_has_keyboard());
    let saved = window.saved();
    assert_eq!(
        (saved.owner_name.as_str(), saved.onboarding),
        ("Jordan Sample", false)
    );
    // Nothing to read about it: the documents are there.
    assert!(!window.status().contains("Settings saved"));
}

#[gpui_kit::test]
fn someone_who_has_a_folder_never_sees_the_steps(cx: &mut TestAppContext) {
    // No name, as in a file from before the onboarding.
    let mut window = TestWindow::open(cx, WIDE);
    assert_eq!(window.step(), None);
}

#[gpui_kit::test]
fn a_known_name_is_not_asked_again(cx: &mut TestAppContext) {
    let settings = Settings {
        owner_name: "Jordan Sample".into(),
        ..no_folder()
    };
    let mut window = TestWindow::first_start(cx, &settings, &[]);
    let folder = window.path_of("");
    window.choose_folder(folder);
    assert_eq!(window.step(), None);
    assert!(window.list_has_keyboard());
}

#[gpui_kit::test]
fn a_quit_half_way_goes_on_at_the_name(cx: &mut TestAppContext) {
    let names: Vec<String> = (0..25).map(|n| format!("{n}.pdf")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut window = TestWindow::first_start(cx, &no_folder(), &names);
    let folder = window.path_of("");
    window.choose_folder(folder);

    let mut window = window.restart(cx);
    assert_eq!(window.step(), Some(OnboardingStep::Name));
    // The user added this folder, so its files are not "new files" to ask about one by one.
    window.wait_for("the check of the folder", |window| {
        window.time_passes();
        window.agreed().len() == 25
    });
}

/// Continue can come before the first look at the folders, which tells what the user added.
#[gpui_kit::test]
fn a_quick_continue_after_a_restart_still_labels_everything(cx: &mut TestAppContext) {
    let names: Vec<String> = (0..25).map(|n| format!("{n}.pdf")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let settings = Settings {
        model: ModelSetting::Chosen(ModelChoice::ThisMac),
        ..no_folder()
    };
    let mut window = TestWindow::first_start(cx, &settings, &names);
    let folder = window.path_of("");
    window.choose_folder(folder);

    let mut window = window.restart(cx);
    window.click("onboarding-continue");
    assert!(!window.is_labelling() && window.agreed().is_empty());
    // Without the model on this Mac labelling ends at once, and the footer says so.
    window.wait_for("labelling", |window| {
        window.time_passes();
        !window.status().is_empty()
    });
    assert_eq!(window.agreed().len(), 25);
}

#[gpui_kit::test]
fn without_a_name_the_chat_asks_for_it_later(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &[]);
    let folder = window.path_of("");
    window.choose_folder(folder);
    window.click("onboarding-continue");
    assert_eq!(window.step(), None);
    assert!(!window.saved().onboarding && !window.chat_is_on_screen());

    window.wait_for("the index", |window| window.index_is_free());
    let panel = window
        .cx
        .update(|_, cx| window.workspace.read(cx).panel.clone());
    window.cx.update(|_, cx| {
        let message = Message::typed("my visa pack".into());
        panel.update(cx, |_, cx| cx.emit(PanelEvent::RunRequested(message)))
    });
    window.cx.run_until_parked();
    assert!(window.chat_is_on_screen());
}

/// With the hosted model, labelling would read the API key, which fails a test.
#[gpui_kit::test]
fn nothing_is_labelled_before_the_last_step(cx: &mut TestAppContext) {
    for model in [ModelChoice::Hosted, ModelChoice::ThisMac] {
        let settings = Settings {
            model: ModelSetting::Chosen(model),
            // Even then: no question would stop it.
            provider_notice_acknowledged: true,
            ..no_folder()
        };
        let mut window = TestWindow::first_start(cx, &settings, &["a.pdf"]);
        let folder = window.path_of("");
        window.choose_folder(folder);
        fs::write(window.path_of("later.pdf"), "later").unwrap();
        window.time_passes();
        assert_eq!(window.step(), Some(OnboardingStep::Name));
        assert!(!window.is_labelling() && window.status().is_empty());

        if model == ModelChoice::ThisMac {
            window.wait_for("the index", |window| window.index_is_free());
            let (workspace, mut labelling) = (window.workspace.clone(), false);
            window.cx.update(|window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.finish_name_step(window, cx);
                    let library = workspace.library.read(cx);
                    labelling = library.job().is_some_and(|job| job.classifying);
                })
            });
            assert!(labelling);
            window.wait_for("the end", |window| window.index_is_free());
        }
    }
}

#[gpui_kit::test]
fn labelling_waits_for_the_index_after_the_last_step(cx: &mut TestAppContext) {
    let settings = Settings {
        model: ModelSetting::Chosen(ModelChoice::ThisMac),
        ..no_folder()
    };
    let mut window = TestWindow::first_start(cx, &settings, &["a.pdf"]);
    let folder = window.path_of("");
    window.choose_folder(folder);
    let library = window
        .cx
        .update(|_, cx| window.workspace.read(cx).library.clone());
    window.cx.update(|_, cx| {
        library.update(cx, |library, cx| {
            library.pretend_job(Some(IndexJob::quiet()), cx)
        })
    });
    window.click("onboarding-continue");
    assert!(!window.is_labelling());

    window.cx.update(|_, cx| {
        library.update(cx, |library, cx| library.pretend_job(None, cx));
    });
    // Without the model on this Mac it ends at once, and the footer says so.
    window.wait_for("labelling", |window| !window.status().is_empty());
}

/// Nothing leaves the Mac before the answer, and the question does not cover a step.
#[gpui_kit::test]
fn the_question_before_sending_shows_after_the_steps(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &[]);
    let folder = window.path_of("");
    window.choose_folder(folder);
    let (workspace, library, panel) = window.cx.update(|_, cx| {
        let workspace = window.workspace.read(cx);
        (
            window.workspace.clone(),
            workspace.library.clone(),
            workspace.panel.clone(),
        )
    });
    // As if something asked after all.
    window.cx.update(|_, cx| {
        panel.read(cx).consent().ask();
        library.update(cx, |_, cx| cx.notify());
    });
    window.cx.run_until_parked();
    assert_eq!(window.step(), Some(OnboardingStep::Name));
    assert!(!window.chat_is_on_screen() && !window.has("notice-send"));

    window.click("onboarding-continue");
    window.wait_for("the index", |window| window.index_is_free());
    let mock = Arc::new(MockProvider::new(vec![MockStep::Timeout]));
    let consent = window.cx.update(|_, cx| {
        let files = workspace.read(cx).follower.within_limit();
        let dir = window._dirs[1].path();
        let run = panel.update(cx, |panel, _| {
            panel.classify_run(dir, ModelChoice::Hosted, false, files)
        });
        run.ok().unwrap().consent
    });
    let gate = notice_gate(
        &Provider::mock(&mock),
        consent,
        Arc::new(AtomicBool::new(false)),
    );
    let call = std::thread::spawn(move || {
        let _ = gate.chat(&ChatRequest::new("m", Vec::new()), &mut |_| {
            std::ops::ControlFlow::Continue(())
        });
    });
    window.wait_for("the question", |window| {
        window
            .cx
            .update(|_, cx| library.update(cx, |_, cx| cx.notify()));
        window.has("notice-send")
    });
    assert!(window.chat_is_on_screen());
    assert!(mock.requests().is_empty());

    window.click("notice-send");
    call.join().unwrap();
    assert_eq!(mock.requests().len(), 1);
}

#[gpui_kit::test]
fn a_setup_error_shows_after_the_steps(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &[]);
    let folder = window.path_of("");
    let library = window
        .cx
        .update(|_, cx| window.workspace.read(cx).library.clone());
    window.workspace = window.cx.update(|window, cx| {
        let panel = cx.new(|cx| AgentPanel::new(window, cx));
        panel.update(cx, |panel, _| panel.pretend_setup_error());
        let started = Instant::now();
        cx.new(|cx| Workspace::with_panel(started, library.clone(), panel, window, cx))
    });
    assert!(!window.chat_is_on_screen());
    window
        .cx
        .update(|_, cx| library.update(cx, |library, cx| library.add_chosen(&[folder], cx)));
    window.wait_for("the folder", |window| window.index_is_free());
    assert_eq!(window.step(), Some(OnboardingStep::Name));
    assert!(!window.chat_is_on_screen());

    let workspace = window.workspace.clone();
    window.cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| workspace.finish_name_step(window, cx))
    });
    assert!(window.chat_is_on_screen());
}

#[gpui_kit::test]
fn going_back_lets_the_user_choose_again(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &[]);
    let folder = window.path_of("");
    let other = TempDir::new().unwrap();
    let other = other.path().canonicalize().unwrap();
    for choice in [folder.clone(), folder, other.clone()] {
        let outside = window.paper_left();
        window.choose_folder(choice);
        assert_eq!(window.step(), Some(OnboardingStep::Name));
        assert!(window.name_has_keyboard());
        // The papers start from where they were, not from inside the folder.
        let first = window.paper_left();
        window.time_passes();
        assert!(window.paper_left() < first && first <= outside);
        assert_eq!(window.saved().folders.len(), 1);

        window.click("onboarding-back");
        assert_eq!(window.step(), Some(OnboardingStep::Folder));
        assert!(window.saved().folders.is_empty() && !window.saved().onboarding);
        window.time_passes();
        window.wait_for("the index", |window| window.index_is_free());
    }

    window.click("choose-folder");
    window.cx.simulate_path_prompt_response(|_| None);
    window.cx.run_until_parked();
    assert_eq!(window.step(), Some(OnboardingStep::Folder));
}

/// The user took the first folder back, so none of its files may be labelled.
#[gpui_kit::test]
fn the_files_of_a_folder_taken_back_are_forgotten(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &["a.pdf"]);
    let folder = window.path_of("");
    window.choose_folder(folder);
    window.click("onboarding-back");
    window.wait_for("the index without it", |window| {
        window.time_passes();
        window.index_is_free() && window.listed_files().is_empty()
    });

    let other = TempDir::new().unwrap();
    fs::write(other.path().join("b.pdf"), "b").unwrap();
    window.choose_folder(other.path().to_path_buf());
    assert_eq!(window.listed_files(), ["b.pdf"]);
    let folders = window.saved().folders;
    let check = check_disk(&db_path(window._dirs[1].path()), &folders).unwrap();
    assert!(check.matches);
    assert_eq!(check.unlabelled.len(), 1);
    // Only the app's list changed, nothing on disk.
    assert!(window.path_of("a.pdf").exists());
}

/// Otherwise the next start would go on with the folder the user did not want.
#[gpui_kit::test]
fn a_quit_right_after_back_starts_at_the_folder(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &["a.pdf"]);
    let folder = window.path_of("");
    window.choose_folder(folder.clone());

    // Back also works in a later session.
    let mut window = window.restart(cx);
    assert_eq!(window.step(), Some(OnboardingStep::Name));
    window.click("onboarding-back");

    let mut window = window.restart(cx);
    assert_eq!(window.step(), Some(OnboardingStep::Folder));
    let other = TempDir::new().unwrap();
    fs::write(other.path().join("b.pdf"), "b").unwrap();
    window.choose_folder(other.path().to_path_buf());
    assert_eq!(window.step(), Some(OnboardingStep::Name));
    assert_eq!(window.listed_files(), ["b.pdf"]);
    assert!(folder.join("a.pdf").exists());
}

/// A change on disk can keep the index busy just then.
#[gpui_kit::test]
fn back_works_while_the_index_is_in_use(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &["a.pdf"]);
    let folder = window.path_of("");
    window.choose_folder(folder);
    let library = window
        .cx
        .update(|_, cx| window.workspace.read(cx).library.clone());
    window.cx.update(|_, cx| {
        library.update(cx, |library, cx| {
            library.pretend_job(Some(IndexJob::quiet()), cx)
        })
    });
    window.click("onboarding-back");
    assert_eq!(window.step(), Some(OnboardingStep::Folder));
    assert!(window.saved().folders.is_empty());

    window.cx.update(|_, cx| {
        library.update(cx, |library, cx| library.pretend_job(None, cx));
    });
    window.wait_for("the index without it", |window| {
        window.time_passes();
        window.index_is_free() && window.listed_files().is_empty()
    });
}

/// Later the footer counts what can't be read, and the other folders are added.
#[gpui_kit::test]
fn a_locked_folder_does_not_refuse_the_others_later(cx: &mut TestAppContext) {
    let settings = Settings {
        owner_name: "Jordan Sample".into(),
        model: ModelSetting::Chosen(ModelChoice::ThisMac),
        ..no_folder()
    };
    let mut window = TestWindow::first_start(cx, &settings, &[]);
    let folder = window.path_of("");
    window.choose_folder(folder);
    let other = TempDir::new().unwrap();
    let folders = ["locked", "open"].map(|name| other.path().join(name));
    for folder in &folders {
        fs::create_dir(folder).unwrap();
    }
    fs::set_permissions(&folders[0], fs::Permissions::from_mode(0o000)).unwrap();
    window.cx.update(|_, cx| {
        let library = window.workspace.read(cx).library.clone();
        library.update(cx, |library, cx| library.add_chosen(&folders, cx));
    });
    window.wait_for("the folders", |window| window.index_is_free());
    fs::set_permissions(&folders[0], fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(window.saved().folders.len(), 3);
}

/// Labelling waits for the name again, or starts at once if the name is known.
#[gpui_kit::test]
fn a_folder_added_after_the_last_one_went_is_labelled_in_time(cx: &mut TestAppContext) {
    for name in ["", "Jordan Sample"] {
        let settings = Settings {
            model: ModelSetting::Chosen(ModelChoice::ThisMac),
            ..no_folder()
        };
        let mut window = TestWindow::first_start(cx, &settings, &["a.pdf"]);
        let folder = window.path_of("");
        window.choose_folder(folder.clone());
        window.type_in_step(name);
        window.click("onboarding-continue");
        window.wait_for("labelling", |window| !window.status().is_empty());
        window.wait_for("the index", |window| window.index_is_free());

        let library = window
            .cx
            .update(|_, cx| window.workspace.read(cx).library.clone());
        let added = folder.canonicalize().unwrap();
        window.cx.update(|_, cx| {
            library.update(cx, |library, cx| {
                library.end_message(Cause::Labelling, cx);
                library.remove_folder(added, cx)
            })
        });
        window.wait_for("the empty list", |window| window.index_is_free());
        window.choose_folder(folder);
        if name.is_empty() {
            window.time_passes();
            assert_eq!(window.step(), Some(OnboardingStep::Name));
            assert!(!window.is_labelling() && window.status().is_empty());
        } else {
            assert_eq!(window.step(), None);
            // Without the model on this Mac it ends at once, and the footer says so.
            window.wait_for("labelling", |window| !window.status().is_empty());
        }
    }
}

#[gpui_kit::test]
fn a_name_takes_one_or_two_lines_of_the_paper(cx: &mut TestAppContext) {
    for (name, lines) in [
        ("Jo", 1.0),
        ("Alexandra Montgomery", 2.0),
        ("Alexandra Maria Montgomery-Fitzgerald", 2.0),
    ] {
        let mut window = TestWindow::first_start(cx, &no_folder(), &[]);
        let folder = window.path_of("");
        window.choose_folder(folder);
        window.time_passes();
        window.type_in_step(name);
        let place = window.bounds("name-on-paper");
        assert_eq!(place.size.height, px(lines * 11.0), "{name}");
    }
}

/// The form is not on screen then, but closing the window still asks about it.
#[gpui_kit::test]
fn a_form_not_saved_is_asked_about_after_the_last_folder_goes(cx: &mut TestAppContext) {
    let mut window = TestWindow::with_form(cx, WIDE);
    window.click_middle(form_tests::NAME);
    window.type_text("Jordan");
    let folder = window.path_of("").canonicalize().unwrap();
    window.cx.update(|_, cx| {
        let library = window.workspace.read(cx).library.clone();
        library.update(cx, |library, cx| library.remove_folder(folder, cx));
    });
    window.wait_for("the empty list", |window| window.index_is_free());
    assert_eq!(window.step(), Some(OnboardingStep::Folder));
    assert!(window.is_unsaved());

    if !window.cx.has_pending_prompt() {
        assert!(!window.cx.simulate_close());
    }
    window.cx.simulate_prompt_answer("Discard");
    window.cx.run_until_parked();
    assert!(!window.is_unsaved() && window.cx.simulate_close());
}

#[gpui_kit::test]
fn a_folder_that_cannot_be_read_says_so_in_the_first_step(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &[]);
    let locked = window.path_of("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    for folder in [window.path_of("gone"), locked.clone()] {
        window.choose_folder(folder);
        assert_eq!(window.step(), Some(OnboardingStep::Folder));
        let status = window.status();
        assert!(
            status.starts_with("Folder not added: check in Finder"),
            "{status}"
        );
        assert!(window.bounds("footer-text").size.width > px(100.0));
        assert!(window.saved().folders.is_empty());
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    window.choose_folder(locked);
    assert_eq!(window.step(), Some(OnboardingStep::Name));
}

/// The message says the file can be corrected, so starting must not write over it.
#[gpui_kit::test]
fn settings_that_cannot_be_read_are_left_alone(cx: &mut TestAppContext) {
    let (docs, data) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let path = settings_path(data.path());
    fs::write(&path, "folders = 3").unwrap();
    let mut window = TestWindow::start(cx, NORMAL, [docs, data]);
    assert_eq!(window.step(), Some(OnboardingStep::Folder));
    assert!(window.status().starts_with("Your settings can't be read"));
    // Settings can't be opened in this step.
    assert!(!window.status().contains("in Settings"));
    assert!(window.shows("footer-text"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "folders = 3");
}

#[gpui_kit::test]
fn only_the_keys_that_work_in_a_step_do_something(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &[]);
    let keys = [
        "cmd-,", "cmd-k", "cmd-n", "cmd-f", "cmd-z", "cmd-p", "cmd-y", "space", "escape", "/",
    ];
    for step in [OnboardingStep::Folder, OnboardingStep::Name] {
        for key in keys {
            window.press(key);
            assert_eq!(window.step(), Some(step), "{key}");
            assert!(!window.settings_open() && !window.is_open(), "{key}");
            assert!(!window.cx.did_prompt_for_paths(), "{key}");
        }
        let (adds, settings, full_screen) = window.cx.update(|window, cx| {
            (
                window.is_action_available(&crate::keymap::AddFolder, cx),
                window.is_action_available(&crate::keymap::ToggleSettings, cx),
                window.is_action_available(&crate::keymap::ToggleFullScreen, cx),
            )
        });
        assert_eq!(adds, step == OnboardingStep::Folder);
        assert!(!settings && full_screen);

        window.press("cmd-o");
        assert_eq!(window.cx.did_prompt_for_paths(), adds);
        if adds {
            let folder = window.path_of("");
            window
                .cx
                .simulate_path_prompt_response(|_| Some(vec![folder]));
            window.wait_for("the folder", |window| window.index_is_free());
        }
    }
    window.click("onboarding-continue");
    // ⌘K and the others opened nothing behind the steps either.
    assert!(!window.chat_is_on_screen());
}

#[gpui_kit::test]
fn removing_the_last_folder_starts_again(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.press("cmd-,");
    let folder = window.path_of("").canonicalize().unwrap();
    window.cx.update(|_, cx| {
        let library = window.workspace.read(cx).library.clone();
        library.update(cx, |library, cx| library.remove_folder(folder, cx));
    });
    window.wait_for("the empty list", |window| window.index_is_free());
    assert_eq!(window.step(), Some(OnboardingStep::Folder));
    assert!(!window.settings_open() && !window.is_open());
    assert!(window.has("choose-folder"));
}

#[gpui_kit::test]
fn everything_fits_in_a_small_window(cx: &mut TestAppContext) {
    let mut window = TestWindow::first_start(cx, &no_folder(), &[]);
    for (width, height) in [(NORMAL, 740.0), (SMALLEST, 740.0), (SMALLEST, 420.0)] {
        window.cx.simulate_resize(size(px(width), px(height)));
        window.cx.run_until_parked();
        let next = window.bounds("what-happens-next");
        assert!(next.left() >= px(14.0) && next.right() <= px(width - 14.0));
        // The step's number stays at the bottom, whatever scrolls above it.
        let step = window.bounds("onboarding-step");
        assert_eq!(step.bottom(), px(height - 6.0));
    }
    let folder = window.path_of("");
    window.choose_folder(folder);
    let name = window.bounds("your-name");
    assert!(name.left() >= px(14.0) && name.right() <= px(SMALLEST - 100.0));
}

#[gpui_kit::test]
fn the_papers_move_into_the_folder_and_the_name_lands_on_one(cx: &mut TestAppContext) {
    for reduce_motion in [false, true] {
        let mut window = TestWindow::first_start(cx, &no_folder(), &[]);
        window
            .cx
            .update(|_, cx| cx.set_reduce_motion(reduce_motion));
        let outside = window.paper_left();
        let folder = window.path_of("");
        window.choose_folder(folder);
        let first = window.paper_left();
        window.time_passes();
        let inside = window.paper_left();
        assert_eq!(outside - inside, px(168.0));
        assert_eq!(first == inside, reduce_motion);

        assert!(!window.shows("name-on-paper"));
        window.type_in_step("Jordan");
        assert!(window.shows("name-on-paper"));
        window.click("onboarding-back");
        assert!(!window.shows("name-on-paper"));
    }
}
