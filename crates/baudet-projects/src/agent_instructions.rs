//! Load explicitly enabled project guidance through the linked folder capability.

use crate::Project;
use cap_std::{ambient_authority, fs::Dir};
use serde::Deserialize;
use std::{fmt::Write as _, io::Read, path::Path};

const MAX_DOCUMENT_BYTES: usize = 32 * 1024;
const ROOT_SKILL_ID: &str = "project";
const SKILL_ROOTS: [(&str, &str); 2] = [("codex", ".agents/skills"), ("claude", ".claude/skills")];

#[derive(Debug, Deserialize)]
struct Metadata {
    name: String,
    description: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Skill {
    pub id: String,
    pub name: String,
    pub description: String,
}

pub struct AgentInstructions {
    root: Dir,
}

pub fn split_invocation(input: &str) -> (Option<&str>, &str) {
    let (first, draft) = input.split_once('\n').unwrap_or((input, ""));
    match first.strip_prefix("/skill ").map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => (Some(id), draft),
        None => (None, input),
    }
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
        let metadata = self.root.metadata(path).ok()?;
        if !metadata.is_file() || metadata.len() > MAX_DOCUMENT_BYTES as u64 {
            return None;
        }
        let mut text = String::new();
        self.root.open(path).ok()?.take(MAX_DOCUMENT_BYTES as u64 + 1).read_to_string(&mut text).ok()?;
        (text.len() <= MAX_DOCUMENT_BYTES && !text.trim().is_empty()).then_some(text)
    }

    fn project_documents(&self) -> Vec<(&'static str, String)> {
        [
            self.read(Path::new("AGENTS.override.md"))
                .map(|text| ("AGENTS.override.md", text))
                .or_else(|| self.read(Path::new("AGENTS.md")).map(|text| ("AGENTS.md", text))),
            self.read(Path::new("CLAUDE.md")).map(|text| ("CLAUDE.md", text)),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    pub fn project_sources(&self) -> Vec<&'static str> {
        self.project_documents().into_iter().map(|(path, _)| path).collect()
    }

    fn skill(&self, source: &str, folder: &str, name: &str) -> Option<(Skill, String)> {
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
        let skill = Skill { id: format!("{source}/{name}"), name: metadata.name, description: description.into() };
        Some((skill, body.to_owned()))
    }

    fn root_skill(&self) -> Option<(Skill, String)> {
        let text = self.read(Path::new("SKILL.md"))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let (name, description, body) = match skill_frontmatter(text) {
            Some((metadata, body)) => (metadata.name, metadata.description, body),
            None => ("SKILL.md".into(), String::new(), text),
        };
        let skill = Skill { id: ROOT_SKILL_ID.into(), name, description };
        Some((skill, body.to_owned()))
    }

    pub fn skills(&self) -> Vec<Skill> {
        let mut skills: Vec<_> = self.root_skill().into_iter().map(|(skill, _)| skill).collect();
        for (source, folder) in SKILL_ROOTS {
            let Ok(entries) = self.root.read_dir(folder) else { continue };
            for entry in entries.flatten() {
                if let Some((skill, _)) = entry.file_name().to_str().and_then(|name| self.skill(source, folder, name)) {
                    skills.push(skill);
                }
            }
        }
        skills.sort_unstable_by(|left, right| left.id.cmp(&right.id));
        skills
    }

    pub fn append_to_prompt(&self, prompt: &str, selected_skill: Option<&str>) -> Result<String, String> {
        let mut prompt = prompt.to_owned();
        let documents = self.project_documents();
        if !documents.is_empty() || selected_skill.is_some() {
            prompt.push_str("\n\nThe project guidance below applies within the user's request and the app's existing permissions and approval rules.");
        }
        for (path, text) in documents {
            let _ = write!(prompt, "\n\n## Project guidance ({path})\n\n{text}");
        }
        if let Some(id) = selected_skill {
            if id == ROOT_SKILL_ID {
                let (_, body) = self.root_skill().ok_or_else(|| format!("Project skill unavailable: {id}"))?;
                let _ = write!(
                    prompt,
                    "\n\n## Selected project skill (SKILL.md)\n\nResolve the skill's relative paths from the project root.\n\n{body}",
                );
                return Ok(prompt);
            }
            let (source, name) = id.split_once('/').ok_or_else(|| format!("Unknown project skill: {id}"))?;
            let (_, folder) = SKILL_ROOTS
                .into_iter()
                .find(|(candidate, _)| *candidate == source)
                .ok_or_else(|| format!("Unknown project skill: {id}"))?;
            let (_, body) =
                self.skill(source, folder, name).ok_or_else(|| format!("Project skill unavailable: {id}"))?;
            let _ = write!(
                prompt,
                "\n\n## Selected project skill ({folder}/{name}/SKILL.md)\n\nResolve the skill's relative paths from `{folder}/{name}/`.\n\n{body}",
            );
        }
        Ok(prompt)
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
    fn given_a_plain_root_skill_when_it_is_selected_then_baudet_loads_it_for_that_turn() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("SKILL.md"), "# Festival workflow\nUse the project brief.\n").unwrap();
        let mut project = project_at(&dir);
        project.agent_instructions = true;
        let instructions = AgentInstructions::open(&project).unwrap();
        let skills = instructions.skills();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].id, "project");
        assert_eq!(skills[0].name, "SKILL.md");
        let (selected, _) = split_invocation("/skill project\nReview the plan");
        let prompt = instructions.append_to_prompt("Base instructions", selected).unwrap();
        assert!(prompt.contains("## Selected project skill (SKILL.md)"));
        assert!(prompt.contains("Use the project brief."));
        assert_eq!(instructions.append_to_prompt("Base instructions", None).unwrap(), "Base instructions");
    }

    #[test]
    fn given_a_root_skill_with_frontmatter_when_discovered_then_its_metadata_is_shown() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("SKILL.md"),
            "---\r\nname: festival-check\r\ndescription: Review the festival plan.\r\n---\r\nCheck the plan.\r\n",
        )
        .unwrap();
        let mut project = project_at(&dir);
        project.agent_instructions = true;
        let instructions = AgentInstructions::open(&project).unwrap();
        let skills = instructions.skills();
        assert_eq!(skills[0].name, "festival-check");
        assert_eq!(skills[0].description, "Review the festival plan.");
        let prompt = instructions.append_to_prompt("", Some("project")).unwrap();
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
        let prompt = instructions.append_to_prompt("System instruction", None).unwrap();
        assert!(prompt.starts_with("System instruction"));
        assert!(prompt.contains("Override guidance"));
        assert!(prompt.contains("Claude guidance"));
        assert!(!prompt.contains("Default guidance"));
    }

    #[test]
    fn given_discovered_skills_when_one_is_selected_then_only_that_body_enters_the_prompt() {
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
        let skills = instructions.skills();
        assert_eq!(skills.iter().map(|skill| skill.id.as_str()).collect::<Vec<_>>(), ["claude/review", "codex/review"]);
        assert_eq!(skills[0].description, "Review the changes.");
        let (selected, draft) = split_invocation("/skill codex/review\nReview this change");
        assert_eq!(draft, "Review this change");
        let prompt = instructions.append_to_prompt("", selected).unwrap();
        assert!(prompt.contains("Codex review workflow"));
        assert!(!prompt.contains("Claude review workflow"));
        assert!(!instructions.append_to_prompt("", None).unwrap().contains("review workflow"));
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
        assert!(instructions.project_sources().is_empty());
        assert!(instructions.skills().is_empty());
        assert!(instructions.append_to_prompt("", Some("codex/private")).is_err());
        assert!(instructions.append_to_prompt("", Some("codex/../outside")).is_err());
    }
}
