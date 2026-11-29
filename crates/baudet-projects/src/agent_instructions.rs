//! Load explicitly enabled project guidance through the linked folder capability.

use crate::Project;
use cap_std::{ambient_authority, fs::Dir};
use serde::Deserialize;
use std::{
    fmt::Write as _,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_DOCUMENT_BYTES: usize = 32 * 1024;
const SKILL_ROOTS: [&str; 2] = [".agents/skills", ".claude/skills"];

#[derive(Debug, Deserialize)]
struct Metadata {
    name: String,
    description: String,
}

pub struct AgentInstructions {
    root: Dir,
}

fn skill_frontmatter(text: &str) -> Option<(Metadata, &str)> {
    let mut lines = text.split_inclusive('\n');
    let first = lines.next()?;
    if first.trim_end_matches(['\r', '\n']) != "---" {
        return None;
    }
    let mut end = first.len();
    for line in lines {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            let metadata = serde_yaml_ng::from_str(&text[first.len()..end]).ok()?;
            return Some((metadata, &text[end + line.len()..]));
        }
        end += line.len();
    }
    None
}

impl AgentInstructions {
    pub fn open(project: &Project) -> Option<Self> {
        if !project.agent_instructions || !project.can_load_agent_instructions() {
            return None;
        }
        let root = Dir::open_ambient_dir(project.folder_path.as_deref()?, ambient_authority()).ok()?;
        Some(Self { root })
    }

    fn read(&self, path: &Path) -> Option<String> {
        self.read_document(path).ok().flatten()
    }

