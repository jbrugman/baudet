use baudet_ui::{chosen_backend, startup_status, with_chosen_backend, Startup, TranscriptApp};
use std::sync::Mutex;
use tempfile::TempDir;

const SCRIPT_WORD: &str = "scripted player";

static HOME_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn the_backend_choice_sets_composer_and_header_together() {
    let _slot = HOME_LOCK.lock().unwrap();
    let home = TempDir::new().expect("a scratch folder to read settings from");
    std::env::set_var("BAUDET_HOME", home.path());

    let (backend, notice) = chosen_backend(&Startup::default());
    let fallback = with_chosen_backend(TranscriptApp::new(backend), false, notice);
    assert!(!fallback.composer_enabled(), "without a server there is nothing to send to");
    assert!(
        fallback.header_status().contains(SCRIPT_WORD),
        "and the header must say what does run: {}",
        fallback.header_status()
    );

    let (backend, notice) = chosen_backend(&Startup { demo: true, ..Startup::default() });
    assert!(notice.is_none(), "--demo is not a fallback and contributes nothing from `chosen_backend`");
    let demo = with_chosen_backend(TranscriptApp::new(backend), true, notice);
    assert!(!demo.composer_enabled(), "--demo has no model to send to");
    assert!(demo.header_status().contains(SCRIPT_WORD), "and the header names the script: {:?}", demo.header_status());

    let bare = TranscriptApp::new(TranscriptApp::demo_backend());
    assert!(!bare.composer_enabled(), "without a chosen backend nothing can be sent");
}

#[test]
fn the_status_line_is_in_every_case_a_word_that_means_something() {
    let script = startup_status(true, None, None);
    assert!(script.contains(SCRIPT_WORD), "--demo names the script: {script:?}");
    let fallback = startup_status(false, Some("scripted player: no protocol"), None);
    assert!(fallback.contains(SCRIPT_WORD), "a fallback repeats its reason: {fallback:?}");
    let server = startup_status(false, None, Some("http://127.0.0.1:1234/v1".to_string()));
    assert!(server.contains("127.0.0.1:1234"), "a server names its endpoint: {server:?}");
    assert!(!startup_status(false, Some(""), Some("http://x/v1".to_string())).contains(SCRIPT_WORD));
    assert!(!startup_status(false, None, None).is_empty(), "even a blind server gets a line");
}
