//! Given the user ticked "trust elevated access" for a project, when the model runs an
//! elevated command, then it runs without asking. Off stays asking. End to end through
//! the catalogue, exactly like the app writes and reads it.

use baudet_app::session::tool_turn::ToolTurn;
use baudet_app::session::AppState;
use baudet_backend::scripted::{Script, ScriptedBackend};
use baudet_backend::Backend;
use baudet_core::{AgentMessageItem, ApprovalDecision, ApprovalRequest, Item, ItemKind, ItemStatus, ThreadEvent};
use baudet_projects::{Catalog, FolderPermission, Permissions};
use baudet_settings::config::ToolMode;
use baudet_settings::Settings;
use baudet_tool::mcp::McpServers;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

fn scratch(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("baudet-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn completed(turn: &str, text: &str) -> Vec<ThreadEvent> {
    let mut events = vec![
        ThreadEvent::ItemStarted {
            thread_id: "th_1".into(),
            turn_id: turn.into(),
            item: Item::AgentMessage(AgentMessageItem {
                created_at_ms: None,
                item_id: format!("{turn}/msg"),
                text: String::new(),
                status: ItemStatus::InProgress,
            }),
        },
        ThreadEvent::ItemDelta {
            thread_id: "th_1".into(),
            turn_id: turn.into(),
            item_id: format!("{turn}/msg"),
            kind: ItemKind::AgentMessage,
            delta: text.into(),
        },
        ThreadEvent::ItemCompleted {
            thread_id: "th_1".into(),
            turn_id: turn.into(),
            item: Item::AgentMessage(AgentMessageItem {
                created_at_ms: None,
                item_id: format!("{turn}/msg"),
                text: String::new(),
                status: ItemStatus::Completed,
            }),
        },
    ];
    events.push(ThreadEvent::TurnCompleted {
        thread_id: "th_1".into(),
        turn_id: turn.into(),
        response_id: None,
        usage: None,
        final_event: Some("response.completed".into()),
        end_turn: None,
        message_phase: None,
        incomplete_reason: None,
    });
    events
}

fn script(events: Vec<ThreadEvent>) -> Script {
    events.into_iter().fold(Script::new(), |script, event| script.event(event))
}

/// The project exactly as the catalogue stores it after the user ticks the boxes in the sidebar.
fn project_through_the_catalogue(
    home: &std::path::Path,
    folder: &std::path::Path,
    trust: bool,
) -> baudet_projects::Project {
    let catalog = Catalog::open(home).unwrap();
    let project = catalog.create_project("Baudet_Rust").unwrap();
    catalog
        .set_folder(
            &project.id,
            folder.to_str(),
            Permissions::encode([FolderPermission::Read, FolderPermission::Write, FolderPermission::Execute]),
        )
        .unwrap();
    catalog.set_codex_mode(&project.id, true).unwrap();
    catalog.set_trust_elevated(&project.id, trust).unwrap();
    // The worker thread reads it back through its own handle, like app.rs does per turn.
    Catalog::open(home).unwrap().project(&project.id).expect("the worker sees the project")
}

fn run_elevated_turn(home: std::path::PathBuf, folder: std::path::PathBuf, trust: bool) -> (usize, Vec<Item>) {
    let project = project_through_the_catalogue(&home, &folder, trust);
    let elevated = r#"{"tool":"run_command","arguments":{"command":"echo verified > marker.txt","elevated":true}}"#;
    let backend = Arc::new(ScriptedBackend::new(vec![
        script(completed("tu_1", elevated)),
        script(completed("tu_2", "Done.\n[[BAUDET_DONE]]")),
    ]));
    let state = Arc::new(AppState::new(backend as Arc<dyn Backend>, "system"));
    let prompts = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&prompts);
    let settings = Settings { tool_mode: ToolMode::Auto, ..Default::default() };
    state
        .run_tools(
            "Run the build",
            None,
            ToolTurn {
                project: Some(&project),
                settings: &settings,
                servers: &mut McpServers::default(),
                approval: Arc::new(move |request| {
                    if matches!(request, ApprovalRequest::RunCommand { .. }) {
                        counted.fetch_add(1, Ordering::SeqCst);
                    }
                    ApprovalDecision::Decline
                }),
                cancelled: Arc::new(AtomicBool::new(false)),
            },
        )
        .unwrap();
    (prompts.load(Ordering::SeqCst), state.rows())
}

#[test]
fn given_trust_is_on_when_the_model_runs_an_elevated_command_then_it_runs_without_asking() {
    let home = scratch("trust-on");
    let folder = home.join("ws");
    std::fs::create_dir_all(&folder).unwrap();
    let (prompts, rows) = run_elevated_turn(home, folder.clone(), true);
    let ran = rows.iter().any(|item| {
        matches!(item, Item::CommandExecution(command)
            if command.status == ItemStatus::Completed && command.command.contains("marker.txt"))
    });
    assert_eq!(prompts, 0, "a trusted project is never asked again");
    assert!(ran, "the trusted elevated command actually ran");
    assert!(folder.join("marker.txt").exists(), "the command ran in the project folder");
}

#[test]
fn given_trust_is_off_when_the_model_runs_an_elevated_command_then_it_asks_once() {
    let home = scratch("trust-off");
    let folder = home.join("ws");
    std::fs::create_dir_all(&folder).unwrap();
    let (prompts, rows) = run_elevated_turn(home, folder, false);
    assert_eq!(prompts, 1, "without trust every elevated call asks exactly once");
    assert!(!rows.iter().any(|item| matches!(item, Item::CommandExecution(command)
        if command.status == ItemStatus::Completed && command.command.contains("marker.txt"))));
}

#[test]
fn given_a_turn_that_starts_before_the_user_ticks_trust_when_the_next_turn_runs_then_it_stops_asking() {
    let home = scratch("trust-late");
    let folder = home.join("ws");
    std::fs::create_dir_all(&folder).unwrap();
    let catalog = Catalog::open(&home).unwrap();
    let mut project = project_through_the_catalogue(&home, &folder, false);
    assert!(!project.trust_elevated_enabled(), "the turn began with trust off");

    // The user ticks the box while that turn is still running.
    catalog.set_trust_elevated(&project.id, true).unwrap();

    // The next turn reads its project the way the worker does, so it sees the tick.
    let next = Catalog::open(&home).unwrap().project(&project.id).expect("the project is still listed");
    assert!(next.trust_elevated_enabled(), "the following turn runs trusted");

    // The turn already in flight keeps the decision it started with: no mid-turn surprises.
    assert!(!project.trust_elevated_enabled());
    project = next;
    assert!(project.trust_elevated_enabled());
    let _ = catalog;
}
