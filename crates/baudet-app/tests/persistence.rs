use baudet_app::session::pump;
use baudet_app::AppState;
use baudet_backend::scripted::{Script, ScriptedBackend};
use baudet_backend::Backend;
use baudet_core::*;
use baudet_store::repository::page;
use std::sync::Arc;
use tokio::sync::mpsc;

fn scratch(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("baudet-persist-{}-{}-{}", name, std::process::id(), line!()))
}

fn answer(turn: &str, text: &str) -> Vec<ThreadEvent> {
    vec![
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
    ]
}

fn persistent(root: &std::path::Path, scripts: Vec<Vec<ThreadEvent>>) -> (Arc<ScriptedBackend>, Arc<AppState>) {
    let scripts: Vec<Script> = scripts
        .into_iter()
        .map(|events| events.into_iter().fold(Script::new(), |script, event| script.event(event)))
        .collect();
    let backend = Arc::new(ScriptedBackend::new(scripts));
    let state = AppState::new(Arc::clone(&backend) as Arc<dyn Backend>, "systeem")
        .with_persistence(root, "model-van-hier")
        .expect("de map is te openen");
    (backend, Arc::new(state))
}

fn run_turn(state: &Arc<AppState>, text: &str) {
    let sent = state.send(text).expect("de beurt moet opeisbaar zijn");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handle = sent.take_reader().expect("één lezer per beurt");
    let folder = Arc::clone(state);
    let reader = std::thread::spawn(move || pump(&handle, |event| folder.apply(event), &tx));
    while rx.blocking_recv().is_some() {}
    reader.join().unwrap();
    state.finish();
    if let Some(reason) = state.persist() {
        panic!("opslaan mislukte: {reason}");
    }
}

fn mentions_exact(state: &AppState, text: &str) -> usize {
    state.rows().iter().filter(|row| baudet_app::reducer::streamed_text(row) == text).count()
}

#[test]
fn given_a_completion_marker_split_across_chat_events_when_the_reply_finishes_then_only_the_answer_is_published_and_saved(
) {
    let root = scratch("hidden-completion-marker");
    let mut events = answer("tu_1", "Ready.\n[[BAUDET_");
    events.insert(
        2,
        ThreadEvent::ItemDelta {
            thread_id: "th_1".into(),
            turn_id: "tu_1".into(),
            item_id: "tu_1/msg".into(),
            kind: ItemKind::AgentMessage,
            delta: "DONE]]".into(),
        },
    );
    if let ThreadEvent::ItemCompleted { item: Item::AgentMessage(message), .. } = &mut events[3] {
        message.text = "Ready.\n[[BAUDET_DONE]]".into();
    }
    let (_, state) = persistent(&root, vec![events]);
    let sent = state.send("Check the result.").unwrap();
    let handle = sent.take_reader().unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    pump(&handle, |event| state.apply(event), &tx);
    drop(tx);
    let mut streamed = String::new();
    while let Some(event) = rx.blocking_recv() {
        match event {
            ThreadEvent::ItemDelta { kind: ItemKind::AgentMessage, delta, .. } => streamed.push_str(&delta),
            ThreadEvent::ItemCompleted { item: Item::AgentMessage(message), .. } => assert_eq!(message.text, "Ready."),
            _ => {}
        }
    }
    assert_eq!(streamed.trim_end(), "Ready.");
    state.finish();
    assert_eq!(state.persist(), None);
    let session = state.build_session().unwrap();
    assert_eq!(session.messages.last().unwrap().content, "Ready.");
    assert_eq!(mentions_exact(&state, "Ready."), 1);
}

#[test]
fn given_chat_messages_when_an_answer_streams_and_is_reloaded_then_both_timestamps_are_preserved() {
    let root = scratch("message-timestamps");
    let (_, state) = persistent(&root, vec![]);
    run_turn(&state, "Question");
    let user_at = state.rows().first().unwrap().message_timestamp().expect("new user message gets a timestamp");

    let events = answer("tu_1", "Answer");
    state.apply(&events[0]);
    let start_at = state
        .rows()
        .iter()
        .find(|item| item.kind() == ItemKind::AgentMessage)
        .and_then(Item::message_timestamp)
        .expect("new answer gets a timestamp");
    for event in &events[1..] {
        state.apply(event);
    }
    let rows = state.rows();
    let answer = rows.iter().find(|item| item.kind() == ItemKind::AgentMessage).unwrap();
    assert_eq!(answer.message_timestamp(), Some(start_at));
    assert_eq!(baudet_app::reducer::streamed_text(answer), "Answer");
    assert_eq!(state.persist(), None);

    let reopened = state.build_session().unwrap();
    assert_eq!(reopened.items.iter().map(Item::message_timestamp).collect::<Vec<_>>(), [Some(user_at), Some(start_at)]);
}

#[test]
fn a_restarted_state_replays_the_finished_turn() {
    let root = scratch("herstart");
    let (_, state) = persistent(&root, vec![answer("tu_1", "het eerste antwoord")]);
    run_turn(&state, "vraag een");
    assert!(state.persists(), "met een map is dit gesprek niet puur in het geheugen");

    let id = state.session_id();
    let reopened = AppState::new(Arc::new(ScriptedBackend::new(vec![])) as Arc<dyn Backend>, "systeem")
        .on_session(&root, &id, "model-van-hier", None)
        .expect("hetzelfde gesprek, dezelfde map");

    let rows = reopened.rows();
    let bodies: Vec<String> = rows.iter().map(baudet_app::reducer::streamed_text).collect();
    assert_eq!(bodies, ["vraag een", "het eerste antwoord"]);
}

#[test]
fn a_restart_reads_the_tail_not_the_whole_past() {
    let root = scratch("paging");
    let turns = 25;
    let scripts: Vec<Vec<ThreadEvent>> =
        (1..=turns).map(|index| answer(&format!("tu_{index}"), &format!("antwoord {index}"))).collect();
    let (_, state) = persistent(&root, scripts);
    for index in 1..=turns {
        run_turn(&state, &format!("vraag {index}"));
    }
    let total = (turns * 2) as u64;

    let id = state.session_id();
    let reopened = AppState::new(Arc::new(ScriptedBackend::new(vec![])) as Arc<dyn Backend>, "systeem")
        .on_session(&root, &id, "model-van-hier", None)
        .expect("hetzelfde gesprek, dezelfde map");

    assert_eq!(reopened.rows().len() as u64, page::INITIAL as u64, "openen leest de staart, niet het bestand");
    assert_eq!(baudet_app::reducer::streamed_text(reopened.rows().last().unwrap()), format!("antwoord {turns}"));
    let (has_more_older, cursor, _) = reopened.paging();
    assert!(has_more_older, "er staan {total} rijen op schijf, dit beeld houdt er {initial}", initial = page::INITIAL);
    assert!(cursor.is_some(), "een cursor hoort er te zijn zolang er ouder is");

    let mut walked = 0usize;
    while let (true, Some(before), _) = reopened.paging() {
        let added = reopened.load_older(before).expect("een ouder venster");
        if added == 0 {
            break;
        }
        walked += added;
        if walked > total as usize {
            panic!("de cursor boekt niet af: {walked} rijen geladen van {total}");
        }
    }
    let (has_more_older, _, _) = reopened.paging();
    assert!(!has_more_older, "scrollen eindigt bij de allereerste rij, niet halverwege");
    assert_eq!(
        reopened.rows().len() as u64,
        total,
        "elke rij één keer en de volledige lading: {} van {total}",
        reopened.rows().len()
    );
    let actual: Vec<_> = reopened.rows().iter().map(baudet_app::reducer::streamed_text).collect();
    let expected: Vec<_> =
        (1..=turns).flat_map(|index| [format!("vraag {index}"), format!("antwoord {index}")]).collect();
    assert_eq!(actual, expected, "terugscrollen behoudt de gespreksvolgorde");
}

