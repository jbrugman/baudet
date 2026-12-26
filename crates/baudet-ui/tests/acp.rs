use baudet_settings::{Settings, SettingsFile};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(10);

struct Client {
    child: Child,
    input: ChildStdin,
    output: Receiver<Value>,
    root: PathBuf,
}

impl Client {
    fn start(endpoint: String) -> Self {
        Self::with_settings(endpoint, |_| {})
    }

    fn with_settings(endpoint: String, configure: impl FnOnce(&mut Settings)) -> Self {
        let root = std::env::temp_dir().join(baudet_projects::new_session_id());
        let mut settings = Settings {
            base_url: endpoint,
            protocol: Some("chat_completions".into()),
            model: Some("fixture-model".into()),
            tool_mode: baudet_settings::config::ToolMode::Auto,
            ..Default::default()
        };
        configure(&mut settings);
        SettingsFile::at(root.join("settings.json")).write(&settings).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_baudet-ui"))
            .arg("--acp")
            .arg("--home")
            .arg(&root)
            .env("BAUDET_HOME", root.join("unused"))
            .env_remove(baudet_settings::DEFAULT_KEY_ENV_VAR)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, output) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let message = serde_json::from_str(&line.unwrap()).expect("stdout must contain only ACP messages");
                if sender.send(message).is_err() {
                    break;
                }
            }
        });
        Self { child, input, output, root }
    }

    fn send(&mut self, message: Value) {
        writeln!(self.input, "{message}").unwrap();
    }

    fn receive(&self) -> Value {
        loop {
            let response = self.output.recv_timeout(TIMEOUT).expect("Baudet must answer over stdio");
            if response["params"]["update"]["sessionUpdate"] != "available_commands_update" {
                return response;
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn serve_models(listener: &TcpListener) {
    let (mut socket, _) = listener.accept().unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.starts_with("GET /v1/models "));
    while line != "\r\n" {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
    }
    let body = r#"{"data":[{"id":"fixture-model"},{"id":"alternate-model"}]}"#;
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn accept_request(listener: &TcpListener) -> (TcpStream, Value) {
    let (mut socket, _) = listener.accept().unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut length: usize = 0;
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0, "HTTP headers must end before EOF");
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let request = serde_json::from_slice(&body).unwrap();
    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n").unwrap();
    (socket, request)
}

fn response_chunk(socket: &mut TcpStream, text: &str) {
    let data = json!({"object": "chat.completion.chunk", "choices": [{"index": 0, "delta": {"content": text}}]});
    write!(socket, "data: {data}\n\n").unwrap();
}

#[test]
fn given_an_acp_chat_when_prompts_are_sent_and_stopped_then_text_streams_and_the_active_turn_is_cancelled() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::start(format!("http://{}", listener.local_addr().unwrap()));
    let provider = std::thread::spawn(move || {
        serve_models(&listener);
        let (mut socket, request) = accept_request(&listener);
        assert_eq!(request["model"], "alternate-model");
        assert!(request["messages"].to_string().contains("file:///example.rs"));
        reasoning_chunk(&mut socket);
        response_chunk(&mut socket, "Hello");
        socket.write_all(b"data: [DONE]\n\n").unwrap();
        drop(socket);

        let (mut socket, request) = accept_request(&listener);
        assert!(request["messages"].to_string().contains("Hello"), "the follow-up includes the earlier reply");
        response_chunk(&mut socket, "Working");
        assert_eq!(socket.read(&mut [0]).unwrap(), 0, "Stop must close the still-open HTTP stream");
    });

    client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    let initialized = client.receive();
    assert_eq!(initialized["result"]["protocolVersion"], 1);
    assert_eq!(initialized["result"]["agentInfo"]["name"], "baudet");
    client.send(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":client.root,"mcpServers":[]}}));
    let created = client.receive();
    let session_id = created["result"]["sessionId"].as_str().expect("a session ID");
    assert_eq!(created["result"]["configOptions"][0]["currentValue"], "fixture-model");
    client.send(json!({"jsonrpc":"2.0","id":9,"method":"session/set_config_option","params":{
        "sessionId":session_id,"configId":"model","value":"alternate-model"
    }}));
    assert_eq!(client.receive()["result"]["configOptions"][0]["currentValue"], "alternate-model");

    client.send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{
        "sessionId":session_id,"prompt":[{"type":"text","text":"Hello?"},
        {"type":"resource_link","name":"example.rs","uri":"file:///example.rs"}]
    }}));
    let thought = client.receive();
    assert_eq!(thought["params"]["update"]["sessionUpdate"], "agent_thought_chunk");
    assert_eq!(thought["params"]["update"]["content"]["text"], "A visible thought");
    let update = client.receive();
    assert_eq!(update["method"], "session/update");
    assert_eq!(update["params"]["sessionId"], session_id);
    assert_eq!(update["params"]["update"]["sessionUpdate"], "agent_message_chunk");
    assert_eq!(update["params"]["update"]["content"]["text"], "Hello");
    assert_eq!(client.receive(), json!({"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}));

    client.send(json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{
        "sessionId":session_id,"prompt":[{"type":"text","text":"Continue"}]
    }}));
    assert_eq!(client.receive()["params"]["update"]["content"]["text"], "Working");
    client.send(json!({"jsonrpc":"2.0","id":10,"method":"session/set_config_option","params":{
        "sessionId":session_id,"configId":"model","value":"fixture-model"
    }}));
    let busy = client.receive();
    assert_eq!(busy["id"], 10);
    assert_eq!(busy["error"]["code"], -32602);
    client.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session_id}}));
    assert_eq!(client.receive(), json!({"jsonrpc":"2.0","id":4,"result":{"stopReason":"cancelled"}}));

    provider.join().unwrap();
}

