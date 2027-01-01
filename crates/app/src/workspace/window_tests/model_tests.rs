//! Choosing the AI model in Settings. In tests the model on this Mac never starts.

use super::*;

impl TestWindow {
    fn choose(&mut self, radio: &'static str) {
        self.cx.update(|window, cx| window.click(radio, cx));
        self.cx.run_until_parked();
    }

    fn model(&mut self) -> Option<ModelChoice> {
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.read(cx);
            library.settings().chosen_model()
        })
    }

    fn saved_model(&self) -> Option<ModelChoice> {
        let path = settings_path(self._dirs[1].path());
        Settings::load(&path).unwrap().chosen_model()
    }

    fn chat_remembers(&mut self) -> bool {
        self.cx.update(|_, cx| {
            let panel = self.workspace.read(cx).panel.read(cx);
            panel.remembers_something()
        })
    }

    fn talk(&mut self) {
        self.cx.update(|_, cx| {
            let panel = self.workspace.read(cx).panel.clone();
            panel.update(cx, |panel, _| panel.pretend_exchange());
        });
        assert!(self.chat_remembers());
    }

    fn pretend_job(&mut self, job: Option<IndexJob>) {
        self.cx.update(|_, cx| {
            let library = self.workspace.read(cx).library.clone();
            library.update(cx, |library, cx| library.pretend_job(job, cx));
        });
    }

    fn is_free(&mut self) -> bool {
        self.cx
            .update(|_, cx| !self.workspace.read(cx).library.read(cx).is_busy())
    }
}

#[gpui_kit::test]
fn each_change_of_model_is_kept_and_starts_a_new_chat(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.press("cmd-,");
    assert_eq!(window.model(), Some(ModelChoice::Hosted));

    window.talk();
    window.choose("model-this-mac");
    assert_eq!(window.model(), Some(ModelChoice::ThisMac));
    assert_eq!(window.saved_model(), Some(ModelChoice::ThisMac));
    assert!(!window.chat_remembers());
    window.wait_for("labelling", |window| window.is_free());

    // What was said to the model on this Mac must not go to Nebius.
    window.talk();
    window.choose("model-hosted");
    assert_eq!(window.saved_model(), Some(ModelChoice::Hosted));
    assert!(!window.chat_remembers());
}

#[gpui_kit::test]
fn the_model_and_the_chat_stay_while_the_app_is_busy(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.press("cmd-,");
    window.talk();
    window.pretend_job(Some(IndexJob::classifying()));

    window.choose("model-this-mac");

    assert_eq!(window.model(), Some(ModelChoice::Hosted));
    assert!(window.chat_remembers());

    window.pretend_job(None);
    window.choose("model-this-mac");
    assert_eq!(window.model(), Some(ModelChoice::ThisMac));
}

#[gpui_kit::test]
fn choosing_the_same_model_keeps_the_chat(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    window.press("cmd-,");
    window.talk();
    window.choose("model-hosted");
    assert!(window.chat_remembers());
}

/// Qwen shows no notice to say yes to, so without this new files would never get a label.
#[gpui_kit::test]
fn new_files_need_a_yes_for_nebius_only(cx: &mut TestAppContext) {
    let mut window = TestWindow::open(cx, WIDE);
    let may_send = |window: &mut TestWindow| {
        let workspace = window.workspace.clone();
        window
            .cx
            .update(|_, cx| workspace.update(cx, |workspace, cx| workspace.may_send(cx)))
    };
    window.press("cmd-,");
    assert!(!may_send(&mut window));
    window.choose("model-this-mac");
    assert!(may_send(&mut window));
    window.wait_for("labelling", |window| window.is_free());
    window.choose("model-hosted");
    assert!(!may_send(&mut window));
}