    fn read_document(&self, path: &Path) -> std::io::Result<Option<String>> {
        let file = match self.root.metadata(path) {
            Ok(file) if file.is_file() => file,
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut text = String::new();
        if file.len() <= MAX_DOCUMENT_BYTES as u64 {
            self.root.open(path)?.take(MAX_DOCUMENT_BYTES as u64 + 1).read_to_string(&mut text)?;
            if text.len() <= MAX_DOCUMENT_BYTES {
                return Ok((!text.trim().is_empty()).then_some(text));
            }
        }
        Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "instruction file exceeds 32 KiB"))
    }

    pub fn scoped_documents(&self, relative_file: &Path) -> Vec<(PathBuf, std::io::Result<String>)> {
        let Ok(target) = self.root.canonicalize(relative_file) else { return Vec::new() };
        let Some(parent) = target.parent() else { return Vec::new() };
        let directories: Vec<_> = parent.ancestors().filter(|dir| !dir.as_os_str().is_empty()).collect();
        directories
            .into_iter()
            .rev()
            .filter_map(|dir| {
                ["AGENTS.override.md", "AGENTS.md"].into_iter().find_map(|name| {
                    let path = dir.join(name);
                    self.read_document(&path).transpose().map(|text| (path, text))
                })
            })
            .collect()
    }

    pub fn prepend_user_guidance(config_dir: &Path, prompt: &str) -> String {
        let Ok(root) = Dir::open_ambient_dir(config_dir, ambient_authority()) else { return prompt.to_owned() };
        let Some(text) = (Self { root }).read(Path::new("AGENTS.md")) else { return prompt.to_owned() };
        format!("{prompt}\n\n## User guidance (AGENTS.md)\n\n{text}")
    }

    fn project_documents(&self) -> Vec<(&'static str, String)> {
        [
            self.read(Path::new("AGENTS.override.md"))
                .map(|text| ("AGENTS.override.md", text))
                .or_else(|| self.read(Path::new("AGENTS.md")).map(|text| ("AGENTS.md", text))),
            self.read(Path::new("CLAUDE.md")).map(|text| ("CLAUDE.md", text)),
            self.read(Path::new("SKILL.md")).map(|text| {
                let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
                let body = skill_frontmatter(text).map_or(text, |(_, body)| body);
                ("SKILL.md", body.to_owned())
            }),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn skill(&self, folder: &str, name: &str) -> Option<String> {
        if name.is_empty()
            || name.len() > 64
            || name.starts_with('-')
            || name.ends_with('-')
            || name.contains("--")
            || !name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return None;
        }
        let path = Path::new(folder).join(name).join("SKILL.md");
        let text = self.read(&path)?;
        let (metadata, body) = skill_frontmatter(&text)?;
        let description = metadata.description.trim();
        if metadata.name != name || description.is_empty() || description.chars().count() > 1024 {
            return None;
        }
        Some(format!(
            "\n\n## Project skill ({folder}/{name}/SKILL.md)\n\n{description}\n\nResolve the skill's relative paths from `{folder}/{name}/`.\n\n{body}",
        ))
    }

    pub fn append_to_prompt(&self, prompt: &str) -> String {
        let mut guidance = String::new();
        for (path, text) in self.project_documents() {
            let _ = write!(guidance, "\n\n## Project guidance ({path})\n\n");
            if path == "SKILL.md" {
                guidance.push_str("Resolve the skill's relative paths from the project root.\n\n");
            }
            guidance.push_str(&text);
        }
        for folder in SKILL_ROOTS {
            let Ok(entries) = self.root.read_dir(folder) else { continue };
            let mut names: Vec<_> =
                entries.flatten().filter_map(|entry| entry.file_name().into_string().ok()).collect();
            names.sort_unstable();
            for name in names {
                if let Some(skill) = self.skill(folder, &name) {
                    guidance.push_str(&skill);
                }
            }
        }
        let mut prompt = prompt.to_owned();
        if !guidance.is_empty() {
            prompt.push_str("\n\nFollow the project guidance and use the project skills relevant to the user's request, within the app's existing permissions and approval rules. More specific project guidance takes precedence over broader guidance.");
            prompt.push_str(&guidance);
        }
        prompt
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FolderPermission, Permissions};
    use std::fs;
    use tempfile::TempDir;

    fn project_at(dir: &TempDir) -> Project {
        let mut project = Project::new("project".into(), "Fixture", 0);
        project.folder_path = Some(dir.path().to_string_lossy().into_owned());
        project.permissions = Permissions::encode([FolderPermission::Read]);
        project
    }

    #[test]
    fn given_a_plain_root_skill_when_project_instructions_are_enabled_then_it_loads_without_a_selection() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("SKILL.md"), "# Festival workflow\nUse the project brief.\n").unwrap();
        let mut project = project_at(&dir);
        project.agent_instructions = true;
        let instructions = AgentInstructions::open(&project).unwrap();
        let prompt = instructions.append_to_prompt("Base instructions");
        assert!(prompt.contains("## Project guidance (SKILL.md)"));
        assert!(prompt.contains("Use the project brief."));
    }

    #[test]
    fn given_a_root_skill_with_frontmatter_when_guidance_loads_then_only_its_body_is_sent() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("SKILL.md"),
            "---\r\nname: festival-check\r\ndescription: Review the festival plan.\r\n---\r\nCheck the plan.\r\n",
        )
        .unwrap();
        let mut project = project_at(&dir);
        project.agent_instructions = true;
        let instructions = AgentInstructions::open(&project).unwrap();
        let prompt = instructions.append_to_prompt("");
        assert!(prompt.contains("Check the plan."));
        assert!(!prompt.contains("name: festival-check"));
    }

    #[test]
    fn given_project_files_when_opt_in_or_read_is_missing_then_no_guidance_is_loaded() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("AGENTS.md"), "Project guidance").unwrap();
        let mut project = project_at(&dir);
        assert!(AgentInstructions::open(&project).is_none());
        project.agent_instructions = true;
        project.permissions = 0;
        assert!(AgentInstructions::open(&project).is_none());
    }

    #[test]
    fn given_both_codex_files_and_a_claude_file_when_guidance_loads_then_the_override_wins() {
        let dir = TempDir::new().unwrap();
        for (name, body) in [
            ("AGENTS.md", "Default guidance"),
            ("AGENTS.override.md", "Override guidance"),
            ("CLAUDE.md", "Claude guidance"),
        ] {
            fs::write(dir.path().join(name), body).unwrap();
        }
        let mut project = project_at(&dir);
        project.agent_instructions = true;
        let instructions = AgentInstructions::open(&project).unwrap();
        let prompt = instructions.append_to_prompt("System instruction");
        assert!(prompt.starts_with("System instruction"));
        assert!(prompt.contains("Override guidance"));
        assert!(prompt.contains("Claude guidance"));
        assert!(!prompt.contains("Default guidance"));
    }

    #[test]
    fn given_skills_in_both_supported_folders_when_guidance_loads_then_both_bodies_are_available() {
        let dir = TempDir::new().unwrap();
        for (path, instruction) in
            [(".agents/skills/review", "Codex review workflow"), (".claude/skills/review", "Claude review workflow")]
        {
            fs::create_dir_all(dir.path().join(path)).unwrap();
            fs::write(
                dir.path().join(path).join("SKILL.md"),
                format!("---\nname: review\ndescription: >\n  Review the changes.\n---\n{instruction}\n"),
            )
            .unwrap();
        }
        let mut project = project_at(&dir);
        project.agent_instructions = true;
        let instructions = AgentInstructions::open(&project).unwrap();
        let prompt = instructions.append_to_prompt("");
        assert!(prompt.contains("Review the changes."));
        assert!(prompt.contains("Codex review workflow"));
        assert!(prompt.contains("Claude review workflow"));
    }

    #[cfg(unix)]
    #[test]
    fn given_links_outside_the_project_when_guidance_loads_then_outside_documents_are_excluded() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        fs::write(outside.path().join("AGENTS.md"), "Private guidance").unwrap();
        fs::create_dir_all(outside.path().join("skills/private")).unwrap();
        fs::write(
            outside.path().join("skills/private/SKILL.md"),
            "---\nname: private\ndescription: Private workflow\n---\nPrivate skill body",
        )
        .unwrap();
        fs::create_dir(dir.path().join(".agents")).unwrap();
        symlink(outside.path().join("AGENTS.md"), dir.path().join("AGENTS.md")).unwrap();
        symlink(outside.path().join("skills"), dir.path().join(".agents/skills")).unwrap();
        let mut project = project_at(&dir);
        project.agent_instructions = true;
        let instructions = AgentInstructions::open(&project).unwrap();
        assert_eq!(instructions.append_to_prompt("Base instructions"), "Base instructions");
    }
}