#[test]
fn saving_appends_only_the_new_turn() {
    let root = scratch("tail");
    let (_, state) = persistent(&root, vec![answer("tu_1", "antwoord een"), answer("tu_2", "antwoord twee")]);
    run_turn(&state, "vraag een");
    let lines_after_first = count_lines(&root);
    run_turn(&state, "vraag twee");
    let lines_after_second = count_lines(&root);

    assert_eq!(lines_after_first, 2, "one turn leaves exactly question and answer behind: {lines_after_first}");
    let growth = lines_after_second - lines_after_first;
    assert_eq!(growth, 2, "the second turn appends its own two lines, not the whole conversation: {growth}");
    assert_eq!(mentions_exact(&state, "vraag een"), 1, "the past is not written a second time");
}

#[test]
fn a_restart_keeps_the_projects_of_the_conversation() {
    let root = scratch("project");
    let state = AppState::new(Arc::new(ScriptedBackend::new(vec![])) as Arc<dyn Backend>, "systeem")
        .on_session(&root, "s-project", "model-van-hier", Some("p-tuis"))
        .expect("een nieuw gesprek op schijf");
    if let Some(reason) = state.persist() {
        panic!("opslaan mislukte: {reason}");
    }

    let reopened = AppState::new(Arc::new(ScriptedBackend::new(vec![])) as Arc<dyn Backend>, "systeem")
        .on_session(&root, "s-project", "model-van-hier", None)
        .expect("hetzelfde gesprek, dezelfde map");
    assert_eq!(reopened.project().as_deref(), Some("p-tuis"), "de kop draagt het project");
}

#[test]
fn opening_another_store_leaves_the_current_state_untouched() {
    let root = scratch("wissel");
    let (_, state) = persistent(&root, vec![answer("tu_1", "het eerste antwoord")]);
    run_turn(&state, "vraag een");
    let current = state.session_id();

    let (opened, session) = state
        .open_store(&root, "s-ander", "model-van-hier", Some("p-ander"))
        .expect("a second conversation in the same folder");
    assert_eq!(state.session_id(), current, "nothing has been swapped yet");
    assert_eq!(state.rows().len(), 2, "the screen still carries this conversation");
    assert_eq!(session.project_id.as_deref(), Some("p-ander"), "the project comes along with the choice");

    let project = state.switch_to(opened, session);
    assert_eq!(project.as_deref(), Some("p-ander"), "the swap returns the project");
    assert_eq!(state.session_id(), "s-ander", "this handle now serves that conversation");
    assert!(state.rows().is_empty(), "an empty conversation draws an empty screen");
    assert!(state.persists(), "the handle came along, otherwise the next fact would write into the old file");
}

#[test]
fn given_an_active_session_when_its_transcript_is_closed_and_reopened_then_the_session_is_unchanged() {
    let root = scratch("reopen_transcript");
    let (_backend, state) = persistent(&root, vec![]);
    let id = state.session_id();
    let model = state.model();

    state.close_transcript();
    assert!(!state.persists());
    state.reopen_transcript(&root, &id, &model).unwrap();

    assert!(state.persists());
    assert_eq!(state.session_id(), id);
}

#[test]
fn after_the_switch_the_turn_writes_to_the_new_track() {
    let root = scratch("spoor");
    let (_backend, state) = persistent(&root, vec![answer("tu_1", "hier"), answer("tu_2", "ginder")]);
    run_turn(&state, "vraag hier");
    let first_session = state.session_id();

    let (opened, session) = state.open_store(&root, "s-ginder", "model-van-hier", None).expect("open");
    state.switch_to(opened, session);
    run_turn(&state, "vraag ginder");

    assert_eq!(count_lines_in(&root, "s-ginder"), 2, "the turn hangs on the conversation that is open");
    assert_eq!(count_lines_in(&root, &first_session), 2, "the previous conversation keeps its own two lines");
}

#[test]
fn a_restart_continues_where_the_conversation_stopped() {
    let root = scratch("dornummer");
    let (_, state) = persistent(&root, vec![answer("tu_1", "het eerste antwoord")]);
    run_turn(&state, "vraag een");
    let id = state.session_id();

    let script = answer("tu_2", "het tweede antwoord").into_iter().fold(Script::new(), |s, event| s.event(event));
    let reopened_backend = ScriptedBackend::new(vec![script]);
    let reopened = Arc::new(
        AppState::new(Arc::new(reopened_backend) as Arc<dyn Backend>, "systeem")
            .on_session(&root, &id, "model-van-hier", None)
            .expect("hetzelfde gesprek, dezelfde map"),
    );
    assert_eq!(reopened.rows().len(), 2, "de herstart draagt vraag en antwoord");

    run_turn(&reopened, "vraag twee");

    let rows = reopened.rows();
    let bodies: Vec<String> = rows.iter().map(baudet_app::reducer::streamed_text).collect();
    assert_eq!(bodies.len(), 4, "vraag een + antwoord een + vraag twee + antwoord twee: {bodies:?}");
    assert!(bodies.iter().any(|body| body == "vraag twee"), "de nieuwe vraag staat er: {bodies:?}");
    assert!(
        bodies.iter().any(|body| body == "het tweede antwoord"),
        "het antwoord van de tweede beurt staat er: {bodies:?}"
    );
    assert_eq!(mentions_exact(&reopened, "vraag een"), 1, "de oude vraag blijft één keer: {bodies:?}");
}

fn count_lines_in(root: &std::path::Path, session_id: &str) -> usize {
    let mut total = 0usize;
    for day in std::fs::read_dir(root).expect("the data folder") {
        let dir = day.expect("a bucket").path().join(session_id);
        let Ok(items) = std::fs::read_to_string(dir.join("items.jsonl")) else { continue };
        total += items.lines().filter(|line| !line.trim().is_empty()).count();
    }
    total
}

