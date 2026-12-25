use baudet_backend::provider::{BackendProviderAdapter, Provider};
use baudet_backend::scripted::{Script, ScriptedBackend};
use baudet_backend::{Backend, SendRequest, TurnHandle};
use baudet_core::{ItemKind, ThreadEvent, Usage};
use std::sync::Arc;

fn events() -> Vec<ThreadEvent> {
    vec![
        ThreadEvent::TurnStarted { thread_id: "th_1".into(), turn_id: "tu_1".into() },
        ThreadEvent::ItemDelta {
            thread_id: "th_1".into(),
            turn_id: "tu_1".into(),
            item_id: "tu_1/msg".into(),
            kind: ItemKind::AgentMessage,
            delta: "Hallo".into(),
        },
        ThreadEvent::TurnCompleted {
            thread_id: "th_1".into(),
            turn_id: "tu_1".into(),
            response_id: Some("resp_1".into()),
            usage: Some(Usage::new(Some(11), Some(4), Some(15))),
            final_event: Some("response.completed".into()),
            end_turn: None,
            message_phase: None,
            incomplete_reason: None,
        },
    ]
}

fn scripted(events: Vec<ThreadEvent>) -> Arc<ScriptedBackend> {
    let mut script = Script::new();
    for event in events {
        script = script.event(event);
    }
    Arc::new(ScriptedBackend::new(vec![script]))
}

fn drain(handle: &mut TurnHandle) -> Vec<ThreadEvent> {
    let mut seen = Vec::new();
    while let Some(event) = handle.events().blocking_recv() {
        seen.push(event);
    }
    seen
}

#[test]
fn given_a_scripted_backend_when_the_provider_streams_then_its_events_are_unchanged() {
    let expected = events();
    let adapter = BackendProviderAdapter::new(scripted(expected.clone()));

    let mut handle = Provider::stream(&adapter, SendRequest::default()).unwrap();

    assert_eq!(drain(&mut handle), expected);
}

#[test]
fn given_a_scripted_backend_when_the_backend_facade_uses_the_adapter_then_its_events_are_unchanged() {
    let expected = events();
    let adapter = BackendProviderAdapter::new(scripted(expected.clone()));

    let mut handle = Backend::send(&adapter, SendRequest::default()).unwrap();

    assert_eq!(drain(&mut handle), expected);
}
