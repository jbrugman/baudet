use crate::permissions::{FolderPermission, Permissions};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_path: Option<String>,
    #[serde(default, deserialize_with = "read_permissions")]
    pub permissions: i32,
    #[serde(default)]
    pub agent_instructions: bool,
    #[serde(default)]
    pub codex_mode: bool,
    /// Opt-in per project: with it on, an elevated command runs without asking again. Off by
    /// default, so every elevated call still needs an explicit approval.
    #[serde(default)]
    pub trust_elevated: bool,
    #[serde(default)]
    pub archived: bool,
    pub created_at: i64,
}

fn read_permissions<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<i32, D::Error> {
    i32::deserialize(deserializer).map(Permissions::normalize)
}

impl Project {
    pub fn new(id: String, name: impl Into<String>, created_at: i64) -> Self {
        Self {
            id,
            name: name.into().trim().to_owned(),
            folder_path: None,
            permissions: 0,
            agent_instructions: false,
            codex_mode: false,
            trust_elevated: false,
            archived: false,
            created_at,
        }
    }

    pub fn granted(&self) -> Vec<FolderPermission> {
        Permissions::decode(self.permissions)
    }

    pub fn is_granted(&self, permission: FolderPermission) -> bool {
        Permissions::has(self.permissions, permission)
    }

    pub const fn supports_codex_mode() -> bool {
        cfg!(any(target_os = "macos", target_os = "linux", windows))
    }

    pub fn can_enable_codex_mode(&self) -> bool {
        Self::supports_codex_mode()
            && !self.archived
            && self.folder_path.as_ref().is_some_and(|path| !path.trim().is_empty())
            && self.is_granted(FolderPermission::Execute)
    }

    pub fn codex_mode_enabled(&self) -> bool {
        self.codex_mode && self.can_enable_codex_mode()
    }

    pub fn trust_elevated_enabled(&self) -> bool {
        self.trust_elevated && self.codex_mode_enabled()
    }

    pub fn can_load_agent_instructions(&self) -> bool {
        self.folder_path.is_some() && self.is_granted(FolderPermission::Read)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_legacy_project_with_execute_when_loaded_then_codex_mode_is_disabled() {
        let project: Project = serde_json::from_str(
            r#"{"id":"project","name":"Fixture","folder_path":"/tmp/project","permissions":7,"created_at":0}"#,
        )
        .unwrap();
        assert!(project.is_granted(FolderPermission::Execute));
        assert!(!project.codex_mode_enabled());
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn given_two_executable_projects_when_one_enables_codex_mode_then_only_that_project_is_trusted() {
        let root = tempfile::tempdir().unwrap();
        let catalog = crate::Catalog::open(root.path()).unwrap();
        let first = catalog.create_project("First").unwrap();
        let second = catalog.create_project("Second").unwrap();
        let execute = Permissions::encode([FolderPermission::Execute]);
        for project in [&first, &second] {
            catalog.set_folder(&project.id, Some("/tmp/project"), execute).unwrap();
        }

        catalog.set_codex_mode(&first.id, true).unwrap();

        let reopened = crate::Catalog::open(root.path()).unwrap();
        assert!(reopened.project(&first.id).unwrap().codex_mode_enabled());
        assert!(!reopened.project(&second.id).unwrap().codex_mode_enabled());
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn given_a_trusted_project_when_its_folder_or_execute_grant_changes_then_trust_requires_a_new_opt_in() {
        let root = tempfile::tempdir().unwrap();
        let catalog = crate::Catalog::open(root.path()).unwrap();
        let project = catalog.create_project("Fixture").unwrap();
        let execute = Permissions::encode([FolderPermission::Execute]);
        catalog.set_folder(&project.id, Some("/tmp/first"), execute).unwrap();
        catalog.set_codex_mode(&project.id, true).unwrap();
        catalog.set_folder(&project.id, Some("/tmp/second"), execute).unwrap();
        assert!(!catalog.project(&project.id).unwrap().codex_mode_enabled());

        catalog.set_codex_mode(&project.id, true).unwrap();
        catalog.set_folder(&project.id, Some("/tmp/second"), FolderPermission::Read.bit()).unwrap();
        catalog.set_codex_mode(&project.id, true).unwrap();
        catalog.set_folder(&project.id, Some("/tmp/second"), execute).unwrap();
        assert!(!catalog.project(&project.id).unwrap().codex_mode_enabled());
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn given_a_catalog_that_cannot_be_saved_when_enabling_codex_mode_then_the_project_is_not_trusted() {
        let root = tempfile::tempdir().unwrap();
        let catalog = crate::Catalog::open(root.path()).unwrap();
        let project = catalog.create_project("Fixture").unwrap();
        let execute = Permissions::encode([FolderPermission::Execute]);
        catalog.set_folder(&project.id, Some("/tmp/project"), execute).unwrap();
        let path = root.path().join("projects.json");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();

        assert!(catalog.set_codex_mode(&project.id, true).is_err());
        assert!(!catalog.project(&project.id).unwrap().codex_mode_enabled());
    }

    #[test]
    fn given_a_saved_project_with_read_and_execute_when_loaded_then_it_keeps_only_read() {
        let project: Project =
            serde_json::from_str(r#"{"id":"project","name":"Fixture","permissions":5,"created_at":0}"#).unwrap();
        assert_eq!(project.granted(), [FolderPermission::Read]);
        assert_eq!(project.permissions, FolderPermission::Read.bit());
    }
}