#[test]
fn the_handles_count_is_the_written_count() {
    let root = scratch("telling");
    let (_, state) =
        persistent(&root, vec![answer("tu_1", "het eerste antwoord"), answer("tu_2", "het tweede antwoord")]);
    assert_eq!(state.disk_items(), Some(0), "a conversation that said nothing yet sits on disk with zero lines");
    run_turn(&state, "vraag een");
    let lines_after_first = count_lines(&root);
    assert_eq!(
        state.disk_items(),
        Some(lines_after_first),
        "after one turn: handle {:#?} against disk {lines_after_first}",
        state.disk_items()
    );
    assert!(lines_after_first > 0, "there must be something on disk, or this test measures nothing");
    run_turn(&state, "vraag twee");
    let lines_after_second = count_lines(&root);
    assert_eq!(
        state.disk_items(),
        Some(lines_after_second),
        "after two turns: handle {:?} against disk {lines_after_second}",
        state.disk_items()
    );
    assert!(lines_after_second > lines_after_first, "the second turn must have left more lines behind");

    let (_, leads) = handle_without_persistence();
    assert_eq!(leads.disk_items(), None, "without a handle there is nothing to count");
}

fn handle_without_persistence() -> (Arc<ScriptedBackend>, Arc<AppState>) {
    let backend = Arc::new(ScriptedBackend::new(vec![]));
    let state = AppState::new(Arc::clone(&backend) as Arc<dyn Backend>, "systeem");
    (backend, Arc::new(state))
}

fn count_lines(root: &std::path::Path) -> usize {
    const FILES: [&str; 1] = ["items.jsonl"];
    let mut total = 0usize;
    let days = match std::fs::read_dir(root) {
        Ok(iter) => iter,
        Err(_) => return 0,
    };
    for bucket in days.flatten() {
        let bucket = bucket.path();
        if !bucket.is_dir() {
            continue;
        }
        let sessions = match std::fs::read_dir(&bucket) {
            Ok(iter) => iter,
            Err(_) => continue,
        };
        for session in sessions.flatten() {
            let dir = session.path();
            if !dir.is_dir() {
                continue;
            }
            for name in FILES {
                if let Ok(text) = std::fs::read_to_string(dir.join(name)) {
                    total += text.lines().filter(|line| !line.trim().is_empty()).count();
                }
            }
        }
    }
    total
}

#[test]
fn compaction_commits_summary_with_retained_context_and_keeps_the_display_trail() {
    use baudet_app::compaction::{CompactionOutcome, CompactionPlan};

    let root = scratch("compaction");
    let (_, state) = persistent(&root, vec![answer("tu_1", "old answer"), answer("tu_2", "recent answer")]);
    run_turn(&state, "old question");
    run_turn(&state, "recent question");
    let id = state.session_id();
    let backend = Arc::new(ScriptedBackend::new(vec![answer("summary", "retained facts")
        .into_iter()
        .fold(Script::new(), |script, event| script.event(event))
        .event(summary_terminal(Some("response.completed"), None))]));
    let state = AppState::new(backend.clone(), "system").on_session(&root, &id, "model", None).unwrap();
    state.set_request_choices(Some("chosen-model".into()), None, None);
    let before = state.rows();
    let plan = CompactionPlan { keep_recent: 2, max_chars: 4000, max_tokens: 1024 };
    assert_eq!(
        state.compact(&plan).unwrap(),
        CompactionOutcome::Compacted { summary: "retained facts".into(), folded: 2 }
    );
    let (request, _) = backend.last_request().unwrap();
    assert!(request.user_text.contains("old question"));
    assert!(!request.user_text.contains("recent question"));
    assert_eq!(request.model.as_deref(), Some("chosen-model"));
    assert_eq!(request.store, Some(false));
    assert_eq!(state.rows(), before);
    let reopened = state.build_session().unwrap();
    assert_eq!(reopened.summary.as_deref(), Some("retained facts"));
    assert_eq!(
        reopened.messages.iter().map(|msg| msg.content.as_str()).collect::<Vec<_>>(),
        ["recent question", "recent answer"]
    );
    assert_eq!(reopened.items, before);

    let backend = Arc::new(ScriptedBackend::new(vec![]));
    state.replace_backend(backend.clone());
    let _sent = state.send("Continue the request").unwrap();
    let (request, _) = backend.last_request().unwrap();
    assert!(request.system.contains("retained facts"));
    assert!(!request.system.contains(baudet_store::CONTEXT_LOSS_NOTE));
    assert!(request.previous_response_id.is_none());
}

fn summary_terminal(final_event: Option<&str>, reason: Option<&str>) -> ThreadEvent {
    ThreadEvent::TurnCompleted {
        thread_id: "th_1".into(),
        turn_id: "summary".into(),
        response_id: None,
        usage: None,
        final_event: final_event.map(str::to_owned),
        end_turn: None,
        message_phase: None,
        incomplete_reason: reason.map(str::to_owned),
    }
}

