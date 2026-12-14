//! Given a command that keeps running, when the user stops the turn, then the turn ends
//! at once, the command card reads as interrupted, and the next turn is not blocked.

use baudet_app::session::tool_turn::ToolTurn;
use baudet_app::session::AppState;
use baudet_backend::scripted::{Script, ScriptedBackend};
use baudet_backend::Backend;
use baudet_core::{AgentMessageItem, ApprovalDecision, CommandExecutionItem, Item, ItemKind, ItemStatus, ThreadEvent};
use baudet_projects::{Catalog, FolderPermission, Permissions};
use baudet_settings::config::ToolMode;
use baudet_settings::Settings;
use baudet_tool::mcp::McpServers;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

// Tests run in parallel inside one process, so the name alone would let one test remove the
// directory another is still using.
fn scratch(name: &str) -> std::path::PathBuf {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let unique = CALLS.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!("baudet-{}-{}-{unique}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn completed(turn: &str, text: &str) -> Vec<ThreadEvent> {
    let events = vec![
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
    let mut events = events;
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

/// The project exactly as the catalogue stores it when the folder is granted full access.
fn project_with_full_access(home: &std::path::Path, folder: &std::path::Path) -> baudet_projects::Project {
    let catalog = Catalog::open(home).unwrap();
    let project = catalog.create_project("Baudet_Rust").unwrap();
    catalog
        .set_folder(
            &project.id,
            folder.to_str(),
            Permissions::encode([FolderPermission::Read, FolderPermission::Write, FolderPermission::Execute]),
        )
        .unwrap();
    Catalog::open(home).unwrap().project(&project.id).expect("the worker sees the project")
}

/// The same project with Codex mode and elevated trust: the run needs no sandbox and no prompt.
fn trusted_codex_project(home: &std::path::Path, folder: &std::path::Path) -> baudet_projects::Project {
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
    catalog.set_trust_elevated(&project.id, true).unwrap();
    Catalog::open(home).unwrap().project(&project.id).expect("the worker sees the project")
}

fn command_row(rows: &[Item]) -> Option<CommandExecutionItem> {
    rows.iter().find_map(|row| match row {
        Item::CommandExecution(command) => Some(command.clone()),
        _ => None,
    })
}

/// Starts a turn that runs `sleep 30` and hands back the worker plus the stop flag.
fn start_a_long_command(
    state: Arc<AppState>,
    folder: &std::path::Path,
    home: &std::path::Path,
) -> (std::thread::JoinHandle<Result<Option<String>, baudet_app::session::TurnBusy>>, Arc<AtomicBool>) {
    let project = project_with_full_access(home, folder);
    let stopped = Arc::new(AtomicBool::new(false));
    let settings = Settings { tool_mode: ToolMode::Auto, ..Default::default() };
    let worker_state = Arc::clone(&state);
    let worker_stopped = Arc::clone(&stopped);
    let worker = std::thread::spawn(move || {
        let mut servers = McpServers::default();
        worker_state.run_tools(
            "Bouw het project",
            None,
            ToolTurn {
                project: Some(&project),
                settings: &settings,
                servers: &mut servers,
                approval: Arc::new(|_| ApprovalDecision::Accept),
                cancelled: Arc::clone(&worker_stopped),
            },
        )
    });
    (worker, stopped)
}

fn running_state() -> (Arc<AppState>, std::path::PathBuf) {
    let home = scratch("stop-turn");
    let folder = home.join("ws");
    std::fs::create_dir_all(&folder).unwrap();
    let backend = Arc::new(ScriptedBackend::new(vec![
        script(completed("tu_1", r#"{"tool":"run_command","arguments":{"command":"sleep 30","timeout_seconds":30}}"#)),
        script(completed("tu_2", "Done.\n[[BAUDET_DONE]]")),
    ]));
    (Arc::new(AppState::new(backend as Arc<dyn Backend>, "system")), home)
}

fn await_the_command_card(state: &AppState) -> Instant {
    let started = Instant::now();
    while command_row(&state.rows()).is_none() {
        assert!(started.elapsed() < Duration::from_secs(10), "de commandokaart bleef uit");
        std::thread::sleep(Duration::from_millis(10));
    }
    started
}

#[test]
fn given_a_command_that_keeps_running_when_the_user_stops_the_turn_then_the_turn_ends_at_once() {
    let (state, home) = running_state();
    let folder = home.join("ws");
    let (worker, stopped) = start_a_long_command(Arc::clone(&state), &folder, &home);

    // De gebruiker drukt Stop terwijl het commando nog loopt.
    let started = await_the_command_card(&state);
    state.cancel_turn();
    stopped.store(true, Ordering::Relaxed);

    let outcome = worker.join();
    let elapsed = started.elapsed();
    assert!(outcome.is_ok(), "de beurt mocht niet panikken");
    assert!(elapsed < Duration::from_secs(5), "de stop moest de beurt meteen beëindigen, dat duurde {elapsed:?}");

    let command = command_row(&state.rows()).expect("de commandokaart blijft staan");
    assert_eq!(command.status, ItemStatus::Interrupted, "een gestopte run is onderbroken, niet mislukt");
    assert_eq!(state.live_turns(), 0, "de beurt is vrijgegeven, de volgende kan meteen");
}

#[test]
fn given_a_turn_that_never_stopped_when_it_finishes_then_its_answer_is_kept_as_ordinary_work() {
    let home = scratch("stop-none");
    let folder = home.join("ws");
    std::fs::create_dir_all(&folder).unwrap();
    let project = trusted_codex_project(&home, &folder);
    let backend = Arc::new(ScriptedBackend::new(vec![
        script(completed(
            "tu_1",
            r#"{"tool":"run_command","arguments":{"command":"touch marker.txt","elevated":true}}"#,
        )),
        script(completed("tu_2", "Klaar.\n[[BAUDET_DONE]]")),
    ]));
    let state = Arc::new(AppState::new(backend as Arc<dyn Backend>, "system"));
    let settings = Settings { tool_mode: ToolMode::Auto, ..Default::default() };
    let failure = {
        let mut servers = McpServers::default();
        state
            .run_tools(
                "Maak een marker",
                None,
                ToolTurn {
                    project: Some(&project),
                    settings: &settings,
                    servers: &mut servers,
                    approval: Arc::new(|_| ApprovalDecision::Accept),
                    cancelled: Arc::new(AtomicBool::new(false)),
                },
            )
            .unwrap()
    };

    assert_eq!(failure, None, "een beurt zonder stop heeft niets afgebroken");
    assert_eq!(state.live_turns(), 0, "de beurt is netjes vrijgegeven");
    let command = command_row(&state.rows()).expect("de commandokaart staat er");
    assert_eq!(command.status, ItemStatus::Completed, "het commando is gewoon gereedgekomen");
    assert!(folder.join("marker.txt").exists(), "het commando heeft echt gedraaid");
}

#[test]
fn given_a_stop_that_arrives_while_a_command_waits_for_approval_when_the_user_stops_then_the_turn_ends_at_once() {
    let (state, home) = running_state();
    let folder = home.join("ws");
    let project = project_with_full_access(&home, &folder);
    let stopped = Arc::new(AtomicBool::new(false));
    let settings = Settings { tool_mode: ToolMode::Auto, ..Default::default() };
    let asker_stopped = Arc::clone(&stopped);
    let worker_stopped = Arc::clone(&stopped);
    let worker_state = Arc::clone(&state);
    let worker = std::thread::spawn(move || {
        let mut servers = McpServers::default();
        worker_state.run_tools(
            "Bouw het project",
            None,
            ToolTurn {
                project: Some(&project),
                settings: &settings,
                servers: &mut servers,
                // De goedkeuringsknop blijft openstaan totdat de stop haar intrekt.
                approval: Arc::new(move |_| {
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while !asker_stopped.load(Ordering::Relaxed) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    ApprovalDecision::Accept
                }),
                cancelled: Arc::clone(&worker_stopped),
            },
        )
    });

    let started = Instant::now();
    stopped.store(true, Ordering::Relaxed);
    let outcome = worker.join();
    let elapsed = started.elapsed();
    assert!(outcome.is_ok(), "de beurt mocht niet panikken");
    assert!(elapsed < Duration::from_secs(5), "een open goedkeuring mocht de stop niet blokkeren: {elapsed:?}");
    assert_eq!(state.live_turns(), 0, "de beurt is vrijgegeven");
}

#[test]
fn given_a_turn_that_is_running_when_the_user_sends_new_work_then_the_state_still_replies() {
    // Deze bewaakt de vastlopende UI: Zelfs tijdens een draaiende beurt mag een
    // tweede aanvraag gewoon een nette afwijzing terugkrijgen in plaats van te hangen.
    let (state, home) = running_state();
    let folder = home.join("ws");
    let (worker, stopped) = start_a_long_command(Arc::clone(&state), &folder, &home);
    let _ = await_the_command_card(&state);

    let settings = Settings { tool_mode: ToolMode::Auto, ..Default::default() };
    let project = project_with_full_access(&home, &folder);
    let replied = Instant::now();
    let busy = {
        let mut servers = McpServers::default();
        state.run_tools(
            "Stop eerst",
            None,
            ToolTurn {
                project: Some(&project),
                settings: &settings,
                servers: &mut servers,
                approval: Arc::new(|_| ApprovalDecision::Accept),
                cancelled: Arc::new(AtomicBool::new(false)),
            },
        )
    };
    assert!(busy.is_err(), "tijdens een draaiende beurt komt er meteen een antwoord op nieuwe werk");
    assert!(replied.elapsed() < Duration::from_secs(2), "de afwijzing kwam niet vast te zitten");

    state.cancel_turn();
    stopped.store(true, Ordering::Relaxed);
    assert!(worker.join().is_ok(), "de eerste beurt liep netjes af");
    assert_eq!(state.live_turns(), 0, "daarna is de staat weer vrij");
}
