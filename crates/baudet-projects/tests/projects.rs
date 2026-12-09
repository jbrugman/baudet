use baudet_core::Msg;
use baudet_projects::{Catalog, FolderPermission, Permissions};
use std::fs;
use tempfile::TempDir;

#[test]
fn failed_catalogue_write_restores_the_conversation_rollout() {
    use baudet_store::{Rollout, SessionMeta};
    let root = TempDir::new().unwrap();
    let catalog = Catalog::open(root.path()).unwrap();
    let id = baudet_projects::new_session_id();
    catalog.upsert_session(&id, None, None, 1).unwrap();
    let mut rollout = Rollout::create(root.path(), &SessionMeta::new(&id)).unwrap();
    rollout.append_msg(&Msg::user("keep this message")).unwrap();
    let path = rollout.path().to_owned();
    drop(rollout);
    let index = root.path().join("projects.json");
    fs::remove_file(&index).unwrap();
    fs::create_dir(index).unwrap();

    assert!(catalog.delete_session(&id, root.path()).is_err());
    assert_eq!(catalog.sessions_in(None)[0].id, id);
    assert!(path.is_dir());
    assert_eq!(
        baudet_store::Transcript::open_or_create(root.path(), &id, None, None).unwrap().message_count().unwrap(),
        1
    );
}

#[test]
fn the_catalogue_survives_a_restart_and_keeps_project_order() {
    let root = TempDir::new().unwrap();
    let catalog = Catalog::open(root.path()).unwrap();
    let active = catalog.create_project(" Active ").unwrap();
    let archived = catalog.create_project("Archived").unwrap();
    catalog.set_archived(&archived.id, true).unwrap();
    catalog.rename_project(&active.id, "Renamed").unwrap();
    catalog.set_folder(&active.id, Some("/tmp/project"), Permissions::encode([FolderPermission::Read])).unwrap();
    drop(catalog);

    let reopened = Catalog::open(root.path()).unwrap();
    let projects = reopened.list_projects();
    assert_eq!(projects.len(), 2);
    assert_eq!(projects[0].name, "Renamed");
    assert_eq!(projects[0].folder_path.as_deref(), Some("/tmp/project"));
    assert!(projects[0].is_granted(FolderPermission::Read));
    assert_eq!(projects[1].id, archived.id);
}

#[test]
fn deleting_a_project_cascades_to_the_session_index() {
    let root = TempDir::new().unwrap();
    let catalog = Catalog::open(root.path()).unwrap();
    let project = catalog.create_project("Project").unwrap();
    catalog.upsert_session("s-one", None, Some(&project.id), 1).unwrap();
    catalog.upsert_session("s-inbox", None, None, 1).unwrap();
    catalog.delete_project(&project.id).unwrap();
    assert!(catalog.sessions_in(Some(&project.id)).is_empty());
    assert_eq!(catalog.sessions_in(None).len(), 1);
    assert!(catalog.project_of_session("s-one").is_none());
}

#[test]
fn the_session_index_keeps_existing_ownership_and_title_override() {
    let root = TempDir::new().unwrap();
    let catalog = Catalog::open(root.path()).unwrap();
    let project = catalog.create_project("Project").unwrap();
    catalog.upsert_session("s-chat", Some("gemma"), Some(&project.id), 0).unwrap();
    catalog.rename_session("s-chat", "  Discuss the diff  ").unwrap();
    catalog.upsert_session("s-chat", None, None, 7).unwrap();

    let stored = fs::read(root.path().join("projects.json")).unwrap();
    let stored: serde_json::Value = serde_json::from_slice(&stored).unwrap();
    let session = stored["sessions"].as_array().unwrap().iter().find(|item| item["id"] == "s-chat").unwrap();
    assert_eq!(session["model"], "gemma");
    assert_eq!(session["project_id"], project.id);
    assert_eq!(session["last_seq"], 7);
    let sessions = catalog.sessions_in(Some(&project.id));
    assert_eq!(sessions[0].title, "Discuss the diff");
}

#[test]
fn a_derived_title_takes_the_first_user_line_and_caps_at_48() {
    let short = Catalog::derived_title(Some(&Msg::user("  \n  First question  \n second line  ")), "s-x");
    assert_eq!(short, "First question");

    let first = Msg::assistant("the wrong role");
    assert_eq!(Catalog::derived_title(Some(&first), "s-x"), "s-x");

    let long = Msg::user("a".repeat(60));
    let capped = Catalog::derived_title(Some(&long), "s-x");
    assert_eq!(capped.chars().count(), 48);
    assert!(capped.ends_with('…'));
    assert!(capped.chars().take(47).eq(std::iter::repeat_n('a', 47)));
}

