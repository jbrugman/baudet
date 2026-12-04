use baudet_backend::protocol::Protocol;
use baudet_backend::transport::{Credential, Endpoint, ResponsesBackend};
use baudet_backend::{Backend, SendRequest};
use baudet_core::{ItemStatus, ThreadEvent};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

fn answer_chat_stream(mut socket: TcpStream) {
    let _ =
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n");
    let _ = socket.flush();
    for piece in ["Een", " antwoord"] {
        let line = format!(
            "data: {{\"object\":\"chat.completion.chunk\",\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{piece}\"}}}}]}}\n\n"
        );
        if write_chunk(&mut socket, line.as_bytes()).is_err() {
            return;
        }
    }
    let usage = "data: {\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,\"total_tokens\":10}}\n\n";
    if write_chunk(&mut socket, usage.as_bytes()).is_err() {
        return;
    }
    let _ = write_chunk(&mut socket, b"data: [DONE]\n\n");
    let _ = socket.write_all(b"0\r\n\r\n");
    let _ = socket.flush();
    let _ = socket.shutdown(std::net::Shutdown::Both);
}

fn write_chunk(socket: &mut TcpStream, payload: &[u8]) -> std::io::Result<()> {
    socket.write_all(format!("{:x}\r\n", payload.len()).as_bytes())?;
    socket.write_all(payload)?;
    socket.write_all(b"\r\n")?;
    socket.flush()
}