#[test]
fn given_a_linked_project_when_the_ide_accepts_an_edit_then_only_the_previewed_file_is_updated() {
    check_file_turn(Some("accept"));
}

#[test]
fn given_a_linked_project_when_the_ide_rejects_an_edit_then_the_file_is_unchanged() {
    check_file_turn(Some("decline"));
}

#[test]
fn given_an_edit_awaiting_approval_when_the_ide_stops_then_the_turn_is_cancelled_and_the_file_is_unchanged() {
    check_file_turn(None);
}

fn check_file_turn(decision: Option<&str>) {
    use baudet_projects::{Catalog, FolderPermission, Permissions};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::start(format!("http://{}", listener.local_addr().unwrap()));
    let workspace = client.root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let file = workspace.join("note.txt");
    std::fs::write(&file, "before\n").unwrap();
    std::fs::write(client.root.join("outside.txt"), "not-in-project\n").unwrap();
    let catalog = Catalog::open(&client.root).unwrap();
    let project = catalog.create_project("Fixture").unwrap();
    catalog
        .set_folder(
            &project.id,
            workspace.to_str(),
            Permissions::encode([FolderPermission::Read, FolderPermission::Write, FolderPermission::Execute]),
        )
        .unwrap();
    if baudet_projects::Project::supports_codex_mode() {
        catalog.set_codex_mode(&project.id, true).unwrap();
    }
    let accepted = decision == Some("accept");
    let finishes = decision.is_some();
    let provider = std::thread::spawn(move || {
        serve_models(&listener);
        let (mut socket, request) = accept_request(&listener);
        let body = request["messages"].to_string();
        assert!(body.contains("project_files") && body.contains("read_file") && body.contains("edit_file"));
        assert!(body.contains("run_command"));
        let reads = json!([
            {"tool":"project_files","arguments":{}},
            {"tool":"project_files","arguments":{"query":"before"}},
            {"tool":"read_file","arguments":{"file":"note.txt"}},
            {"tool":"read_file","arguments":{"file":"../outside.txt"}}
        ]);
        reasoning_chunk(&mut socket);
        finish_chat(&mut socket, &format!("```{}\n{reads}\n```", baudet_agent::turn_source::FENCE_TAG));
        drop(socket);

        let (mut socket, request) = accept_request(&listener);
        let body = request["messages"].to_string();
        assert!(body.contains("note.txt:1") && body.contains("before") && !body.contains("not-in-project"));
        finish_chat(
            &mut socket,
            r#"{"tool":"edit_file","arguments":{"file":"note.txt","edits":[{"old_text":"before","new_text":"after"}]}}"#,
        );
        drop(socket);
        if finishes {
            let (mut socket, _) = accept_request(&listener);
            let final_text = if accepted { "Updated." } else { "The edit was declined." };
            finish_chat(&mut socket, final_text);
        }
    });
    client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    assert_eq!(client.receive()["result"]["protocolVersion"], 1);
    client.send(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":workspace,"mcpServers":[]}}));
    let created = client.receive();
    let id = created["result"]["sessionId"].as_str().unwrap();
    client.send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{
        "sessionId":id,"prompt":[{"type":"text","text":"Find the note in this project and update it"}]
    }}));
    let mut trace = Vec::new();
    let permission = loop {
        let message = client.receive();
        trace.push(message.clone());
        assert_ne!(message["id"], 3, "turn ended before approval: {trace:?}");
        if message["method"] == "session/request_permission" {
            break message;
        }
    };
    assert!(permission["params"]["toolCall"]["content"].to_string().contains("+after"));
    assert!(trace.iter().any(|message| {
        let update = &message["params"]["update"];
        update["sessionUpdate"] == "agent_thought_chunk" && update["content"]["text"] == "A visible thought"
    }));
    for (name, title) in
        [("project_files", "Explore project files"), ("read_file", "Read note.txt"), ("edit_file", "Edit note.txt")]
    {
        assert!(trace.iter().any(|message| {
            let update = &message["params"]["update"];
            update["sessionUpdate"] == "tool_call" && update["name"] == name && update["title"] == title
        }));
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "before\n");
    if let Some(decision) = decision {
        client.send(json!({"jsonrpc":"2.0","id":permission["id"],"result":{
            "outcome":{"outcome":"selected","optionId":decision}
        }}));
    } else {
        client.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":id}}));
    }
    let completed = loop {
        let message = client.receive();
        if message["id"] == 3 {
            break message;
        }
    };
    assert_eq!(
        completed["result"]["stopReason"],
        if decision.is_none() { "cancelled" } else { "end_turn" },
        "{completed}"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), if accepted { "after\n" } else { "before\n" });
    provider.join().unwrap();
}

