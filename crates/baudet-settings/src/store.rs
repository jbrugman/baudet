use crate::config::Settings;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub enum ReadOutcome {
    Loaded(Settings),
    Absent(Settings),
    Ignored { settings: Settings, reason: String, preserved: PathBuf },
}

impl ReadOutcome {
    pub fn settings(&self) -> &Settings {
        match self {
            ReadOutcome::Loaded(s) | ReadOutcome::Absent(s) | ReadOutcome::Ignored { settings: s, .. } => s,
        }
    }

    pub fn problem(&self) -> Option<(&str, &Path)> {
        match self {
            ReadOutcome::Ignored { reason, preserved, .. } => Some((reason.as_str(), preserved.as_path())),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SettingsFile {
    path: PathBuf,
}

impl SettingsFile {
    pub fn default_location() -> SettingsFile {
        SettingsFile { path: baudet_store::data_dir().join("settings.json") }
    }

    pub fn at(path: impl Into<PathBuf>) -> SettingsFile {
        SettingsFile { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read(&self) -> ReadOutcome {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return ReadOutcome::Absent(Settings::default())
            }
            Err(error) => {
                return ReadOutcome::Ignored {
                    settings: Settings::default(),
                    reason: format!("could not read {}: {error}", self.path.display()),
                    preserved: self.path.clone(),
                }
            }
        };
        if text.trim().is_empty() {
            return ReadOutcome::Absent(Settings::default());
        }
        match serde_json::from_str::<Settings>(&text) {
            Ok(settings) => ReadOutcome::Loaded(settings),
            Err(error) => ReadOutcome::Ignored {
                settings: Settings::default(),
                reason: format!("{} is not readable as settings: {error}", self.path.display()),
                preserved: self.path.clone(),
            },
        }
    }

    // Keep the original file when it could not be parsed.
    pub fn write(&self, settings: &Settings) -> Result<(), WriteError> {
        if let Some(reason) = self.refusal_reason() {
            return Err(WriteError::WouldDiscard { path: self.path.clone(), reason });
        }
        let parent = self.path.parent().filter(|p| !p.as_os_str().is_empty());
        if let Some(parent) = parent {
            std::fs::create_dir_all(parent)
                .map_err(|e| WriteError::Io { path: self.path.clone(), detail: e.to_string() })?;
        }
        let body = serde_json::to_string_pretty(settings)
            .map_err(|e| WriteError::Io { path: self.path.clone(), detail: e.to_string() })?
            + "\n";
        baudet_store::private_file::replace(&self.path, |file| file.write_all(body.as_bytes()))
            .map_err(|error| WriteError::Io { path: self.path.clone(), detail: error.to_string() })
    }

    fn refusal_reason(&self) -> Option<String> {
        match self.read() {
            ReadOutcome::Ignored { reason, .. } => Some(reason),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WriteError {
    #[error("could not write {path}: {detail}")]
    Io { path: PathBuf, detail: String },
    #[error("refusing to overwrite {path}, which is not readable as settings: {reason}")]
    WouldDiscard { path: PathBuf, reason: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use baudet_i18n::Language;
    use std::collections::BTreeMap;

    #[test]
    fn a_saved_file_reads_back_identical() {
        let dir = tempfile::tempdir().unwrap();
        let file = SettingsFile::at(dir.path().join("settings.json"));
        let settings = Settings {
            base_url: "http://studio:8000/v1".into(),
            model: Some("Qwen3.8-Flash".into()),
            reasoning: Some("high".into()),
            thinking_template: true,
            max_output_tokens: Some(4096),
            api_key: Some("sk-local".into()),
            api_key_env_var: "SOME_OTHER_KEY".into(),
            protocol: Some("chat_completions".into()),
            tool_mode: crate::config::ToolMode::Auto,
            max_tool_iterations: 3,
            temperature: 0.35,
            top_p: Some(0.92),
            max_parallel_turns: 2,
            context_budget_tokens: 24_000,
            context_strategy: crate::config::ContextStrategy::RollingWindow,
            context_keep_recent_messages: 4,
            use_server_session: false,
            use_responses_api: false,
            store_responses: false,
            auto_approve_safe_commands: false,
            show_reasoning: true,
            transcript_wrap: false,
            honesty_footer: false,
            system_prompt: "Regel een.\nRegel twee.".into(),
            trusted_commands: vec!["git diff".into(), "mvn".into()],
            mcp_servers: Vec::new(),
            mcp_allow_servers: Vec::new(),
            auto_allow_commands: vec!["cargo test".into()],
            learned_context_window: 32_768,
            learned_context_key: "http://studio:8000/v1|Qwen3.8-Flash".into(),
            learned_context_windows: [("http://studio:8000/v1|other-model".into(), 8192)].into(),
            listed_context_windows: [("http://studio:8000/v1|listed-model".into(), 1_048_576)].into(),
            left_divider: 301,
            right_divider: 745,
            right_panel_width: 320,
            diff_window_size: Some([720.0, 460.0]),
            files_divider: 214,
            composer_height: 166,
            thinking_height: 82,
            language: Language::Nl,
            speech_locale: Some("nl-NL".into()),
            appearance: crate::config::Appearance::Dark,
            zoom_factor: 1.2,
            sidebar_open: BTreeMap::new(),
        };
        file.write(&settings).unwrap();
        assert_eq!(file.read().settings(), &settings);
    }

    #[test]
    fn a_missing_file_is_an_absent_start_and_not_a_problem() {
        let dir = tempfile::tempdir().unwrap();
        let file = SettingsFile::at(dir.path().join("nested").join("settings.json"));
        let outcome = file.read();
        assert_eq!(outcome.problem().map(|(reason, _)| reason), None);
        assert!(matches!(outcome, ReadOutcome::Absent(_)));
        assert_eq!(outcome.settings(), &Settings::default());
        file.write(&Settings::default()).unwrap();
        assert!(file.path().exists());
    }

    #[test]
    fn an_untouched_empty_file_is_not_damage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "\n").unwrap();
        assert_eq!(SettingsFile::at(path).read().problem().map(|(reason, _)| reason), None);
    }

    #[test]
    fn a_corrupt_file_is_kept_and_a_save_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ half a file").unwrap();
        let file = SettingsFile::at(&path);

        let outcome = file.read();
        let (reason, preserved) = outcome.problem().expect("a person must be told, not reset");
        assert!(reason.contains("not readable as settings"), "{reason}");
        assert_eq!(preserved, path, "the message has to name the file that still holds the bytes");
        assert_eq!(outcome.settings(), &Settings::default());
        let Err(WriteError::WouldDiscard { .. }) = file.write(&Settings::default()) else {
            panic!("a save over an unreadable file must be refused");
        };
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ half a file");
    }

    #[test]
    fn a_save_survives_a_crash_shape_by_leaving_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = SettingsFile::at(dir.path().join("settings.json"));
        file.write(&Settings::default()).unwrap();
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftovers, vec!["settings.json".to_string()], "the sibling temp must be renamed away");
    }

    #[cfg(unix)]
    #[test]
    fn a_file_holding_a_credential_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = SettingsFile::at(dir.path().join("settings.json"));
        file.write(&Settings { api_key: Some("sk-secret".into()), ..Default::default() }).unwrap();
        let mode = std::fs::metadata(file.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "a credential file must not be group or world readable");
    }

    #[test]
    fn given_concurrent_settings_saves_when_both_finish_then_the_file_contains_one_complete_save() {
        let dir = tempfile::tempdir().unwrap();
        let file = SettingsFile::at(dir.path().join("settings.json"));
        let start = std::sync::Barrier::new(2);
        let first = Settings { model: Some("first".repeat(8192)), ..Settings::default() };
        let second = Settings { model: Some("second".repeat(8192)), ..Settings::default() };
        std::thread::scope(|scope| {
            let one = scope.spawn(|| {
                start.wait();
                file.write(&first)
            });
            let two = scope.spawn(|| {
                start.wait();
                file.write(&second)
            });
            one.join().unwrap().unwrap();
            two.join().unwrap().unwrap();
        });

        let actual = file.read();
        assert!(actual == ReadOutcome::Loaded(first) || actual == ReadOutcome::Loaded(second));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