struct Wire {
    addr: std::net::SocketAddr,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Wire {
    fn start(serve: impl Fn(TcpStream) + Clone + Send + 'static) -> Wire {
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = TcpListener::bind("127.0.0.1:0").expect("een vrije poort");
        let addr = listener.local_addr().expect(" een gebonden listener meldt zijn adres");
        listener.set_nonblocking(true).expect(" een listener die gepold kan worden");
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        let handle = std::thread::spawn(move || {
            while !running.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((socket, _)) => {
                        socket.set_nonblocking(false).unwrap();
                        let serve = serve.clone();
                        std::thread::spawn(move || serve(socket));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return,
                }
            }
        });
        Wire { addr, stop, handle: Some(handle) }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn drain(handle: &mut baudet_backend::TurnHandle) -> Vec<ThreadEvent> {
    let mut events = Vec::new();
    while let Some(event) = handle.events().blocking_recv() {
        events.push(event);
    }
    events
}

#[test]
fn a_stream_that_ends_closes_the_row_it_opened() {
    let wire = Wire::start(answer_chat_stream);
    let endpoint = Endpoint {
        base_url: wire.base_url(),
        credential: Credential::none(),
        protocol: Protocol::ChatCompletions,
        model: "fixture-model".into(),
        store: false,
        thinking_template: false,
    };
    let backend = ResponsesBackend::new(endpoint, None).expect("the fixture speaks this dialect");
    let request = SendRequest { system: "sys".into(), user_text: "vraag".into(), ..Default::default() };
    let mut handle = backend.send(request).expect("the turn should reach the fixture");
    let events = drain(&mut handle);

    let opened = events.iter().any(|event| {
        matches!(event, ThreadEvent::ItemStarted { item, .. }
            if item.status() == ItemStatus::InProgress)
    });
    assert!(opened, "de fixture opende een regel die de beurt dicht");

    let closed_at = events.iter().position(|event| {
        matches!(event, ThreadEvent::ItemCompleted { item, .. }
            if item.status() == ItemStatus::Completed)
    });
    let turn_at = events.iter().position(|event| matches!(event, ThreadEvent::TurnCompleted { .. }));
    assert!(closed_at.is_some(), "de beurt eindigde zonder zijn regel te sluiten: het venster houdt een werkende spinner over een voltooid antwoord");
    assert!(
        closed_at < turn_at,
        "de sluiting moet vóór de beurt-eindiging reizen, anders leest het beeld de beurt als klaar en de regel als werkend"
    );

    let completed = events.iter().find_map(|event| match event {
        ThreadEvent::ItemCompleted { item, .. } => Some(item.status()),
        _ => None,
    });
    assert_eq!(completed, Some(ItemStatus::Completed));
}

#[test]
fn a_closed_row_carries_the_turn_it_belongs_to() {
    let wire = Wire::start(answer_chat_stream);
    let endpoint = Endpoint {
        base_url: wire.base_url(),
        credential: Credential::none(),
        protocol: Protocol::ChatCompletions,
        model: "fixture-model".into(),
        store: false,
        thinking_template: false,
    };
    let backend = ResponsesBackend::new(endpoint, None).expect("the fixture speaks this dialect");
    let mut handle = backend
        .send(SendRequest { system: "sys".into(), user_text: "vraag".into(), ..Default::default() })
        .expect("the turn should reach the fixture");
    let turn_id = handle.turn_id.clone();
    let events = drain(&mut handle);

    let closing_turn = events.iter().find_map(|event| match event {
        ThreadEvent::ItemCompleted { turn_id, .. } => Some(turn_id.clone()),
        _ => None,
    });
    assert_eq!(closing_turn.as_deref(), Some(turn_id.as_str()), "de sluiting hoort de beurt te noemen die hem opende");
}

fn receive_stream(protocol: Protocol, body: &str) -> (Vec<ThreadEvent>, baudet_core::Turn) {
    let body: std::sync::Arc<str> = body.into();
    let wire = Wire::start(move |mut socket| {
        let mut reader = BufReader::new(&mut socket);
        let mut content_length = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap();
                }
            }
        }
        reader.read_exact(&mut vec![0; content_length]).unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")
            .unwrap();
        for part in body.as_bytes().chunks(16 * 1024) {
            // Clients can close the connection early on an oversized response.
            if write_chunk(&mut socket, part).is_err() {
                return;
            }
        }
        let _ = socket.write_all(b"0\r\n\r\n");
    });
    let endpoint = Endpoint {
        base_url: wire.base_url(),
        credential: Credential::none(),
        protocol,
        model: "fixture-model".into(),
        store: false,
        thinking_template: false,
    };
    let backend = ResponsesBackend::new(endpoint, None).unwrap();
    let mut handle = backend.send(SendRequest { user_text: "vraag".into(), ..Default::default() }).unwrap();
    let events = drain(&mut handle);
    let turn = handle.take_result().unwrap_or_else(|| panic!("fixture did not return a turn: {:?}", events.last()));
    (events, turn)
}

#[test]
fn given_a_responses_stream_without_a_terminal_event_when_http_ends_then_the_partial_answer_is_interrupted() {
    let (events, turn) = receive_stream(
        Protocol::Responses,
        concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Deel van het antwoord\"}\n\n",
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",",
            "\"call_id\":\"call_1\",\"name\":\"read_file\",\"arguments\":\"{\\\"file\\\":\\\"README.md\\\"}\"}}\n\n"
        ),
    );
    assert!(events.iter().any(|event| matches!(event, ThreadEvent::ItemDelta { delta, .. }
        if delta == "Deel van het antwoord")));
    assert!(events.iter().any(|event| matches!(event, ThreadEvent::ItemCompleted { item, .. }
        if item.status() == ItemStatus::Interrupted)));
    assert!(matches!(events.last(), Some(ThreadEvent::TurnCompleted { incomplete_reason: Some(_), .. })));
    assert!(turn.incomplete_reason.is_some());
    assert_eq!(turn.function_calls.len(), 1);
}

#[test]
fn given_a_payload_only_responses_terminal_at_eof_when_http_ends_then_the_answer_is_completed() {
    let (events, _) = receive_stream(
        Protocol::Responses,
        concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Deel van het antwoord\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{}}"
        ),
    );
    assert!(events.iter().any(|event| matches!(event, ThreadEvent::ItemCompleted { item, .. }
        if item.status() == ItemStatus::Completed)));
    assert!(
        matches!(events.last(), Some(ThreadEvent::TurnCompleted { final_event: Some(name), incomplete_reason: None, .. })
        if name == "response.completed")
    );
}