fn reasoning_chunk(socket: &mut TcpStream) {
    let data = json!({"object":"chat.completion.chunk","choices":[{"index":0,
        "delta":{"reasoning_content":"A visible thought"}}]});
    write!(socket, "data: {data}\n\n").unwrap();
}

#[test]
fn given_acp_mode_when_an_unsupported_cli_option_is_passed_then_it_is_rejected() {
    let output = Command::new(env!("CARGO_BIN_EXE_baudet-ui")).args(["--acp", "--home", "--demo"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--acp [--home <folder>]"));
}

#[test]
fn given_auto_compaction_when_part_of_the_history_is_folded_then_only_supporting_clients_are_notified() {
    use baudet_settings::config::ContextStrategy;
    for supported in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = Client::with_settings(format!("http://{}", listener.local_addr().unwrap()), |settings| {
            settings.context_strategy = ContextStrategy::AutoCompact;
            settings.context_budget_tokens = 4_000;
            settings.context_keep_recent_messages = 1;
        });
        let provider = std::thread::spawn(move || {
            serve_models(&listener);
            let (mut socket, _) = accept_request(&listener);
            finish_chat(&mut socket, &"b".repeat(8_000));
            drop(socket);
            let (mut socket, _) = accept_request(&listener);
            finish_chat(&mut socket, "retained facts");
            drop(socket);
            let (mut socket, _) = accept_request(&listener);
            let refusal =
                json!({"object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"length"}]});
            write!(socket, "data: {refusal}\n\ndata: [DONE]\n\n").unwrap();
            drop(socket);
            let (mut socket, request) = accept_request(&listener);
            assert!(request["messages"].to_string().contains("retained facts"));
            finish_chat(&mut socket, "Done");
        });
        let capabilities = if supported { json!({"session":{"compaction":{}}}) } else { json!({}) };
        client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":capabilities}}));
        assert_eq!(client.receive()["id"], 1);
        client.send(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":client.root}}));
        let created = client.receive();
        let session = created["result"]["sessionId"].as_str().unwrap();
        for (id, text) in [(3, "a".repeat(10_000)), (4, "Continue".to_owned())] {
            client.send(json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":{
                "sessionId":session,"prompt":[{"type":"text","text":text}]
            }}));
            let mut observed = false;
            loop {
                let response = client.receive();
                if response["id"] == id {
                    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
                    break;
                }
                let update = &response["params"]["update"];
                if update["sessionUpdate"] == "compaction_update" {
                    assert!(!observed);
                    assert_eq!(update["_meta"]["baudet.dev/partial"], true);
                    assert_eq!(update["status"], "completed");
                    observed = true;
                }
            }
            assert_eq!(observed, id == 4 && supported);
        }
        provider.join().unwrap();
    }
}

fn finish_chat(socket: &mut TcpStream, text: &str) {
    response_chunk(socket, text);
    let finish = json!({"object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]});
    write!(socket, "data: {finish}\n\ndata: [DONE]\n\n").unwrap();
}

#[test]
fn given_two_overlapping_session_requests_when_both_chats_send_prompts_then_updates_keep_their_session_ids() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::start(format!("http://{}", listener.local_addr().unwrap()));
    let provider = std::thread::spawn(move || {
        serve_models(&listener);
        serve_models(&listener);
        for _ in 0..2 {
            let (mut socket, request) = accept_request(&listener);
            let text = request["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap();
            finish_chat(&mut socket, text);
        }
    });
    client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    assert_eq!(client.receive()["id"], 1);

    for id in [2, 3] {
        client
            .send(json!({"jsonrpc":"2.0","id":id,"method":"session/new","params":{"cwd":client.root,"mcpServers":[]}}));
    }
    let mut sessions = std::collections::BTreeMap::new();
    for _ in 0..2 {
        let response = client.receive();
        sessions.insert(response["id"].as_u64().unwrap(), response["result"]["sessionId"].as_str().unwrap().to_owned());
    }
    assert_ne!(sessions[&2], sessions[&3]);

    for (id, text) in [(2, "first chat"), (3, "second chat")] {
        client.send(json!({"jsonrpc":"2.0","id":id+2,"method":"session/prompt","params":{
            "sessionId":sessions[&id],"prompt":[{"type":"text","text":text}]
        }}));
    }
    let mut chunks = std::collections::BTreeMap::new();
    let mut completed = std::collections::BTreeSet::new();
    while completed.len() < 2 {
        let response = client.receive();
        if response["method"] == "session/update" {
            let params = &response["params"];
            let id = params["sessionId"].as_str().unwrap().to_owned();
            let text = params["update"]["content"]["text"].as_str().unwrap();
            chunks.entry(id).or_insert_with(String::new).push_str(text);
        } else {
            assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
            let id = response["id"].as_u64().unwrap();
            assert!(chunks.contains_key(&sessions[&(id - 2)]));
            assert!(completed.insert(id));
        }
    }
    assert_eq!(chunks[&sessions[&2]], "first chat");
    assert_eq!(chunks[&sessions[&3]], "second chat");
    provider.join().unwrap();
}

#[test]
fn given_a_completed_ide_chat_when_the_agent_closes_then_baudet_can_continue_with_its_history() {
    use baudet_app::provider::{configured_backend, endpoint_from_settings};
    use baudet_app::session::pump_events;
    use baudet_app::AppState;
    use baudet_projects::Catalog;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::start(format!("http://{}", listener.local_addr().unwrap()));
    let catalog = Catalog::open(&client.root).unwrap();
    let project = catalog.create_project("Fixture").unwrap();
    catalog.set_folder(&project.id, client.root.to_str(), 0).unwrap();
    let provider = std::thread::spawn(move || {
        serve_models(&listener);
        let (mut socket, _) = accept_request(&listener);
        finish_chat(&mut socket, "Answer from the IDE");
        drop(socket);

        let (mut socket, request) = accept_request(&listener);
        let messages = request["messages"].to_string();
        assert!(messages.contains("Question from the IDE"));
        assert!(messages.contains("Answer from the IDE"));
        assert!(messages.contains("Follow-up from Baudet"));
        finish_chat(&mut socket, "Answer from Baudet");
    });

    client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    client.receive();
    client.send(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":client.root,"mcpServers":[]}}));
    let created = client.receive();
    let id = created["result"]["sessionId"].as_str().unwrap();
    client.send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{
        "sessionId":id,"prompt":[{"type":"text","text":"Question from the IDE"}]
    }}));
    loop {
        let response = client.receive();
        if response["id"] == 3 {
            assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
            break;
        }
    }

    // An already-open desktop catalog must preserve the IDE's chat when saving settings.
    catalog.rename_project(&project.id, "Renamed in Baudet").unwrap();
    let sessions = catalog.sessions_in(Some(&project.id));
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, id);
    assert_eq!(sessions[0].title, "Question from the IDE");

    let settings = SettingsFile::at(client.root.join("settings.json")).read().settings().clone();
    let backend = configured_backend(&settings, endpoint_from_settings(&settings).unwrap()).unwrap();
    let app = AppState::new(backend, settings.resolved_system_prompt());
    let open = || app.open_store(&client.root, id, "fixture-model", Some(&project.id));
    assert!(matches!(open(), Err(reason) if reason.to_string().contains("open in the IDE")));
    client.child.kill().unwrap();
    client.child.wait().unwrap();

    let (transcript, session) = open().unwrap();
    assert_eq!(app.switch_to(transcript, session).as_deref(), Some(project.id.as_str()));
    let sent = app.send("Follow-up from Baudet").unwrap();
    pump_events(&sent.take_reader().unwrap(), |event| {
        app.apply(&event);
    });
    app.finish();
    assert!(app.persist().is_none());
    provider.join().unwrap();
}

