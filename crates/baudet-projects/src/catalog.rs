use crate::ids::new_project_id;
use crate::project::Project;
use baudet_core::Msg;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct Catalog {
    shared: Arc<Mutex<State>>,
}

#[derive(Debug)]
struct State {
    path: PathBuf,
    data: Data,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct Data {
    #[serde(default)]
    version: u8,
    #[serde(default)]
    projects: Vec<Project>,
    #[serde(default)]
    sessions: Vec<SessionRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub last_seq: i32,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub title: String,
    pub last_seq: i32,
    pub updated_at: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("catalogus {path}: {message}")]
    NotFound { path: String, message: String },
    #[error("kan catalogus niet lezen: {0}")]
    Io(#[from] std::io::Error),
    #[error("catalogus is niet leesbaar als JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("conversation removed from the catalogue, but file cleanup failed: {0}")]
    SessionCleanup(std::io::Error),
}

impl Catalog {
    pub fn open_default() -> Result<Catalog, CatalogError> {
        Self::open(&baudet_store::data_dir())
    }

    pub fn open(directory: &Path) -> Result<Catalog, CatalogError> {
        let path = directory.join("projects.json");
        let data = read_data(&path)?;
        Ok(Catalog { shared: Arc::new(Mutex::new(State { path, data })) })
    }

    pub fn list_projects(&self) -> Vec<Project> {
        let state = self.lock();
        let mut projects = state.data.projects.clone();
        projects.sort_by(|left, right| {
            (left.archived, left.created_at, &left.id).cmp(&(right.archived, right.created_at, &right.id))
        });
        projects
    }

    pub fn create_project(&self, name: &str) -> Result<Project, CatalogError> {
        let project = Project::new(new_project_id(), name, now_millis());
        let (mut state, _file_lock) = self.lock_for_write()?;
        state.data.projects.push(project.clone());
        self.write(&mut state)?;
        Ok(project)
    }