#[test]
fn given_a_chat_tool_call_finish_reason_when_http_ends_without_done_then_the_call_and_usage_are_available() {
    let (_, turn) = receive_stream(
        Protocol::ChatCompletions,
        concat!(
            "data: {\"object\":\"chat.completion.chunk\",\"choices\":[{\"delta\":{\"tool_calls\":[{",
            "\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"file\\\":\\\"README.md\\\"}\"}",
            "}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"object\":\"chat.completion.chunk\",\"choices\":[],",
            "\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":3,\"total_tokens\":10}}\n\n"
        ),
    );
    assert_eq!(turn.incomplete_reason, None);
    assert_eq!(turn.function_calls.len(), 1);
    assert!(turn.usage.is_some());
}

#[test]
fn given_a_responses_token_limit_when_the_provider_ends_the_stream_then_the_answer_row_is_interrupted() {
    let (events, turn) = receive_stream(
        Protocol::Responses,
        concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Partial answer\"}\n\n",
            "data: {\"type\":\"response.incomplete\",\"response\":{\"incomplete_details\":{\"reason\":\"max_output_tokens\"}}}\n\n"
        ),
    );
    assert_eq!(turn.text, "Partial answer");
    assert_eq!(turn.incomplete_reason.as_deref(), Some("max_output_tokens"));
    assert!(events.iter().any(|event| matches!(event, ThreadEvent::ItemCompleted { item, .. }
        if item.status() == ItemStatus::Interrupted)));
}

#[test]
fn given_a_chat_token_limit_when_the_provider_ends_the_stream_then_the_answer_row_is_interrupted() {
    let (events, turn) = receive_stream(
        Protocol::ChatCompletions,
        concat!(
            "data: {\"object\":\"chat.completion.chunk\",\"choices\":[{\"delta\":{\"content\":\"Partial answer\"}}]}\n\n",
            "data: {\"object\":\"chat.completion.chunk\",\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
            "data: [DONE]\n\n"
        ),
    );
    assert_eq!(turn.text, "Partial answer");
    assert_eq!(turn.incomplete_reason.as_deref(), Some("length"));
    assert!(events.iter().any(|event| matches!(event, ThreadEvent::ItemCompleted { item, .. }
        if item.status() == ItemStatus::Interrupted)));
}

#[test]
fn given_an_unterminated_sse_event_over_the_limit_when_streaming_then_the_received_answer_is_retained() {
    let mut body = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Partial answer\"}\n\n".to_owned();
    body.push_str("data: ");
    body.push_str(&"x".repeat(1024 * 1024));
    let (events, turn) = receive_stream(Protocol::Responses, &body);

    assert_eq!(turn.text, "Partial answer");
    assert!(turn.incomplete_reason.unwrap().contains("SSE event limit"));
    assert!(events.iter().any(|event| matches!(event, ThreadEvent::ItemCompleted { item, .. }
        if item.status() == ItemStatus::Interrupted)));
}

#[test]
fn given_several_valid_reasoning_events_when_their_combined_size_exceeds_the_limit_then_the_turn_is_incomplete() {
    let reasoning = "x".repeat(900 * 1024);
    let event = format!("data: {{\"type\":\"response.reasoning_text.delta\",\"delta\":\"{reasoning}\"}}\n\n");
    let (events, turn) = receive_stream(Protocol::Responses, &event.repeat(5));

    assert_eq!(turn.reasoning, reasoning.repeat(4));
    assert!(turn.incomplete_reason.unwrap().contains("reasoning limit"));
    assert!(events.iter().any(|event| matches!(event, ThreadEvent::ItemCompleted { item, .. }
        if item.status() == ItemStatus::Interrupted)));
}