#[test]
fn given_an_unwritable_catalog_when_an_ide_prompt_succeeds_then_it_still_reports_end_turn() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::start(format!("http://{}", listener.local_addr().unwrap()));
    let provider = std::thread::spawn(move || {
        serve_models(&listener);
        let (mut socket, _) = accept_request(&listener);
        finish_chat(&mut socket, "Answer delivered");
    });

    client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    client.receive();
    client.send(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":client.root,"mcpServers":[]}}));
    let created = client.receive();
    let id = created["result"]["sessionId"].as_str().unwrap();
    std::fs::create_dir(client.root.join("projects.json")).unwrap();

    client.send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{
        "sessionId":id,"prompt":[{"type":"text","text":"Reply to this prompt"}]
    }}));
    let update = client.receive();
    assert_eq!(update["params"]["update"]["content"]["text"], "Answer delivered");
    assert_eq!(client.receive(), json!({"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}));
    provider.join().unwrap();
}

#[test]
fn given_a_known_context_window_when_an_ide_prompt_finishes_then_acp_reports_context_usage() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::with_settings(format!("http://{}", listener.local_addr().unwrap()), |settings| {
        let endpoint = baudet_app::provider::endpoint_from_settings(settings).unwrap();
        let key = baudet_store::window_key(&endpoint.base_url, "fixture-model");
        settings.listed_context_windows.insert(key, 16_000);
    });
    let provider = std::thread::spawn(move || {
        serve_models(&listener);
        let (mut socket, _) = accept_request(&listener);
        finish_chat(&mut socket, "A useful answer");
    });

    client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    client.receive();
    client.send(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":client.root}}));
    let created = client.receive();
    let id = created["result"]["sessionId"].as_str().unwrap();
    client.send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{
        "sessionId":id,"prompt":[{"type":"text","text":"Reply to this prompt"}]
    }}));
    assert_eq!(client.receive()["params"]["update"]["sessionUpdate"], "agent_message_chunk");
    let usage = client.receive();
    assert_eq!(usage["params"]["sessionId"], id);
    let update = &usage["params"]["update"];
    assert_eq!(update["sessionUpdate"], "usage_update");
    assert_eq!(update["size"], 16_000);
    assert!(update["used"].as_u64().unwrap() > 0);
    assert_eq!(client.receive()["result"]["stopReason"], "end_turn");
    provider.join().unwrap();
}

