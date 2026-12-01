use crate::paging::ItemWindow;
use crate::records::{SessionDetail, SessionMeta};
use crate::repository::page;
use crate::rollout::Rollout;
use crate::session::Session;
use baudet_core::Item;
use std::path::Path;

#[derive(Debug)]
pub struct Transcript {
    rollout: Rollout,
}

impl Transcript {
    pub fn open_or_create(
        root: &Path,
        session_id: &str,
        model: Option<&str>,
        cwd: Option<&str>,
    ) -> std::io::Result<Transcript> {
        match Rollout::open(root, session_id) {
            Ok(rollout) => Ok(Transcript { rollout }),
            Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
                let mut meta = SessionMeta::new(session_id);
                meta.model = model.map(str::to_owned);
                meta.cwd = cwd.map(str::to_owned);
                Ok(Transcript { rollout: Rollout::create(root, &meta)? })
            }
            Err(error) => Err(error),
        }
    }

    pub fn build(&self, fallback_model: &str) -> std::io::Result<Session> {
        let detail = self.rollout.detail()?;
        let mut session = Session::new(
            self.rollout.session().session_id.clone(),
            detail
                .as_ref()
                .and_then(|d| d.model.clone())
                .or_else(|| self.rollout.session().model.clone())
                .unwrap_or_else(|| fallback_model.to_owned()),
        );
        self.rollout.restore_context(&mut session, detail.as_ref())?;
        session.project_id = detail.as_ref().and_then(|d| d.project_id.clone());
        let window = self.items_window(page::INITIAL, None)?;
        session.items = window.items;
        session.oldest_loaded_seq = if window.has_more_older { window.older_seq } else { None };
        session.persisted_messages = session.messages.len();
        session.persisted_items_tail_id = session.items.last().map(Item::item_id).map(String::from);
        Ok(session)
    }

    pub fn persist(&mut self, session: &mut Session) -> std::io::Result<()> {
        if session.messages.len() > session.persisted_messages {
            for msg in &session.messages[session.persisted_messages..].to_vec() {
                self.rollout.append_msg(msg)?;
            }
            session.persisted_messages = session.messages.len();
        }
        // An older page adds rows before this boundary. Only append rows after it.
        let start =
            session.items.iter().rposition(|row| session.persisted_items_tail_id.as_deref() == Some(row.item_id()));
        let new_items: &[Item] = match start {
            Some(index) => &session.items[index + 1..],
            None => &session.items[..],
        };
        if !new_items.is_empty() {
            for item in new_items {
                self.rollout.append_item(item)?;
            }
            session.persisted_items_tail_id = session.items.last().map(Item::item_id).map(String::from);
        }
        self.rollout.write_detail(&SessionDetail {
            session_id: session.session_id.clone(),
            model: Some(session.model.clone()),
            prev_response_id: session.previous_response_id.clone(),
            seq: session.messages.len() as u64,
            checkpoint_generation: session.checkpoint_generation,
            summary: session.summary.clone(),
            project_id: session.project_id.clone(),
        })?;
        self.rollout.flush()
    }

    pub fn item_count(&self) -> std::io::Result<usize> {
        self.rollout.item_count()
    }

    pub fn compact_context(
        &mut self,
        session: &mut Session,
        messages: &[baudet_core::Msg],
        summary: &str,
    ) -> std::io::Result<()> {
        session.checkpoint_generation = Some(self.rollout.compact_context(messages, summary)?);
        session.previous_response_id = None;
        Ok(())
    }

    pub fn items_window(&self, limit: usize, before_seq: Option<u64>) -> std::io::Result<ItemWindow> {
        let rows = self.rollout.item_rows(Some(limit), before_seq)?;
        Ok(ItemWindow::from_newest_first(rows, limit, |_slot, row| Some(row.1.clone())))
    }

    pub fn message_count(&self) -> std::io::Result<usize> {
        Ok(self.rollout.messages()?.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::Repository;
    use baudet_core::Msg;

    #[test]
    fn given_stale_detail_when_the_checkpoint_changes_with_the_same_summary_and_count_then_both_loaders_replay() {
        let root = tempfile::tempdir().unwrap();
        let mut transcript = Transcript::open_or_create(root.path(), "session", None, None).unwrap();
        let mut session = transcript.build("model").unwrap();
        let old = [Msg::user("old context")];
        transcript.compact_context(&mut session, &old, "same summary").unwrap();
        session.messages = old.to_vec();
        session.persisted_messages = old.len();
        session.summary = Some("same summary".into());
        session.previous_response_id = Some("resp_old".into());
        transcript.persist(&mut session).unwrap();

        let replacement = [Msg::user("replacement context")];
        transcript.compact_context(&mut session, &replacement, "same summary").unwrap();
        // Simulate exit after replacing history but before updating detail.
        drop(transcript);

        let transcript = Transcript::open_or_create(root.path(), "session", None, None).unwrap();
        for reopened in [transcript.build("model"), Repository.build(root.path(), "session", "model")] {
            let reopened = reopened.unwrap();
            assert_eq!(reopened.messages, replacement);
            assert_eq!(reopened.summary.as_deref(), Some("same summary"));
            assert_eq!(reopened.previous_response_id, None);
        }
    }

    #[test]
    fn given_a_compacted_session_when_a_new_response_is_persisted_then_it_is_reused_after_reopening() {
        let root = tempfile::tempdir().unwrap();
        let mut transcript = Transcript::open_or_create(root.path(), "session", None, None).unwrap();
        let mut session = transcript.build("model").unwrap();
        transcript.compact_context(&mut session, &[], "summary").unwrap();
        session.messages.push(Msg::user("new context"));
        session.summary = Some("summary".into());
        session.previous_response_id = Some("resp_new".into());
        transcript.persist(&mut session).unwrap();
        drop(transcript);

        let reopened = Repository.build(root.path(), "session", "model").unwrap();
        assert_eq!(reopened.previous_response_id.as_deref(), Some("resp_new"));
    }
}
