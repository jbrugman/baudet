use crate::tool::{Tool, ToolContext, ToolResult};
use cap_std::fs::Dir;
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Component, Path};

const MAX_VISITED: usize = 2_000;
const MAX_RESULTS: usize = 100;
const MAX_FILE_BYTES: u64 = 128 * 1024;
const MAX_DEPTH: usize = 32;

pub struct ProjectFilesTool;

impl Tool for ProjectFilesTool {
    fn name(&self) -> &str {
        "project_files"
    }

    fn description(&self) -> &str {
        "List a directory or recursively search file paths and text for a literal query in the current IDE project.          No attachment is needed. Hidden entries and symbolic links are skipped. Use read_file for full contents."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "directory": {"type": "string", "description": "Project-relative folder, defaults to the project root"},
                "query": {"type": "string", "description": "Case-sensitive literal text to search for. Omit to list the directory."}
            }
        })
    }

    fn execute(&self, args: &Value, ctx: &ToolContext) -> ToolResult {
        let Some(root) = ctx.root.as_deref().filter(|_| ctx.read_granted) else {
            return ToolResult::fail("Project discovery requires a linked folder with Read permission.");
        };
        let path = Path::new(args.get("directory").and_then(Value::as_str).unwrap_or("."));
        if path.components().any(|component| !matches!(component, Component::Normal(_) | Component::CurDir)) {
            return ToolResult::fail("Choose a directory inside the project.");
        }
        let Ok(mut dir) = Dir::open_ambient_dir(root, cap_std::ambient_authority()) else {
            return ToolResult::fail("Could not open the project folder.");
        };
        for component in path.components() {
            if let Component::Normal(name) = component {
                if name.to_string_lossy().starts_with('.')
                    || !dir.symlink_metadata(name).is_ok_and(|metadata| metadata.is_dir())
                {
                    return ToolResult::fail("Choose a visible project directory without symbolic links.");
                }
                let Ok(next) = dir.open_dir(name) else {
                    return ToolResult::fail("Could not open the requested directory.");
                };
                dir = next;
            }
        }

        let query = args.get("query").and_then(Value::as_str).filter(|query| !query.is_empty());
        let mut results = Vec::new();
        let mut remaining = MAX_VISITED;
        if let Err(error) = scan(&dir, path, query, MAX_DEPTH, &mut remaining, &mut results) {
            return ToolResult::fail(format!("Could not list the requested directory: {error}"));
        }
        results.sort_unstable();
        let mut output = if results.is_empty() { "No results.".to_owned() } else { results.join("\n") };
        if query.is_some() {
            output.push_str("\nText search covers readable UTF-8 files up to 128 KiB and 32 directory levels.");
        }
        if remaining == 0 || results.len() == MAX_RESULTS {
            output.push_str("\nResult limit reached. Narrow the search to a subdirectory.");
        }
        ToolResult::ok(output)
    }
}

fn scan(
    dir: &Dir,
    path: &Path,
    query: Option<&str>,
    depth: usize,
    remaining: &mut usize,
    results: &mut Vec<String>,
) -> std::io::Result<()> {
    for entry in dir.entries()? {
        if *remaining == 0 || results.len() == MAX_RESULTS {
            break;
        }
        *remaining -= 1;
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| !name.starts_with('.')) else { continue };
        let Ok(kind) = entry.file_type() else { continue };
        let relative = path.join(name);
        let display = relative.strip_prefix(".").unwrap_or(&relative).display();
        match query {
            None if kind.is_dir() => results.push(format!("{display}/")),
            None if kind.is_file() => results.push(display.to_string()),
            Some(query) if kind.is_dir() && depth > 0 => {
                if let Ok(child) = entry.open_dir() {
                    let _ = scan(&child, &relative, Some(query), depth - 1, remaining, results);
                }
            }
            Some(query) if kind.is_file() => {
                if display.to_string().contains(query) {
                    results.push(display.to_string());
                } else if let Some(line) = matching_line(dir, name, query) {
                    results.push(format!("{display}:{line}"));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn matching_line(dir: &Dir, name: &str, query: &str) -> Option<usize> {
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = dir.open_with(name, &options).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_FILE_BYTES + 1).read_to_string(&mut text).ok()?;
    if text.len() as u64 > MAX_FILE_BYTES || text.contains('\0') {
        return None;
    }
    text.lines().position(|line| line.contains(query)).map(|index| index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn given_a_linked_project_without_read_when_listing_is_requested_then_files_stay_private() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join("private.txt"), "private").unwrap();
        let context = ToolContext::for_folder(project.path(), false, true, false);

        let result = ProjectFilesTool.execute(&json!({}), &context);

        assert!(!result.ok);
        assert!(result.output.contains("Read permission"));
        assert!(!result.output.contains("private.txt"));
    }

    #[cfg(unix)]
    #[test]
    fn given_a_link_to_an_external_folder_when_searching_then_only_project_matches_are_returned() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(project.path().join("inside.txt"), "first line\nneedle\n").unwrap();
        fs::write(outside.path().join("private.txt"), "needle").unwrap();
        std::os::unix::fs::symlink(outside.path(), project.path().join("external")).unwrap();
        let context = ToolContext::for_folder(project.path(), true, false, false);

        let result = ProjectFilesTool.execute(&json!({"query":"needle"}), &context);

        assert!(result.ok);
        assert!(result.output.contains("inside.txt:2"));
        assert!(!result.output.contains("private.txt"));
    }

    #[cfg(unix)]
    #[test]
    fn given_a_link_to_an_external_file_when_searching_then_the_link_is_skipped() {
        let project = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let private = outside.path().join("private.txt");
        fs::write(&private, "needle").unwrap();
        std::os::unix::fs::symlink(&private, project.path().join("linked.txt")).unwrap();
        fs::write(project.path().join("inside.txt"), "needle").unwrap();
        let context = ToolContext::for_folder(project.path(), true, false, false);

        let result = ProjectFilesTool.execute(&json!({"query":"needle"}), &context);

        assert!(result.ok);
        assert!(result.output.contains("inside.txt:1"));
        assert!(!result.output.contains("linked.txt"));
    }

    #[test]
    fn given_a_project_when_listing_its_parent_then_the_request_is_refused() {
        let project = tempfile::tempdir().unwrap();
        let context = ToolContext::for_folder(project.path(), true, false, false);

        let result = ProjectFilesTool.execute(&json!({"directory":".."}), &context);

        assert!(!result.ok);
        assert!(result.output.contains("inside the project"));
    }
}