#[test]
fn given_an_ide_session_without_a_prompt_when_the_agent_closes_then_no_session_directory_remains() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::start(format!("http://{}", listener.local_addr().unwrap()));
    let root = client.root.clone();
    let storage_entries = || {
        std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = storage_entries();
    let provider = std::thread::spawn(move || serve_models(&listener));

    client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    client.receive();
    client.send(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":client.root}}));
    let created = client.receive();
    assert!(created["result"]["sessionId"].is_string(), "{created}");
    client.child.kill().unwrap();
    client.child.wait().unwrap();

    assert_eq!(storage_entries(), before);
    provider.join().unwrap();
}

#[test]
fn given_streamed_native_read_arguments_when_acp_runs_the_tool_then_the_provider_receives_the_file() {
    use baudet_projects::{Catalog, FolderPermission, Permissions};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::with_settings(format!("http://{}", listener.local_addr().unwrap()), |settings| {
        settings.protocol = Some("responses".into());
    });
    let workspace = client.root.join("workspace");
    std::fs::create_dir_all(workspace.join("docs")).unwrap();
    std::fs::write(workspace.join("docs/index.html"), "<h1>ACP fixture content</h1>").unwrap();
    let catalog = Catalog::open(&client.root).unwrap();
    let project = catalog.create_project("Fixture").unwrap();
    catalog.set_folder(&project.id, workspace.to_str(), Permissions::encode([FolderPermission::Read])).unwrap();

    let provider = std::thread::spawn(move || {
        serve_models(&listener);
        let (mut socket, request) = accept_request(&listener);
        let tools = request["tools"].as_array().unwrap();
        let read_file = tools.iter().find(|tool| tool["name"] == "read_file").unwrap();
        assert_eq!(read_file["parameters"]["required"], json!(["file"]));
        for event in [
            json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"file\":"}),
            json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"\"docs/index.html\"}"}),
            json!({"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":"{\"file\":\"docs/index.html\"}"}),
            json!({"type":"response.output_item.done","item":{
                "type":"function_call","id":"fc_1","call_id":"c1","name":"read_file","arguments":"{}"
            }}),
            json!({"type":"response.completed","response":{"id":"resp_1","status":"completed"}}),
        ] {
            write!(socket, "data: {event}\n\n").unwrap();
        }
        drop(socket);

        let (mut socket, request) = accept_request(&listener);
        let input = request["input"].as_array().unwrap();
        assert!(
            input.iter().any(|entry| {
                entry["type"] == "function_call_output"
                    && entry["call_id"] == "c1"
                    && entry["output"].as_str().is_some_and(|text| text.contains("<h1>ACP fixture content</h1>"))
            }),
            "{input:?}"
        );
        writeln!(socket,
            "data: {{\"type\":\"response.output_text.delta\",\"delta\":\"I read the file.\"}}\n\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_2\",\"status\":\"completed\"}}}}\n"
        ).unwrap();
    });

    client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    client.receive();
    client.send(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":workspace}}));
    let created = client.receive();
    let id = created["result"]["sessionId"].as_str().unwrap();
    client.send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{
        "sessionId":id,"prompt":[{"type":"text","text":"Read docs/index.html"}]
    }}));
    let mut saw_answer = false;
    loop {
        let response = client.receive();
        if response["id"] == 3 {
            assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
            break;
        }
        let update = &response["params"]["update"];
        saw_answer |=
            update["sessionUpdate"] == "agent_message_chunk" && update["content"]["text"] == "I read the file.";
    }
    assert!(saw_answer);
    provider.join().unwrap();
}