#[test]
fn given_two_batches_when_the_second_summary_is_refused_then_only_the_first_is_replaced_on_disk() {
    use baudet_app::compaction::{CompactionOutcome, CompactionPlan};

    let root = scratch("partial-compaction");
    let mut first = answer("first", "retained facts");
    first.push(summary_terminal(Some("response.completed"), None));
    let refused = vec![summary_terminal(Some("response.failed"), Some("model overloaded"))];
    let (_, state) = persistent(&root, vec![answer("tu_1", "second batch"), first, refused]);
    let question = "q".repeat(40);
    run_turn(&state, &question);
    let plan = CompactionPlan { keep_recent: 0, max_chars: 60, max_tokens: 512 };

    assert_eq!(
        state.compact(&plan).unwrap(),
        CompactionOutcome::PartiallyCompacted {
            summary: "retained facts".into(),
            folded: 1,
            remaining: 1,
            reason: "model overloaded".into(),
        }
    );
    let reopened = state.build_session().unwrap();
    assert_eq!(reopened.summary.as_deref(), Some("retained facts"));
    assert_eq!(reopened.messages.iter().map(|message| message.content.as_str()).collect::<Vec<_>>(), ["second batch"]);
    assert_eq!(reopened.items, state.rows());
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn manual_compact_preserves_history_when_a_summary_is_unusable() {
    use baudet_app::compaction::{CompactionOutcome, CompactionPlan};

    for (text, terminal, reason, expected) in [
        ("", Some("response.completed"), None, "the model returned no summary text"),
        ("partial", None, None, "missing successful completion event"),
        ("partial", Some("response.failed"), Some("model overloaded"), "model overloaded"),
    ] {
        let root = std::env::temp_dir().join(baudet_projects::new_session_id());
        let mut summary = answer("summary", text);
        summary.push(summary_terminal(terminal, reason));
        let (_, state) = persistent(&root, vec![answer("tu_1", "old answer"), summary]);
        run_turn(&state, "old question");
        let before = state.build_session().unwrap();
        let plan = CompactionPlan { keep_recent: 1, max_chars: 4000, max_tokens: 1024 };
        assert_eq!(state.compact(&plan).unwrap(), CompactionOutcome::SummaryRefused(expected.into()));
        let retained = state.build_session().unwrap();
        assert_eq!(retained.messages, before.messages);
        assert_eq!(retained.summary, before.summary);
        assert_eq!(retained.items, before.items);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn tool_turns_replay_long_history_or_stop_without_losing_the_request() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_projects::{FolderPermission, Permissions, Project};
    use baudet_settings::config::ContextStrategy;
    use baudet_tool::mcp::McpServers;
    use std::sync::atomic::AtomicBool;

    let root = scratch("tool-context");
    let (backend, state) =
        persistent(&root, vec![answer("tu_1", "Started"), answer("tu_2", "Reviewed\n[[BAUDET_DONE]]")]);
    let original = format!("Review the project and report findings.\n{}", "original context ".repeat(3_500));
    run_turn(&state, &original);
    let mut project = Project::new("p-1".into(), "Fixture", 0);
    project.folder_path = Some(root.to_string_lossy().into_owned());
    project.permissions = Permissions::encode([FolderPermission::Read]);
    let mut settings = baudet_settings::Settings {
        context_strategy: ContextStrategy::StopAtLimit,
        context_budget_tokens: 0,
        model: Some("unknown-fixture-model".into()),
        use_server_session: false,
        ..Default::default()
    };
    let submit = |text, settings: &baudet_settings::Settings| {
        state
            .run_tools(
                text,
                None,
                ToolTurn {
                    project: Some(&project),
                    settings,
                    servers: &mut McpServers::default(),
                    approval: Arc::new(|_| ApprovalDecision::Decline),
                    cancelled: Arc::new(AtomicBool::new(false)),
                },
            )
            .unwrap()
    };

    submit("Continue the review", &settings);
    let (request, _) = backend.last_request().unwrap();
    assert!(baudet_backend::protocol::wire_history(&request.history).iter().any(|msg| msg.content == original));
    assert!(!request.system.contains(baudet_store::CONTEXT_LOSS_NOTE));
    assert_eq!(backend.turns_started(), 2);

    settings.context_budget_tokens = 12_000;
    let stopped = submit("Check the last issue", &settings);
    assert!(baudet_core::error::looks_like_context_overflow(stopped.as_deref()));
    assert_eq!(backend.turns_started(), 2, "the oversized request never reaches the backend");
    assert_eq!(state.persist(), None);
    let messages = state.build_session().unwrap().messages;
    assert!(messages.iter().any(|msg| msg.content == original));
    assert_eq!(messages.last().unwrap().content, "Check the last issue");
}

#[test]
fn given_an_unfinished_model_reply_when_the_retry_stalls_then_status_reports_it_without_a_chat_error() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_projects::{FolderPermission, Permissions, Project};
    use baudet_tool::mcp::McpServers;

    let root = scratch("unfinished-tool-turn");
    let completed_reply = |turn, text| {
        let mut events = answer(turn, text);
        events.push(ThreadEvent::TurnCompleted {
            thread_id: "th_1".into(),
            turn_id: turn.into(),
            response_id: None,
            usage: None,
            final_event: Some("response.completed".into()),
            end_turn: Some(false),
            message_phase: None,
            incomplete_reason: None,
        });
        events
    };
    let (_, state) = persistent(
        &root,
        vec![
            completed_reply("tu_1", "Ik lees het bestand."),
            completed_reply("tu_2", "Ik ga het bestand zo lezen."),
            completed_reply("tu_3", "Ik zal het bestand openen."),
        ],
    );
    let mut project = Project::new("p-1".into(), "Fixture", 0);
    project.folder_path = Some(root.to_string_lossy().into_owned());
    project.permissions = Permissions::encode([FolderPermission::Read]);

    let status = state
        .run_tools(
            "Lees het bestand",
            None,
            ToolTurn {
                project: Some(&project),
                settings: &baudet_settings::Settings::default(),
                servers: &mut McpServers::default(),
                approval: Arc::new(|_| ApprovalDecision::Decline),
                cancelled: Arc::default(),
            },
        )
        .unwrap();

    assert_eq!(status.as_deref(), Some(baudet_agent::tool_loop::MISSING_COMPLETION));
    assert_eq!(mentions_exact(&state, "Ik lees het bestand."), 1);
    assert_eq!(mentions_exact(&state, "Ik ga het bestand zo lezen."), 0);
    assert!(!state.rows().iter().any(|item| matches!(item, Item::Error(_))));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn given_partial_automatic_compaction_when_the_request_fits_then_it_continues_with_the_retained_context() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_settings::config::ContextStrategy;
    use baudet_tool::mcp::McpServers;
    use std::sync::atomic::AtomicBool;

    let root = scratch("partial-auto-compaction");
    let retained = "b".repeat(8_000);
    let mut summary = answer("summary", "retained facts");
    summary.push(summary_terminal(Some("response.completed"), None));
    let refused = vec![summary_terminal(Some("response.failed"), Some("model overloaded"))];
    let mut response = answer("response", "Review complete");
    response.push(summary_terminal(Some("response.completed"), None));
    let (backend, state) = persistent(&root, vec![answer("old", &retained), summary, refused, response]);
    run_turn(&state, &"a".repeat(10_000));
    let settings = baudet_settings::Settings {
        context_strategy: ContextStrategy::AutoCompact,
        context_budget_tokens: 4_000,
        context_keep_recent_messages: 1,
        model: Some("unknown-fixture-model".into()),
        ..Default::default()
    };

    let result = state
        .run_auto_chat(
            "Continue the review",
            None,
            ToolTurn {
                project: None,
                settings: &settings,
                servers: &mut McpServers::default(),
                approval: Arc::new(|_| ApprovalDecision::Decline),
                cancelled: Arc::new(AtomicBool::new(false)),
            },
        )
        .unwrap();

    assert_eq!(result, None);
    assert_eq!(backend.turns_started(), 4);
    let (request, _) = backend.last_request().unwrap();
    assert!(request.system.contains("retained facts"));
    assert!(baudet_backend::protocol::wire_history(&request.history).iter().any(|message| message.content == retained));
    assert_eq!(state.persist(), None);
    let reopened = state.build_session().unwrap();
    assert_eq!(reopened.summary.as_deref(), Some("retained facts"));
    assert!(reopened.messages.iter().any(|message| message.content == retained));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn auto_compact_keeps_a_running_tool_turn_and_persists_the_checkpoint() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_projects::{FolderPermission, Permissions, Project};
    use baudet_settings::config::ContextStrategy;
    use baudet_tool::mcp::McpServers;
    use std::sync::atomic::AtomicBool;

    let completed = |id: &str, text: &str| {
        let mut events = answer(id, text);
        events.push(ThreadEvent::TurnCompleted {
            thread_id: "th_1".into(),
            turn_id: id.into(),
            response_id: None,
            usage: None,
            final_event: Some("response.completed".into()),
            end_turn: None,
            message_phase: None,
            incomplete_reason: None,
        });
        events
    };
    let root = scratch("automatic-compact");
    let (backend, state) = persistent(
        &root,
        vec![
            completed("tu_1", "Ready"),
            completed("tu_2", r#"{"tool":"read_file","arguments":{"file":"example.txt"}}"#),
            completed("tu_3", "Continue the review and report the findings from the file."),
            completed("tu_4", "Review complete\n[[BAUDET_DONE]]"),
        ],
    );
    run_turn(&state, &"previous research ".repeat(600));
    std::fs::write(root.join("example.txt"), "file observation ".repeat(600)).unwrap();
    let mut project = Project::new("p-1".into(), "Fixture", 0);
    project.folder_path = Some(root.to_string_lossy().into_owned());
    project.permissions = Permissions::encode([FolderPermission::Read]);
    let settings = baudet_settings::Settings {
        context_strategy: ContextStrategy::AutoCompact,
        context_budget_tokens: 6_000,
        context_keep_recent_messages: 1,
        model: Some("unknown-fixture-model".into()),
        ..Default::default()
    };
    assert_eq!(
        state
            .run_tools(
                "Review the file",
                None,
                ToolTurn {
                    project: Some(&project),
                    settings: &settings,
                    servers: &mut McpServers::default(),
                    approval: Arc::new(|_| ApprovalDecision::Decline),
                    cancelled: Arc::new(AtomicBool::new(false)),
                }
            )
            .unwrap(),
        None
    );

    assert_eq!(backend.turns_started(), 4);
    let (request, _) = backend.last_request().unwrap();
    assert!(request.system.contains("Continue the review and report the findings"));
    assert!(request.user_text.contains("file observation"));
    assert!(baudet_backend::protocol::wire_history(&request.history)
        .iter()
        .any(|msg| msg.content == "Review the file"));
    assert!(request.previous_response_id.is_none());
    let rows = state.rows();
    assert_eq!(rows.iter().filter(|item| matches!(item, Item::ToolCall(_))).count(), 1);
    assert_eq!(state.persist(), None);
    let reopened = state.build_session().unwrap();
    assert!(reopened.summary.unwrap().contains("Continue the review"));
    assert!(reopened.messages.iter().any(|msg| msg.content.contains("file observation")));
    assert!(reopened.messages.iter().any(|msg| msg.content == "Review the file"));
    assert_eq!(reopened.items, rows);
}

#[test]
fn auto_compact_retries_plain_chat_after_an_unknown_window_rejects_the_request() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_settings::config::ContextStrategy;
    use baudet_tool::mcp::McpServers;
    use std::sync::atomic::AtomicBool;

    let terminal = |turn_id: &str, failure: Option<&str>| ThreadEvent::TurnCompleted {
        thread_id: "th_1".into(),
        turn_id: turn_id.into(),
        response_id: None,
        usage: None,
        final_event: Some(if failure.is_some() { "response.failed" } else { "response.completed" }.into()),
        end_turn: None,
        message_phase: None,
        incomplete_reason: failure.map(str::to_owned),
    };
    let root = scratch("auto-compact-server-limit");
    let mut summary = answer("tu_3", "The user is reviewing the project.");
    summary.push(terminal("tu_3", None));
    let mut resumed = answer("tu_4", "Continuing the review.");
    resumed.push(terminal("tu_4", None));
    let (backend, state) = persistent(
        &root,
        vec![answer("tu_1", "Ready"), vec![terminal("tu_2", Some("context_length_exceeded"))], summary, resumed],
    );
    run_turn(&state, "Start a project review.");
    let settings = baudet_settings::Settings {
        context_strategy: ContextStrategy::AutoCompact,
        model: Some("unknown-fixture-model".into()),
        ..Default::default()
    };
    let result = state
        .run_auto_chat(
            "Continue",
            None,
            ToolTurn {
                project: None,
                settings: &settings,
                servers: &mut McpServers::default(),
                approval: Arc::new(|_| ApprovalDecision::Decline),
                cancelled: Arc::new(AtomicBool::new(false)),
            },
        )
        .unwrap();
    let (request, _) = backend.last_request().unwrap();
    assert_eq!(backend.turns_started(), 4);
    assert_eq!(request.user_text, "Continue");
    assert!(request.system.contains("The user is reviewing the project."));
    assert!(request.tools.is_none());
    assert_eq!(result, None);
    assert_eq!(state.persist(), None);
    let reopened = state.build_session().unwrap();
    assert_eq!(reopened.messages.iter().filter(|msg| msg.content == "Continue").count(), 1);
}

#[test]
fn stopping_during_auto_compaction_cancels_the_summary_and_keeps_history() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_backend::{BackendError, SendRequest, TurnHandle};
    use baudet_settings::config::ContextStrategy;
    use baudet_tool::mcp::McpServers;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct StalledSummary {
        started: std::sync::mpsc::Sender<()>,
        cancelled: Arc<AtomicBool>,
    }
    impl Backend for StalledSummary {
        fn send(&self, request: SendRequest) -> Result<TurnHandle, BackendError> {
            assert_eq!(request.system, baudet_app::compaction::SUMMARY_PROMPT);
            let (tx, rx) = mpsc::unbounded_channel();
            self.started.send(()).unwrap();
            let cancelled = self.cancelled.clone();
            Ok(TurnHandle::new(
                "summary",
                rx,
                |_| {},
                move || {
                    let _keep_open = &tx;
                    cancelled.store(true, Ordering::Relaxed);
                },
            ))
        }
    }

    let root = scratch("auto-compact-stop");
    let (_, state) = persistent(&root, vec![answer("tu_1", "Ready")]);
    let original = "previous context ".repeat(850);
    run_turn(&state, &original);
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let handle_cancelled = Arc::new(AtomicBool::new(false));
    state.replace_backend(Arc::new(StalledSummary { started: started_tx, cancelled: handle_cancelled.clone() }));
    let settings = baudet_settings::Settings {
        context_strategy: ContextStrategy::AutoCompact,
        context_budget_tokens: 3_000,
        model: Some("unknown-fixture-model".into()),
        ..Default::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let thread_stop = stop.clone();
        let settings = &settings;
        let state = &state;
        let runner = scope.spawn(move || {
            state.run_auto_chat(
                "Continue the review",
                None,
                ToolTurn {
                    project: None,
                    settings,
                    servers: &mut McpServers::default(),
                    approval: Arc::new(|_| ApprovalDecision::Decline),
                    cancelled: thread_stop,
                },
            )
        });
        let started = started_rx.recv_timeout(std::time::Duration::from_secs(3));
        let showed_progress = state.is_auto_compacting();
        stop.store(true, Ordering::Relaxed);
        assert_eq!(runner.join().unwrap().unwrap().as_deref(), Some("cancelled"));
        assert!(started.is_ok() && showed_progress);
    });
    assert!(handle_cancelled.load(Ordering::Relaxed));
    assert!(!state.is_auto_compacting());
    assert_eq!(state.persist(), None);
    let reopened = state.build_session().unwrap();
    assert!(reopened.summary.is_none());
    assert!(reopened.messages.iter().any(|msg| msg.content == original));
    assert_eq!(reopened.messages.last().unwrap().content, "Continue the review");
}