#[test]
fn a_failed_write_leaves_the_previous_complete_file_intact() {
    let root = TempDir::new().unwrap();
    let catalog = Catalog::open(root.path()).unwrap();
    let project = catalog.create_project("Stays put").unwrap();
    let before = fs::read(root.path().join("projects.json")).unwrap();

    let independent = Catalog::open(root.path()).unwrap();
    assert!(independent.rename_project("unknown", "Must not work").is_err());
    assert_eq!(fs::read(root.path().join("projects.json")).unwrap(), before);
    let _ = project;
}

fn execute_only() -> i32 {
    Permissions::encode([FolderPermission::Execute])
}

#[test]
fn given_a_catalogue_project_when_trust_is_toggled_then_it_survives_a_restart_and_stays_per_project() {
    let root = TempDir::new().unwrap();
    let catalog = Catalog::open(root.path()).unwrap();
    let trusted = catalog.create_project("Trusted").unwrap();
    let plain = catalog.create_project("Plain").unwrap();
    catalog.set_folder(&trusted.id, Some("/tmp/trusted"), execute_only()).unwrap();
    catalog.set_folder(&plain.id, Some("/tmp/plain"), execute_only()).unwrap();
    catalog.set_codex_mode(&trusted.id, true).unwrap();
    catalog.set_codex_mode(&plain.id, true).unwrap();

    catalog.set_trust_elevated(&trusted.id, true).unwrap();

    let reopened = Catalog::open(root.path()).unwrap();
    let projects = reopened.list_projects();
    let trusted = projects.iter().find(|project| project.id == trusted.id).unwrap();
    let plain = projects.iter().find(|project| project.id == plain.id).unwrap();
    assert!(trusted.trust_elevated_enabled(), "the project the user opted into stays trusted");
    assert!(!plain.trust_elevated_enabled(), "trust is per project, never global");
}

#[test]
fn given_a_project_without_codex_mode_when_trust_is_requested_then_it_stays_off() {
    let root = TempDir::new().unwrap();
    let catalog = Catalog::open(root.path()).unwrap();
    let project = catalog.create_project("Without Codex").unwrap();
    catalog.set_folder(&project.id, Some("/tmp/no-codex"), execute_only()).unwrap();

    catalog.set_trust_elevated(&project.id, true).unwrap();

    assert!(!catalog.list_projects()[0].trust_elevated, "trust needs Codex mode and cannot set it up on its own");
}

#[test]
fn given_a_trusted_project_when_codex_mode_goes_off_then_trust_goes_off_too() {
    let root = TempDir::new().unwrap();
    let catalog = Catalog::open(root.path()).unwrap();
    let project = catalog.create_project("Project").unwrap();
    catalog.set_folder(&project.id, Some("/tmp/project"), execute_only()).unwrap();
    catalog.set_codex_mode(&project.id, true).unwrap();
    catalog.set_trust_elevated(&project.id, true).unwrap();

    catalog.set_codex_mode(&project.id, false).unwrap();

    let stored = &catalog.list_projects()[0];
    assert!(!stored.codex_mode_enabled());
    assert!(!stored.trust_elevated, "turning Codex mode off drops the trust opt-in with it");

    catalog.set_codex_mode(&project.id, true).unwrap();
    assert!(
        !catalog.list_projects()[0].trust_elevated_enabled(),
        "switching Codex mode back on does not restore trust"
    );
}

#[test]
fn given_a_trusted_project_when_the_linked_folder_changes_then_trust_is_gone() {
    let root = TempDir::new().unwrap();
    let catalog = Catalog::open(root.path()).unwrap();
    let project = catalog.create_project("Project").unwrap();
    catalog.set_folder(&project.id, Some("/tmp/one"), execute_only()).unwrap();
    catalog.set_codex_mode(&project.id, true).unwrap();
    catalog.set_trust_elevated(&project.id, true).unwrap();

    catalog.set_folder(&project.id, Some("/tmp/two"), execute_only()).unwrap();

    let stored = &catalog.list_projects()[0];
    assert!(!stored.codex_mode_enabled(), "a new folder is not trusted by implication");
    assert!(!stored.trust_elevated);
}