#[test]
fn given_an_unlinked_workspace_when_the_form_is_accepted_then_the_chat_uses_a_read_only_project() {
    use baudet_projects::{Catalog, FolderPermission};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::start(format!("http://{}", listener.local_addr().unwrap()));
    let workspace = client.root.join("idea-demo");
    std::fs::create_dir(&workspace).unwrap();
    let provider = std::thread::spawn(move || {
        serve_models(&listener);
        let (mut socket, request) = accept_request(&listener);
        let body = request["messages"].to_string();
        assert!(body.contains("read_file"));
        assert!(!body.contains("edit_file"));
        assert!(!body.contains("run_command"));
        finish_chat(&mut socket, "Read is available.");
    });
    client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":1,"clientCapabilities":{"elicitation":{"form":{}}}
    }}));
    client.receive();
    client.send(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":workspace}}));
    let created = client.receive();
    let id = created["result"]["sessionId"].as_str().unwrap();
    client.send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{
        "sessionId":id,"prompt":[{"type":"text","text":"Inspect this project"}]
    }}));
    let form = client.receive();
    assert_eq!(form["method"], "elicitation/create", "{form}");
    assert_eq!(form["params"]["requestedSchema"]["properties"]["name"]["default"], "idea-demo");
    assert_eq!(form["params"]["requestedSchema"]["properties"]["execute"]["default"], false);
    client.send(json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{"name":"IDE Demo"}}}));
    loop {
        let response = client.receive();
        if response["id"] == 3 {
            assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
            break;
        }
    }
    let catalog = Catalog::open(&client.root).unwrap();
    let projects = catalog.list_projects();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "IDE Demo");
    assert_eq!(projects[0].granted(), [FolderPermission::Read]);
    assert_eq!(catalog.project_of_session(id).as_deref(), Some(projects[0].id.as_str()));
    provider.join().unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn given_an_existing_chat_when_project_access_is_granted_and_revoked_then_commands_follow_the_new_rights() {
    use baudet_projects::Catalog;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::start(format!("http://{}", listener.local_addr().unwrap()));
    let workspace = client.root.join("command-project");
    std::fs::create_dir(&workspace).unwrap();
    let provider = std::thread::spawn(move || {
        serve_models(&listener);
        let (mut socket, request) = accept_request(&listener);
        assert!(!request["messages"].to_string().contains("run_command"));
        finish_chat(&mut socket, "No project access yet.");
        drop(socket);
        let (mut socket, request) = accept_request(&listener);
        assert!(request["messages"].to_string().contains("run_command"));
        finish_chat(&mut socket, r#"{"tool":"run_command","arguments":{"command":"printf approved > result.txt"}}"#);
        drop(socket);
        let (mut socket, _) = accept_request(&listener);
        finish_chat(&mut socket, "Command finished.");
        drop(socket);
        let (mut socket, request) = accept_request(&listener);
        assert!(!request["messages"].to_string().contains("You can act on the project only through the tools below."));
        finish_chat(&mut socket, "Project access has been revoked.");
    });
    client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}));
    client.receive();
    client.send(json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":workspace}}));
    let created = client.receive();
    let id = created["result"]["sessionId"].as_str().unwrap();
    assert!(!created["result"]["configOptions"].to_string().contains("workspace_project"));
    client.send(json!({"jsonrpc":"2.0","id":10,"method":"session/prompt","params":{
        "sessionId":id,"prompt":[{"type":"text","text":"Start the conversation"}]
    }}));
    while client.receive()["id"] != 10 {}
    assert_eq!(Catalog::open(&client.root).unwrap().project_of_session(id), None);
    client.send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{
        "sessionId":id,"prompt":[{"type":"text","text":"/project-access"}]
    }}));
    let permission = loop {
        let response = client.receive();
        assert_ne!(response["id"], 3, "{response}");
        if response["method"] == "session/request_permission" {
            break response;
        }
    };
    client.send(json!({"jsonrpc":"2.0","id":permission["id"],"result":{
        "outcome":{"outcome":"selected","optionId":"execute"}
    }}));
    while client.receive()["id"] != 3 {}
    let catalog = Catalog::open(&client.root).unwrap();
    let project = &catalog.list_projects()[0];
    assert_eq!(project.name, "command-project");
    assert_eq!(catalog.project_of_session(id).as_deref(), Some(project.id.as_str()));
    client.send(json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{
        "sessionId":id,"prompt":[{"type":"text","text":"Run the command"}]
    }}));
    let permission = loop {
        let response = client.receive();
        assert_ne!(response["id"], 4, "{response}");
        if response["method"] == "session/request_permission" {
            break response;
        }
    };
    assert_eq!(permission["params"]["toolCall"]["kind"], "execute");
    assert_eq!(permission["params"]["options"][0]["kind"], "allow_once");
    assert!(!workspace.join("result.txt").exists());
    client.send(json!({"jsonrpc":"2.0","id":permission["id"],"result":{
        "outcome":{"outcome":"selected","optionId":"accept"}
    }}));
    loop {
        let response = client.receive();
        if response["id"] == 4 {
            assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
            break;
        }
    }
    assert_eq!(std::fs::read_to_string(workspace.join("result.txt")).unwrap(), "approved");
    client.send(json!({"jsonrpc":"2.0","id":5,"method":"session/prompt","params":{
        "sessionId":id,"prompt":[{"type":"text","text":"/project-access"}]
    }}));
    let permission = loop {
        let response = client.receive();
        assert_ne!(response["id"], 5, "{response}");
        if response["method"] == "session/request_permission" {
            break response;
        }
    };
    client.send(json!({"jsonrpc":"2.0","id":permission["id"],"result":{
        "outcome":{"outcome":"selected","optionId":"none"}
    }}));
    while client.receive()["id"] != 5 {}
    assert!(Catalog::open(&client.root).unwrap().list_projects()[0].granted().is_empty());
    client.send(json!({"jsonrpc":"2.0","id":6,"method":"session/prompt","params":{
        "sessionId":id,"prompt":[{"type":"text","text":"What can you do now?"}]
    }}));
    while client.receive()["id"] != 6 {}

    provider.join().unwrap();
}