#[test]
fn plain_read_edit_and_command_calls_use_the_existing_tool_checks() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_projects::{FolderPermission, Permissions, Project};
    use baudet_tool::mcp::McpServers;
    use std::sync::atomic::{AtomicBool, Ordering};

    let root = scratch("tool-turn");
    let read = r#"{"tool":"read_file","arguments":{"file":"example.txt"}}"#;
    let edit = r#"{"tool":"edit_file","arguments":{"file":"example.txt","edits":[{"old_text":"known observation","new_text":"updated"}]}}"#;
    let invalid_command = r#"{"tool":"run_command","arguments":{"timeout_seconds":1}}"#;
    let completed = |turn: &str, text: &str| {
        let mut events = answer(turn, text);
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
    };
    let (backend, state) = persistent(
        &root,
        vec![
            completed("tu_1", read),
            completed("tu_2", edit),
            completed("tu_3", invalid_command),
            completed("tu_4", "Read it.\n[[BAUDET_DONE]]"),
        ],
    );
    std::fs::write(root.join("example.txt"), "known observation").unwrap();
    let mut project = Project::new("p-1".into(), "Fixture", 0);
    project.folder_path = Some(root.to_string_lossy().into_owned());
    project.permissions =
        Permissions::encode([FolderPermission::Read, FolderPermission::Write, FolderPermission::Execute]);
    let settings = baudet_settings::Settings::default();
    let approved = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&approved);
    state
        .run_tools(
            "Read and update the file",
            None,
            ToolTurn {
                project: Some(&project),
                settings: &settings,
                servers: &mut McpServers::default(),
                approval: Arc::new(move |request| match request {
                    ApprovalRequest::ApplyPatch { .. } => {
                        seen.store(true, Ordering::Relaxed);
                        ApprovalDecision::Accept
                    }
                    _ => ApprovalDecision::Decline,
                }),
                cancelled: Arc::new(AtomicBool::new(false)),
            },
        )
        .unwrap();
    let (request, _) = backend.last_request().unwrap();
    let tools: serde_json::Value = serde_json::from_str(&request.tools.unwrap()).unwrap();
    let git = tools.as_array().unwrap().iter().find(|tool| tool["name"] == "git").unwrap();
    let verbs = git["parameters"]["properties"]["command"]["enum"].as_array().unwrap();
    assert!(verbs.contains(&serde_json::json!("commit")));
    assert!(approved.load(Ordering::Relaxed));
    assert_eq!(std::fs::read_to_string(root.join("example.txt")).unwrap(), "updated");
    assert!(state.rows().iter().any(|item| matches!(item, Item::CommandExecution(command)
        if command.status == ItemStatus::Failed && command.output.contains("needs a command argument"))));
    assert_eq!(state.live_turns(), 0);
    assert!(state
        .rows()
        .iter()
        .any(|item| matches!(item, Item::ToolCall(call) if call.output.contains("known observation"))));
    assert_eq!(mentions_exact(&state, "Read it."), 1);
    assert_eq!(state.persist(), None);
    let reopened = state.build_session().unwrap();
    assert_eq!(reopened.messages.last().unwrap().content, "Read it.");
    assert!(reopened.messages.iter().any(|msg| msg.content.contains("known observation")));
}

