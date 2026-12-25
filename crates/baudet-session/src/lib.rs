//! Session lifecycle: loading, saving, switching and paging, backed by `baudet-store`.

use baudet_core::{hide_completion_markers, Item, Msg};
use baudet_store::session::Session;
use baudet_store::{repository, Transcript};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

/// Owns the active session and its optional storage handle without owning display state or transport.
pub struct SessionManager {
    transcript: Mutex<Option<Transcript>>,
    active: Mutex<Session>,
    project: Mutex<Option<String>>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self { transcript: Mutex::new(None), active: Mutex::new(Session::new("", "")), project: Mutex::new(None) }
    }

    /// Exclusive access to the active session for turn execution and event application.
    pub fn active(&self) -> MutexGuard<'_, Session> {
        self.active.lock().unwrap()
    }

    pub fn with_active<R>(&self, apply: impl FnOnce(&mut Session) -> R) -> R {
        let mut active = self.active.lock().unwrap();
        apply(&mut active)
    }

    pub fn project(&self) -> Option<String> {
        self.project.lock().unwrap().clone()
    }

    pub fn switch_project(&self, project_id: Option<String>) {
        *self.project.lock().unwrap() = project_id;
    }

    pub fn session_id(&self) -> String {
        self.active.lock().unwrap().session_id.clone()
    }

    pub fn paging(&self) -> (bool, Option<u64>, u64) {
        let active = self.active.lock().unwrap();
        (active.has_more_older(), active.oldest_loaded_seq, active.items.len() as u64)
    }

    pub fn transcript_len(&self) -> (usize, usize) {
        let active = self.active.lock().unwrap();
        (active.items.len(), active.messages.len())
    }

    /// Opens or creates a transcript without changing the active session.
    pub fn open_store(
        &self,
        root: &Path,
        session_id: &str,
        model: &str,
        project_id: Option<&str>,
    ) -> Result<(Transcript, Session), String> {
        baudet_store::Rollout::require_acp_closed(root, session_id).map_err(|error| error.to_string())?;
        let opened =
            Transcript::open_or_create(root, session_id, Some(model), None).map_err(|error| error.to_string())?;
        let mut session = match opened.build(model) {
            Ok(session) => session,
            Err(_) => Session::new(session_id, model),
        };
        if session.model.trim().is_empty() {
            session.model = model.to_owned();
        }
        if session.project_id.is_none() {
            session.project_id = project_id.map(str::to_owned);
        }
        Ok((opened, session))
    }

    /// Reads an older page from storage.
    pub fn older_window(&self, before_seq: u64) -> Result<(Vec<Item>, Option<u64>), String> {
        let transcript = self.transcript.lock().unwrap();
        let transcript = transcript.as_ref().ok_or("dit gesprek heeft geen opslag-map")?;
        let window =
            transcript.items_window(repository::page::SCROLL, Some(before_seq)).map_err(|error| error.to_string())?;
        Ok((window.items, window.older_seq))
    }

    /// Prepends older items to the active session and returns the new display rows, newest first.
    pub fn prepend_older(&self, mut older: Vec<Item>, older_seq: Option<u64>) -> Vec<Item> {
        let mut active = self.active.lock().unwrap();
        let held: Vec<String> = active.items.iter().map(|row| row.item_id().to_string()).collect();
        older.retain(|row| !held.iter().any(|id| id == row.item_id()));
        let new_ids: Vec<String> = older.iter().map(|row| row.item_id().to_string()).collect();
        if new_ids.is_empty() {
            active.oldest_loaded_seq = older_seq;
            return Vec::new();
        }
        for mut row in older.into_iter().rev() {
            sanitize_model_item(&mut row);
            active.items.insert(0, row);
        }
        active.oldest_loaded_seq = older_seq;
        // Prepending in reverse preserves chronological order on screen.
        new_ids.iter().rev().filter_map(|id| active.items.iter().find(|row| row.item_id() == id).cloned()).collect()
    }

    /// Adopts a prepared session as active and returns its display items in chronological order.
    pub fn adopt(&self, mut session: Session) -> Vec<Item> {
        sanitize_session(&mut session);
        let items = session.items.clone();
        *self.active.lock().unwrap() = session;
        items
    }

    /// Switches to a transcript and session, returning the active project and chronological display items.
    pub fn switch_to(&self, transcript: Transcript, mut session: Session) -> (Option<String>, Vec<Item>) {
        if session.project_id.is_none() {
            session.project_id = self.project.lock().unwrap().clone();
        }
        let project = session.project_id.clone();
        *self.project.lock().unwrap() = project.clone();
        let items = session.items.clone();
        *self.transcript.lock().unwrap() = Some(transcript);
        *self.active.lock().unwrap() = session;
        (project, items)
    }

    /// Opens a session from storage and makes it active; returns chronological display items.
    pub fn open_session(
        &self,
        root: &Path,
        session_id: &str,
        model: &str,
        project_id: Option<&str>,
    ) -> Result<Vec<Item>, String> {
        let opened =
            Transcript::open_or_create(root, session_id, Some(model), None).map_err(|error| error.to_string())?;
        let mut active = match opened.build(model) {
            Ok(session) => session,
            Err(_) => Session::new(session_id, model),
        };
        active.project_id = project_id.map(str::to_owned).or(active.project_id);
        *self.project.lock().unwrap() = active.project_id.clone();
        let items = active.items.clone();
        *self.transcript.lock().unwrap() = Some(opened);
        *self.active.lock().unwrap() = active;
        Ok(items)
    }

    pub fn build_session(&self, fallback_model: &str) -> Result<Session, String> {
        let transcript = self.transcript.lock().unwrap();
        let transcript = transcript.as_ref().ok_or("dit gesprek heeft geen opslag-map")?;
        let mut session = transcript.build(fallback_model).map_err(|error| error.to_string())?;
        if session.model.trim().is_empty() {
            session.model = fallback_model.to_owned();
        }
        if session.project_id.is_none() {
            session.project_id = self.project.lock().unwrap().clone();
        }
        Ok(session)
    }

    pub fn clear_session(&self, fallback_model: &str) -> Vec<Item> {
        *self.transcript.lock().unwrap() = None;
        self.adopt(Session::new("", fallback_model))
    }

    pub fn close_transcript(&self) {
        *self.transcript.lock().unwrap() = None;
    }

    pub fn reopen_transcript(&self, root: &Path, session_id: &str, model: &str) -> Result<(), String> {
        let (transcript, _) = self.open_store(root, session_id, model, None)?;
        *self.transcript.lock().unwrap() = Some(transcript);
        Ok(())
    }

    pub fn disk_items(&self) -> Option<usize> {
        let transcript = self.transcript.lock().unwrap();
        let transcript = transcript.as_ref()?;
        transcript.item_count().ok()
    }

    pub fn persists(&self) -> bool {
        self.transcript.lock().unwrap().is_some()
    }

    pub fn persist(&self) -> Option<String> {
        let mut transcript = self.transcript.lock().unwrap();
        let transcript = transcript.as_mut()?;
        let mut active = self.active.lock().unwrap();
        transcript.persist(&mut active).err().map(|error| error.to_string())
    }

    /// Commits a compaction result to the transcript and active session before memory is changed further.
    pub fn commit_compacted_context(&self, retained: &[Msg], summary: &str) -> Result<(), String> {
        let mut transcript = self.transcript.lock().unwrap();
        let mut active = self.active.lock().unwrap();
        if let Some(transcript) = transcript.as_mut() {
            transcript.compact_context(&mut active, retained, summary).map_err(|error| error.to_string())?;
            active.persisted_messages = retained.len();
        }
        active.messages = retained.to_vec();
        active.summary = Some(summary.to_owned());
        active.previous_response_id = None;
        Ok(())
    }

    pub fn set_active_project(&self, project_id: String) -> Result<(), String> {
        self.active.lock().unwrap().project_id = Some(project_id.clone());
        self.switch_project(Some(project_id));
        self.persist().map_or(Ok(()), Err)
    }

    pub fn attach_storage(
        &self,
        root: &Path,
        session_id: &str,
        model: &str,
        project_id: Option<&str>,
    ) -> Result<(), String> {
        let opened =
            Transcript::open_or_create(root, session_id, Some(model), None).map_err(|error| error.to_string())?;
        let mut active = self.active.lock().unwrap();
        active.session_id = session_id.to_owned();
        active.model = model.to_owned();
        active.project_id = project_id.map(str::to_owned);
        *self.project.lock().unwrap() = active.project_id.clone();
        *self.transcript.lock().unwrap() = Some(opened);
        Ok(())
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sanitize_model_item(item: &mut Item) {
    match item {
        Item::AgentMessage(message) => hide_completion_markers(&mut message.text),
        Item::Reasoning(reasoning) => hide_completion_markers(&mut reasoning.text),
        _ => {}
    }
}

fn sanitize_session(session: &mut Session) {
    session.items.iter_mut().for_each(sanitize_model_item);
    for message in session.messages.iter_mut().filter(|message| message.role == "assistant") {
        hide_completion_markers(&mut message.content);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use baudet_core::{AgentMessageItem, ItemStatus};

    fn agent_item(id: &str, text: &str) -> Item {
        Item::AgentMessage(AgentMessageItem {
            created_at_ms: None,
            item_id: id.into(),
            text: text.into(),
            status: ItemStatus::Completed,
        })
    }

    #[test]
    fn given_a_persisted_session_when_opening_it_then_messages_and_server_session_are_restored() {
        let root = tempfile::tempdir().unwrap();
        let writer = SessionManager::new();
        let (transcript, session) = writer.open_store(root.path(), "s-1", "model-a", Some("p-1")).unwrap();
        let (project, _) = writer.switch_to(transcript, session);
        assert_eq!(project.as_deref(), Some("p-1"));
        {
            let mut active = writer.active();
            active.messages.push(Msg::user("vraag"));
            active.messages.push(Msg::assistant("antwoord"));
            active.previous_response_id = Some("resp_1".into());
        }
        assert_eq!(writer.persist(), None);

        let reader = SessionManager::new();
        let items = reader.open_session(root.path(), "s-1", "model-a", None).unwrap();
        assert!(items.is_empty());
        assert_eq!(reader.project().as_deref(), Some("p-1"));
        assert_eq!(reader.session_id(), "s-1");
        let active = reader.active();
        assert_eq!(active.messages, vec![Msg::user("vraag"), Msg::assistant("antwoord")]);
        assert_eq!(active.previous_response_id.as_deref(), Some("resp_1"));
    }

    #[test]
    fn given_an_active_session_when_switching_to_another_transcript_then_storage_and_project_follow_the_switch() {
        let root = tempfile::tempdir().unwrap();
        let manager = SessionManager::new();
        let (first, first_session) = manager.open_store(root.path(), "s-1", "model-a", Some("p-1")).unwrap();
        manager.switch_to(first, first_session);
        manager.active().messages.push(Msg::user("oude sessie"));
        assert_eq!(manager.persist(), None);

        let (second, second_session) = manager.open_store(root.path(), "s-2", "model-b", Some("p-2")).unwrap();
        assert_eq!(manager.switch_to(second, second_session).0.as_deref(), Some("p-2"));
        manager.active().messages.push(Msg::user("nieuwe sessie"));
        assert_eq!(manager.persist(), None);

        let reopened_first = SessionManager::new();
        reopened_first.open_session(root.path(), "s-1", "model-a", None).unwrap();
        assert_eq!(reopened_first.active().messages, vec![Msg::user("oude sessie")]);
        let reopened_second = SessionManager::new();
        reopened_second.open_session(root.path(), "s-2", "model-b", None).unwrap();
        assert_eq!(reopened_second.active().messages, vec![Msg::user("nieuwe sessie")]);
    }

    #[test]
    fn given_more_items_than_the_initial_window_when_loading_older_pages_then_rows_are_prepended_without_duplicates() {
        let root = tempfile::tempdir().unwrap();
        let writer = SessionManager::new();
        let (transcript, session) = writer.open_store(root.path(), "s-long", "model-a", None).unwrap();
        writer.switch_to(transcript, session);
        {
            let mut active = writer.active();
            for index in 1..=15 {
                active.items.push(agent_item(&format!("tu_{index}/msg"), &format!("regel {index}")));
            }
        }
        assert_eq!(writer.persist(), None);

        let reader = SessionManager::new();
        reader.open_session(root.path(), "s-long", "model-a", None).unwrap();
        let (has_more, cursor, shown) = reader.paging();
        assert!(has_more);
        let cursor = cursor.unwrap();
        assert_eq!(shown, baudet_store::repository::page::INITIAL as u64);

        let (older, older_seq) = reader.older_window(cursor).unwrap();
        let rows = reader.prepend_older(older.clone(), older_seq);
        assert_eq!(rows.len(), 15 - baudet_store::repository::page::INITIAL);
        // Rows are newest first so that prepending them one by one keeps chronological order.
        assert_eq!(rows.first().unwrap().item_id(), "tu_5/msg");
        assert_eq!(rows.last().unwrap().item_id(), "tu_1/msg");
        assert_eq!(reader.active().items.len(), 15);
        assert_eq!(reader.transcript_len().0, 15);
        assert!(reader.prepend_older(older, older_seq).is_empty());
        assert_eq!(reader.active().items.len(), 15);
    }

    #[test]
    fn given_a_compacted_context_when_committing_it_then_reopening_keeps_the_summary_and_clears_the_server_session() {
        let root = tempfile::tempdir().unwrap();
        let manager = SessionManager::new();
        let (transcript, session) = manager.open_store(root.path(), "s-compact", "model-a", None).unwrap();
        manager.switch_to(transcript, session);
        {
            let mut active = manager.active();
            active.messages = vec![Msg::user("oud"), Msg::assistant("samengevat")];
            active.previous_response_id = Some("resp_oud".into());
        }
        let retained = [Msg::user("oud"), Msg::assistant("samengevat")];
        manager.commit_compacted_context(&retained, "korte samenvatting").unwrap();
        assert_eq!(manager.persist(), None);

        let reader = SessionManager::new();
        reader.open_session(root.path(), "s-compact", "model-a", None).unwrap();
        let active = reader.active();
        assert_eq!(active.messages, retained);
        assert_eq!(active.summary.as_deref(), Some("korte samenvatting"));
        assert_eq!(active.previous_response_id, None);
    }

    #[test]
    fn given_a_session_with_trailing_markers_when_adopting_it_then_items_and_messages_are_sanitized() {
        let manager = SessionManager::new();
        let mut session = Session::new("s-markers", "model-a");
        session.items.push(agent_item("tu_1/msg", "antwoord [[BAUDET_DONE]]\n"));
        session.messages.push(Msg::assistant("antwoord [[BAUDET_DONE]]"));

        let items = manager.adopt(session);
        assert_eq!(items.len(), 1);
        let active = manager.active();
        assert_eq!(active.items[0].item_id(), "tu_1/msg");
        let Item::AgentMessage(message) = &active.items[0] else { panic!("verwacht een agentbericht") };
        assert_eq!(message.text, "antwoord");
        assert_eq!(active.messages[0].content, "antwoord");
    }
}