    pub fn update_workspace_access(
        &self,
        folder: &Path,
        expected: Option<&Project>,
        name: &str,
        permissions: i32,
        session_id: &str,
    ) -> Result<Project, CatalogError> {
        let folder = folder.canonicalize()?;
        let path = folder.to_str().filter(|_| folder.is_dir()).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "expected a valid workspace directory")
        })?;
        let (mut state, _file_lock) = self.lock_for_write()?;
        let mut matches = state.data.projects.iter_mut().filter(|project| {
            project.folder_path.as_ref().and_then(|path| Path::new(path).canonicalize().ok()).as_ref() == Some(&folder)
        });
        let existing = matches.next();
        if matches.next().is_some() {
            return Err(std::io::Error::other("Multiple Baudet projects link this workspace").into());
        }
        let bits = crate::Permissions::normalize(permissions);
        let project = match (existing, expected) {
            (Some(project), Some(expected))
                if !project.archived && project.id == expected.id && project.permissions == expected.permissions =>
            {
                project.permissions = bits;
                if !project.is_granted(crate::FolderPermission::Execute) {
                    project.codex_mode = false;
                }
                project.clone()
            }
            (None, None) => {
                let mut project = Project::new(new_project_id(), name, now_millis());
                project.folder_path = Some(path.to_owned());
                project.permissions = bits;
                state.data.projects.push(project.clone());
                project
            }
            _ => return Err(std::io::Error::other("Workspace project changed. Run /project-access again.").into()),
        };
        if let Some(session) = state.data.sessions.iter_mut().find(|session| session.id == session_id) {
            session.project_id = Some(project.id.clone());
        }
        self.write(&mut state)?;
        Ok(project)
    }

    pub fn rename_project(&self, id: &str, name: &str) -> Result<(), CatalogError> {
        let (mut state, _file_lock) = self.lock_for_write()?;
        let project = Self::project_mut(&mut state.data, id)?;
        project.name = name.trim().to_owned();
        self.write(&mut state)
    }

    // Changing the linked folder replaces its permission grant as one update.
    pub fn set_folder(&self, id: &str, path: Option<&str>, permissions: i32) -> Result<(), CatalogError> {
        let (mut state, _file_lock) = self.lock_for_write()?;
        let project = Self::project_mut(&mut state.data, id)?;
        let folder = path.map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned);
        if project.folder_path != folder {
            project.agent_instructions = false;
            project.codex_mode = false;
        }
        project.folder_path = folder;
        project.permissions = crate::permissions::Permissions::normalize(permissions);
        if !project.is_granted(crate::FolderPermission::Execute) {
            project.codex_mode = false;
        }
        if !project.codex_mode_enabled() {
            project.trust_elevated = false;
        }
        if !project.can_load_agent_instructions() {
            project.agent_instructions = false;
        }
        self.write(&mut state)
    }

    pub fn set_codex_mode(&self, id: &str, enabled: bool) -> Result<(), CatalogError> {
        let (mut state, _file_lock) = self.lock_for_write()?;
        let project = Self::project_mut(&mut state.data, id)?;
        let was_enabled = project.codex_mode;
        let was_trusted = project.trust_elevated;
        project.codex_mode = enabled && project.can_enable_codex_mode();
        if !project.codex_mode_enabled() {
            project.trust_elevated = false;
        }
        let result = self.write(&mut state);
        if enabled && result.is_err() {
            let project = Self::project_mut(&mut state.data, id)?;
            project.codex_mode = was_enabled;
            project.trust_elevated = was_trusted;
        }
        result
    }

    // Trust follows Codex mode: it can only be on while Codex mode is on.
    pub fn set_trust_elevated(&self, id: &str, enabled: bool) -> Result<(), CatalogError> {
        let (mut state, _file_lock) = self.lock_for_write()?;
        let project = Self::project_mut(&mut state.data, id)?;
        let was_enabled = project.trust_elevated;
        project.trust_elevated = enabled && project.codex_mode_enabled();
        let result = self.write(&mut state);
        if enabled && result.is_err() {
            Self::project_mut(&mut state.data, id)?.trust_elevated = was_enabled;
        }
        result
    }

    pub fn set_agent_instructions(&self, id: &str, enabled: bool) -> Result<(), CatalogError> {
        let (mut state, _file_lock) = self.lock_for_write()?;
        let project = Self::project_mut(&mut state.data, id)?;
        project.agent_instructions = enabled && project.can_load_agent_instructions();
        self.write(&mut state)
    }

    pub fn set_archived(&self, id: &str, archived: bool) -> Result<(), CatalogError> {
        let (mut state, _file_lock) = self.lock_for_write()?;
        Self::project_mut(&mut state.data, id)?.archived = archived;
        self.write(&mut state)
    }

    pub fn delete_project(&self, id: &str) -> Result<(), CatalogError> {
        let (mut state, _file_lock) = self.lock_for_write()?;
        if Self::project_mut(&mut state.data, id).is_err() {
            return Err(CatalogError::NotFound {
                path: state.path.display().to_string(),
                message: format!("project {id} bestaat niet"),
            });
        }
        state.data.projects.retain(|project| project.id != id);
        state.data.sessions.retain(|session| session.project_id.as_deref() != Some(id));
        self.write(&mut state)
    }

    pub fn upsert_session(
        &self,
        id: &str,
        model: Option<&str>,
        project_id: Option<&str>,
        last_seq: i32,
    ) -> Result<(), CatalogError> {
        self.save_session(id, model, project_id, last_seq, None)
    }

    pub fn save_acp_session(
        &self,
        id: &str,
        model: &str,
        project_id: Option<&str>,
        last_seq: i32,
        initial_title: String,
    ) -> Result<(), CatalogError> {
        self.save_session(id, Some(model), project_id, last_seq, Some(initial_title))
    }

    fn save_session(
        &self,
        id: &str,
        model: Option<&str>,
        project_id: Option<&str>,
        last_seq: i32,
        initial_title: Option<String>,
    ) -> Result<(), CatalogError> {
        let (mut state, _file_lock) = self.lock_for_write()?;
        let existing = state.data.sessions.iter().position(|session| session.id == id);
        if let Some(index) = existing {
            let session = &mut state.data.sessions[index];
            if let Some(project_id) = project_id.filter(|_| initial_title.is_none()) {
                session.project_id = Some(project_id.to_owned());
            }
            if let Some(model) = model {
                session.model = Some(model.to_owned());
            }
            session.last_seq = last_seq;
        } else {
            let project_id = project_id
                .filter(|id| initial_title.is_none() || state.data.projects.iter().any(|project| project.id == *id));
            state.data.sessions.push(SessionRecord {
                id: id.to_owned(),
                project_id: project_id.map(str::to_owned),
                title: initial_title,
                model: model.map(str::to_owned),
                last_seq,
                updated_at: now_millis(),
            });
        }
        state.data.sessions.sort_by(|left, right| left.id.cmp(&right.id));
        self.write(&mut state)
    }

    pub fn update_session_progress(&self, id: &str, model: &str, last_seq: i32) -> Result<(), CatalogError> {
        let (mut state, _file_lock) = self.lock_for_write()?;
        let session = Self::session_mut(&mut state.data, id)?;
        session.model = Some(model.to_owned());
        session.last_seq = last_seq;
        self.write(&mut state)
    }

    pub fn rename_session(&self, id: &str, title: &str) -> Result<(), CatalogError> {
        let (mut state, _file_lock) = self.lock_for_write()?;
        let session = Self::session_mut(&mut state.data, id)?;
        let title = title.trim();
        session.title = (!title.is_empty()).then(|| title.to_owned());
        session.updated_at = now_millis();
        self.write(&mut state)
    }

    pub fn delete_session(&self, id: &str, rollout_root: &Path) -> Result<(), CatalogError> {
        let (mut state, _file_lock) = self.lock_for_write()?;
        let index =
            state.data.sessions.iter().position(|session| session.id == id).ok_or_else(|| CatalogError::NotFound {
                path: state.path.display().to_string(),
                message: format!("sessie {id} bestaat niet"),
            })?;
        let staged = baudet_store::Rollout::stage_deletion(rollout_root, id)?;
        let record = state.data.sessions.remove(index);
        if let Err(error) = self.write(&mut state) {
            state.data.sessions.insert(index, record);
            if let Some(staged) = staged {
                staged.restore().map_err(|rollback| {
                    std::io::Error::other(format!("{error}; could not restore conversation files: {rollback}"))
                })?;
            }
            return Err(error);
        }
        if let Some(staged) = staged {
            staged.finish().map_err(CatalogError::SessionCleanup)?;
        }
        Ok(())
    }

    pub fn sessions_in(&self, project_id: Option<&str>) -> Vec<SessionSummary> {
        let state = self.lock();
        let mut sessions = state
            .data
            .sessions
            .iter()
            .filter(|session| session.project_id.as_deref() == project_id)
            .cloned()
            .collect::<Vec<_>>();
        sessions.sort_by(|left, right| right.updated_at.cmp(&left.updated_at).then_with(|| right.id.cmp(&left.id)));
        sessions
            .into_iter()
            .map(|session| SessionSummary {
                title: session
                    .title
                    .clone()
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or_else(|| session.id.clone()),
                id: session.id,
                last_seq: session.last_seq,
                updated_at: session.updated_at,
            })
            .collect()
    }

    pub fn project(&self, id: &str) -> Option<Project> {
        let state = self.lock();
        state.data.projects.iter().find(|project| project.id == id).cloned()
    }

    pub fn project_of_session(&self, session_id: &str) -> Option<String> {
        self.session_assignment(session_id).flatten()
    }

    pub fn session_assignment(&self, session_id: &str) -> Option<Option<String>> {
        self.lock()
            .data
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .map(|session| session.project_id.clone())
    }

    pub fn derived_title(first_user_message: Option<&Msg>, fallback_id: &str) -> String {
        let line = first_user_message
            .filter(|message| message.role == "user")
            .and_then(|message| message.content.trim().lines().map(str::trim).find(|line| !line.is_empty()));
        match line {
            Some(line) if line.chars().count() <= 48 => line.to_owned(),
            Some(line) => format!("{}…", line.chars().take(47).collect::<String>()),
            None => fallback_id.to_owned(),
        }
    }

    pub fn refresh(&self) -> Result<(), CatalogError> {
        let mut state = self.lock();
        state.data = read_data(&state.path)?;
        Ok(())
    }

    fn lock_for_write(&self) -> Result<(std::sync::MutexGuard<'_, State>, File), CatalogError> {
        let mut state = self.lock();
        let lock_path = state.path.with_extension("lock");
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(lock_path)?;
        lock.lock()?;
        state.data = read_data(&state.path)?;
        Ok((state, lock))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn project_mut<'a>(data: &'a mut Data, id: &str) -> Result<&'a mut Project, CatalogError> {
        data.projects.iter_mut().find(|project| project.id == id).ok_or_else(|| CatalogError::NotFound {
            path: String::new(),
            message: format!("project {id} bestaat niet"),
        })
    }

    fn session_mut<'a>(data: &'a mut Data, id: &str) -> Result<&'a mut SessionRecord, CatalogError> {
        data.sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or_else(|| CatalogError::NotFound { path: String::new(), message: format!("sessie {id} bestaat niet") })
    }

    fn write(&self, state: &mut State) -> Result<(), CatalogError> {
        state.data.version = 1;
        let bytes = serde_json::to_vec_pretty(&state.data)?;
        write_atomic(&state.path, &bytes)?;
        Ok(())
    }
}

fn read_data(path: &Path) -> Result<Data, CatalogError> {
    match fs::read(path) {
        Ok(bytes) if !bytes.is_empty() => Ok(serde_json::from_slice(&bytes)?),
        Ok(_) => Ok(Data::default()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Data::default()),
        Err(error) => Err(error.into()),
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), CatalogError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let temporary =
        parent.join(format!(".{}.{}.tmp", path.file_name().unwrap_or_default().to_string_lossy(), now_millis()));
    let result = (|| -> Result<(), CatalogError> {
        let mut file: File = OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        file.write_all(bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn now_millis() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as i64).unwrap_or_default()
}