#[test]
fn given_a_read_and_edit_in_one_batch_when_a_new_instruction_scope_is_found_then_only_a_later_edit_writes() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_projects::{FolderPermission, Permissions, Project};
    use baudet_tool::mcp::McpServers;
    use std::sync::atomic::AtomicBool;

    let root = scratch("nested-instructions");
    let folder = root.join("nested");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("AGENTS.md"), "fallback instruction").unwrap();
    std::fs::write(folder.join("AGENTS.override.md"), "use approved replacement").unwrap();
    let file = folder.join("example.txt");
    std::fs::write(&file, "original").unwrap();
    let edit = r#"{"tool":"edit_file","arguments":{"file":"nested/example.txt","edits":[{"old_text":"original","new_text":"updated"}]}}"#;
    let read = r#"{"tool":"read_file","arguments":{"file":"nested/example.txt"}}"#;
    let tag = baudet_agent::turn_source::FENCE_TAG;
    let batch = format!("```{tag}\n[{read},{edit}]\n```");
    let fixture = format!("```{tag}\n{edit}\n```");
    let completed = |turn: &str, text: &str| {
        let mut events = answer(turn, text);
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
    };
    let (_, state) = persistent(
        &root,
        vec![completed("tu_1", &batch), completed("tu_2", &fixture), completed("tu_3", "Updated.\n[[BAUDET_DONE]]")],
    );
    let mut project = Project::new("p-1".into(), "Fixture", 0);
    project.folder_path = Some(root.to_string_lossy().into_owned());
    project.permissions = Permissions::encode([FolderPermission::Read, FolderPermission::Write]);
    project.agent_instructions = true;
    state
        .run_tools(
            "Read and edit",
            None,
            ToolTurn {
                project: Some(&project),
                settings: &baudet_settings::Settings {
                    tool_mode: baudet_settings::config::ToolMode::Auto,
                    ..Default::default()
                },
                servers: &mut McpServers::default(),
                approval: Arc::new(|_| ApprovalDecision::Decline),
                cancelled: Arc::new(AtomicBool::new(false)),
            },
        )
        .unwrap();

    let rows = state.rows();
    assert!(rows.iter().any(|item| matches!(item, Item::ToolCall(call)
        if call.output.contains("use approved replacement") && !call.output.contains("fallback instruction"))));
    assert!(rows.iter().any(|item| matches!(item, Item::FileChange(change)
        if change.status == ItemStatus::Failed)));
    assert_eq!(std::fs::read_to_string(file).unwrap(), "updated");
}

#[test]
fn plain_git_calls_reach_approval_before_staging_and_committing() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_projects::{FolderPermission, Permissions, Project};
    use baudet_tool::mcp::McpServers;
    use std::process::Command;
    use std::sync::{atomic::AtomicBool, Mutex};

    let root = scratch("plain-git");
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let result = Command::new("git").args(args).current_dir(&repo).output().unwrap();
        assert!(result.status.success(), "{args:?}: {}", String::from_utf8_lossy(&result.stderr));
        String::from_utf8(result.stdout).unwrap()
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Baudet Test"]);
    git(&["config", "user.email", "baudet@example.invalid"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("README.md"), "Baseline\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-qm", "Baseline"]);
    std::fs::write(repo.join("README.md"), "Updated README\n").unwrap();

    let add = concat!(
        "Ik ga de README.md toevoegen aan de staging area met de interne git tool.\n\n",
        r#"{"tool": "git", "arguments": {"command": "add", "args": ["README.md"]}}"#
    );
    let commit = concat!(
        "Ik ga de wijzigingen committen met de interne git tool.\n\n",
        r#"{"tool": "git", "arguments": {"command": "commit", "message": "docs: update README.md"}}"#
    );
    let scripts = [
        add,
        "Git result\n[[BAUDET_DONE]]",
        add,
        "Git result\n[[BAUDET_DONE]]",
        commit,
        "Git result\n[[BAUDET_DONE]]",
        commit,
        "Git result\n[[BAUDET_DONE]]",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, text)| {
        let id = format!("tu_{index}");
        let mut events = answer(&id, text);
        events.push(ThreadEvent::TurnCompleted {
            thread_id: "th_1".into(),
            turn_id: id,
            response_id: None,
            usage: None,
            final_event: Some("response.completed".into()),
            end_turn: None,
            message_phase: None,
            incomplete_reason: None,
        });
        events
    })
    .collect();
    let (_, state) = persistent(&root, scripts);
    let mut project = Project::new("p-1".into(), "Fixture", 0);
    project.folder_path = Some(repo.to_string_lossy().into_owned());
    project.permissions = Permissions::encode([FolderPermission::Read, FolderPermission::Write]);
    let settings = baudet_settings::Settings::default();

    for (prompt, verb, decision, staged, head) in [
        ("Stage README", "add", ApprovalDecision::Decline, "", "Baseline"),
        ("Stage README", "add", ApprovalDecision::Accept, "README.md\n", "Baseline"),
        ("Commit README", "commit", ApprovalDecision::Decline, "README.md\n", "Baseline"),
        ("Commit README", "commit", ApprovalDecision::Accept, "", "docs: update README.md"),
    ] {
        let approvals = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&approvals);
        state
            .run_tools(
                prompt,
                None,
                ToolTurn {
                    project: Some(&project),
                    settings: &settings,
                    servers: &mut McpServers::default(),
                    approval: Arc::new(move |request| {
                        seen.lock().unwrap().push(request);
                        decision
                    }),
                    cancelled: Arc::new(AtomicBool::new(false)),
                },
            )
            .unwrap();
        assert!(matches!(&approvals.lock().unwrap()[..], [ApprovalRequest::RunCommand {
            command, cwd: Some(cwd), always_key: Some(_), ..
        }] if command.starts_with(&format!("git {verb} ")) && cwd == &repo.to_string_lossy()));
        assert_eq!(git(&["diff", "--cached", "--name-only"]), staged);
        assert_eq!(git(&["log", "-1", "--format=%s"]).trim(), head);
    }
    assert_eq!(git(&["show", "HEAD:README.md"]), "Updated README\n");
}

#[test]
fn mcp_echo_fixture() {
    use serde_json::{json, Value};
    use std::io::{BufRead, Write};

    if std::env::var_os("BAUDET_MCP_ECHO_FIXTURE").is_none() {
        return;
    }
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let request: Value = serde_json::from_str(&line).unwrap();
        let Some(id) = request.get("id") else { continue };
        let result = match request["method"].as_str().unwrap() {
            "initialize" => json!({"protocolVersion":"2024-11-05","capabilities":{"tools":{}}}),
            "tools/list" => json!({"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}),
            "tools/call" => json!({"content":[{"type":"text","text":"fixture observation"}]}),
            method => panic!("unexpected MCP method: {method}"),
        };
        writeln!(stdout, "{}", json!({"jsonrpc":"2.0","id":id,"result":result})).unwrap();
        stdout.flush().unwrap();
    }
}

#[test]
fn mcp_is_advertised_and_approved_without_project_write_access() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_projects::{FolderPermission, Permissions, Project};
    use baudet_settings::{config::ToolMode, Settings};
    use baudet_tool::mcp::McpServers;
    use std::sync::atomic::{AtomicBool, Ordering};

    let root = scratch("mcp-tool-turn");
    let mut project = Project::new("read-only".into(), "Fixture", 0);
    project.folder_path = Some(root.to_string_lossy().into_owned());
    project.permissions = Permissions::encode([FolderPermission::Read]);
    let mut settings = Settings::default();
    settings.mcp_servers.push(baudet_core::mcp::McpServerConfig {
        id: "fixture".into(),
        command: std::env::current_exe().unwrap().to_str().unwrap().into(),
        args: vec!["--exact".into(), "mcp_echo_fixture".into(), "--nocapture".into()],
        env: [("BAUDET_MCP_ECHO_FIXTURE".into(), "1".into())].into_iter().collect(),
        enabled: true,
        timeout_seconds: Some(5),
    });
    let call = r#"{"tool":"mcp__fixture__echo","arguments":{}}"#;
    let completed = |turn_id: &str, text: &str| {
        let mut events = answer(turn_id, text);
        events.push(ThreadEvent::TurnCompleted {
            thread_id: "th_1".into(),
            turn_id: turn_id.into(),
            response_id: None,
            usage: None,
            final_event: Some("response.completed".into()),
            end_turn: None,
            message_phase: None,
            incomplete_reason: None,
        });
        events
    };
    for (name, project) in [("read-only", Some(&project)), ("unassigned", None)] {
        let (backend, state) =
            persistent(&root.join(name), vec![completed("tu_1", call), completed("tu_2", "Done.\n[[BAUDET_DONE]]")]);
        let approved = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&approved);
        assert!(AppState::tools_active(&settings, project));
        state
            .run_tools(
                "Call echo",
                None,
                ToolTurn {
                    project,
                    settings: &settings,
                    servers: &mut McpServers::default(),
                    approval: Arc::new(move |request| match request {
                        ApprovalRequest::McpTool { server_id, tool, .. }
                            if server_id == "fixture" && tool == "echo" =>
                        {
                            seen.store(true, Ordering::Relaxed);
                            ApprovalDecision::Accept
                        }
                        _ => ApprovalDecision::Decline,
                    }),
                    cancelled: Arc::new(AtomicBool::new(false)),
                },
            )
            .unwrap();
        assert!(approved.load(Ordering::Relaxed));
        assert!(state
            .rows()
            .iter()
            .any(|item| matches!(item, Item::ToolCall(call) if call.output.contains("fixture observation"))));
        let (request, _) = backend.last_request().unwrap();
        let tools: serde_json::Value = serde_json::from_str(&request.tools.unwrap()).unwrap();
        let names: Vec<_> = tools.as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
        if project.is_some() {
            assert_eq!(names, ["read_file", "git", "mcp__fixture__echo"]);
            let verbs = tools[1]["parameters"]["properties"]["command"]["enum"].as_array().unwrap();
            assert!(verbs.contains(&serde_json::json!("status")));
            assert!(!verbs.contains(&serde_json::json!("commit")));
        } else {
            assert_eq!(names, ["mcp__fixture__echo"]);
        }
    }
    settings.tool_mode = ToolMode::Off;
    assert!(!AppState::tools_active(&settings, Some(&project)));
    assert!(!AppState::tools_active(&settings, None));
}

#[test]
fn given_an_mcp_server_that_fails_to_start_when_tool_turns_run_then_the_error_names_the_server_once() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_settings::Settings;
    use baudet_tool::mcp::McpServers;
    use std::sync::atomic::AtomicBool;

    let root = scratch("mcp-startup-error");
    let completed = || {
        vec![ThreadEvent::TurnCompleted {
            thread_id: "th_1".into(),
            turn_id: "tu_1".into(),
            response_id: None,
            usage: None,
            final_event: Some("response.completed".into()),
            end_turn: None,
            message_phase: None,
            incomplete_reason: None,
        }]
    };
    let (_, state) = persistent(&root, vec![completed(), completed(), completed()]);
    let mut servers = McpServers::default();
    let mut settings = Settings::default();
    settings.mcp_servers.push(baudet_core::mcp::McpServerConfig {
        id: "broken".into(),
        command: "/nonexistent/baudet-mcp-fixture".into(),
        args: vec![],
        env: Default::default(),
        enabled: true,
        timeout_seconds: Some(1),
    });
    let mut run = |settings: &Settings| {
        state
            .run_tools(
                "Hello",
                None,
                ToolTurn {
                    project: None,
                    settings,
                    servers: &mut servers,
                    approval: Arc::new(|_| ApprovalDecision::Decline),
                    cancelled: Arc::new(AtomicBool::new(false)),
                },
            )
            .unwrap();
    };
    let startup_errors = || {
        state
            .rows()
            .iter()
            .filter_map(|item| match item {
                Item::Error(error) if error.message.contains("MCP server `broken`") => Some(error.message.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };

    run(&settings);
    let errors = startup_errors();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("broken"), "missing server id: {}", errors[0]);
    run(&settings);
    assert_eq!(startup_errors().len(), 1, "a repeated failure does not add another error row");

    settings.mcp_servers = vec![baudet_core::mcp::McpServerConfig {
        id: "working".into(),
        command: std::env::current_exe().unwrap().to_str().unwrap().into(),
        args: vec!["--exact".into(), "mcp_echo_fixture".into(), "--nocapture".into()],
        env: [("BAUDET_MCP_ECHO_FIXTURE".into(), "1".into())].into_iter().collect(),
        enabled: true,
        timeout_seconds: Some(5),
    }];
    run(&settings);
    assert!(servers.startup_errors().is_empty(), "a server that starts has no current startup error");
    assert_eq!(startup_errors().len(), 1, "recovery does not add an error row");
}

#[test]
fn given_two_native_tool_calls_when_responses_continues_then_the_verification_tool_runs_in_the_same_turn() {
    use baudet_app::session::tool_turn::ToolTurn;
    use baudet_backend::transport::{Credential, Endpoint, ResponsesBackend};
    use baudet_projects::{FolderPermission, Permissions, Project};
    use baudet_provider::Protocol;
    use baudet_tool::mcp::McpServers;
    use serde_json::{json, Value};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    for chained in [false, true] {
        let root = scratch(if chained { "native-chained" } else { "native-replay" });
        std::fs::create_dir_all(&root).unwrap();
        for (file, content) in [
            ("docs.txt", "docs fixture"),
            ("values.txt", "values fixture"),
            ("verification.txt", "verification fixture"),
        ] {
            std::fs::write(root.join(file), content).unwrap();
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let function = |id: &str, file: &str| {
                json!({
                    "type": "function_call", "call_id": id, "name": "read_file",
                    "arguments": json!({"file": file}).to_string()
                })
            };
            let replies = [
                json!([function("call_docs", "docs.txt"), function("call_values", "values.txt")]),
                json!([function("call_verify", "verification.txt")]),
                json!([{"type":"message", "role":"assistant", "phase":"final_answer",
                    "content":[{"type":"output_text","text":"Verificatie afgerond."}]}]),
            ];
            let mut requests = Vec::new();
            for (index, output) in replies.into_iter().enumerate() {
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("expected HTTP request {}: {error}", index + 1),
                    }
                };
                socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut request = BufReader::new(&mut socket);
                let mut line = String::new();
                request.read_line(&mut line).unwrap();
                assert!(line.starts_with("POST /responses "));
                let mut content_length = None;
                loop {
                    line.clear();
                    assert_ne!(request.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_length = Some(value.trim().parse::<usize>().unwrap());
                    }
                }
                let mut body = vec![0; content_length.unwrap()];
                request.read_exact(&mut body).unwrap();
                requests.push(serde_json::from_slice::<Value>(&body).unwrap());

                let response = json!({
                    "type": "response.completed",
                    "response": {"id": format!("resp_{}", index + 1), "output": output}
                });
                let sse = format!("data: {response}\n\n");
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{sse}", sse.len()).unwrap();
            }
            requests
        });

        let endpoint = Endpoint {
            base_url,
            credential: Credential::none(),
            protocol: Protocol::Responses,
            model: "fixture".into(),
            store: chained,
            thinking_template: false,
        };
        let state = AppState::new(Arc::new(ResponsesBackend::new(endpoint, None).unwrap()), "");
        if chained {
            state.apply(&ThreadEvent::TurnCompleted {
                thread_id: "th_1".into(),
                turn_id: "seed".into(),
                response_id: Some("resp_seed".into()),
                usage: None,
                final_event: Some("response.completed".into()),
                end_turn: None,
                message_phase: None,
                incomplete_reason: None,
            });
        }
        let mut project = Project::new("fixture".into(), "Fixture", 0);
        project.folder_path = Some(root.to_string_lossy().into_owned());
        project.permissions = Permissions::encode([FolderPermission::Read]);
        let settings = baudet_settings::Settings {
            context_strategy: baudet_settings::config::ContextStrategy::StopAtLimit,
            use_server_session: chained,
            use_responses_api: true,
            store_responses: chained,
            ..Default::default()
        };
        let status = state
            .run_tools(
                "Lees de bestanden en voer de verificatie uit.",
                None,
                ToolTurn {
                    project: Some(&project),
                    settings: &settings,
                    servers: &mut McpServers::default(),
                    approval: Arc::new(|_| panic!("read-only tools do not need approval")),
                    cancelled: Arc::default(),
                },
            )
            .unwrap();
        let requests = server.join().unwrap();
        assert_eq!(status, None);
        assert_eq!(mentions_exact(&state, "Verificatie afgerond."), 1);
        let wire_ids = |request: &Value, kind: &str| -> Vec<String> {
            request["input"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["type"] == kind)
                .map(|item| item["call_id"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(wire_ids(&requests[1], "function_call_output"), ["call_docs", "call_values"]);
        let input = requests[1]["input"].as_array().unwrap();
        for (id, expected) in [("call_docs", "docs fixture"), ("call_values", "values fixture")] {
            assert!(input.iter().any(|item| item["type"] == "function_call_output"
                && item["call_id"] == id
                && item["output"].as_str().unwrap().contains(expected)));
        }
        assert!(input.iter().all(|item| !item["content"].as_str().unwrap_or_default().contains("Tool observation")));
        assert!(requests[2]["input"].as_array().unwrap().iter().any(|item| item["type"] == "function_call_output"
            && item["call_id"] == "call_verify"
            && item["output"].as_str().unwrap().contains("verification fixture")));
        if chained {
            assert_eq!(requests[1]["previous_response_id"], "resp_1");
            assert_eq!(requests[2]["previous_response_id"], "resp_2");
            assert!(wire_ids(&requests[1], "function_call").is_empty());
            assert_eq!(wire_ids(&requests[2], "function_call_output"), ["call_verify"]);
        } else {
            assert!(requests[1].get("previous_response_id").is_none());
            assert_eq!(wire_ids(&requests[1], "function_call"), ["call_docs", "call_values"]);
            assert_eq!(wire_ids(&requests[2], "function_call"), ["call_docs", "call_values", "call_verify"]);
            let tool_items = requests[2]["input"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|item| Some((item["type"].as_str()?, item["call_id"].as_str()?)))
                .collect::<Vec<_>>();
            assert_eq!(
                tool_items,
                [
                    ("function_call", "call_docs"),
                    ("function_call", "call_values"),
                    ("function_call_output", "call_docs"),
                    ("function_call_output", "call_values"),
                    ("function_call", "call_verify"),
                    ("function_call_output", "call_verify"),
                ]
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
