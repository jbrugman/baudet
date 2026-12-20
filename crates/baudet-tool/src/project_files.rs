use crate::tool::{Tool, ToolContext, ToolResult};
use cap_std::fs::Dir;
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Component, Path};

const MAX_VISITED: usize = 20_000;
const MAX_RESULTS: usize = 200;
const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_MATCHES_PER_FILE: usize = 3;
const MAX_IGNORE_BYTES: u64 = 64 * 1024;

pub struct ProjectFilesTool;

impl Tool for ProjectFilesTool {
    fn name(&self) -> &str {
        "project_files"
    }

    fn description(&self) -> &str {
        "List a directory or recursively search file paths and text for a literal query in the current IDE project. No attachment is needed. Hidden entries, symbolic links and paths matched by .gitignore are skipped. Use read_file for full contents."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "directory": {"type": "string", "description": "Project-relative folder, defaults to the project root"},
                "query": {"type": "string", "description": "Case-sensitive literal text or file-name fragment to search for. Omit to list the directory."}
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
        if let Err(error) = scan(&dir, path, query, MAX_DEPTH, &mut remaining, &mut results, &[]) {
            return ToolResult::fail(format!("Could not list the requested directory: {error}"));
        }
        results.sort_unstable();
        let mut output = if results.is_empty() { "No results.".to_owned() } else { results.join("\n") };
        if query.is_some() {
            output.push_str("\nText search is literal and covers readable UTF-8 files up to 512 KiB and 64 directory levels; .gitignore rules are respected.");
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
    rules: &[IgnoreRule],
) -> std::io::Result<()> {
    let mut all = rules.to_vec();
    if depth > 0 {
        let prefix = dir_prefix(path);
        all.extend(read_ignore(dir, &prefix));
    }
    let rules = &all[..];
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
        let display_text = display.to_string();
        if ignored(rules, &display_text, kind.is_dir()) {
            continue;
        }
        match query {
            None if kind.is_dir() => results.push(format!("{display}/")),
            None if kind.is_file() => results.push(display_text),
            Some(query) if kind.is_dir() && depth > 0 => {
                if let Ok(child) = entry.open_dir() {
                    let _ = scan(&child, &relative, Some(query), depth - 1, remaining, results, rules);
                }
            }
            Some(query) if kind.is_file() => {
                if display_text.contains(query) {
                    results.push(display_text);
                } else {
                    for line in matching_lines(dir, name, query) {
                        results.push(format!("{display}:{line}"));
                        if results.len() == MAX_RESULTS {
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

// One parsed .gitignore line. Matching is deliberately conservative: a pattern this
// small matcher cannot honour is dropped rather than guessed at, so a file is never
// silently hidden by a rule we misread.
#[derive(Clone)]
struct IgnoreRule {
    prefix: String, // directory holding the .gitignore, project-relative ("" for the root)
    pattern: String,
    negated: bool,
    dir_only: bool,
    base: bool, // no slash anywhere: git matches the base name at any depth under prefix
}

// The directory of a scan, as the project-relative prefix a .gitignore there is scoped to.
fn dir_prefix(path: &Path) -> String {
    path.strip_prefix(".").unwrap_or(path).to_string_lossy().replace('\\', "/")
}

fn read_ignore(dir: &Dir, prefix: &str) -> Vec<IgnoreRule> {
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let Ok(metadata) = dir.symlink_metadata(".gitignore") else { return Vec::new() };
    // Never read through a link: a .gitignore pointing outside must not supply rules.
    if !metadata.is_file() || metadata.len() > MAX_IGNORE_BYTES {
        return Vec::new();
    }
    let Ok(file) = dir.open_with(".gitignore", &options) else { return Vec::new() };
    let mut text = String::new();
    if file.take(MAX_IGNORE_BYTES).read_to_string(&mut text).is_err() {
        return Vec::new();
    }
    text.lines().filter_map(|line| IgnoreRule::parse(line, prefix)).collect()
}

impl IgnoreRule {
    fn parse(line: &str, prefix: &str) -> Option<IgnoreRule> {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let mut negated = false;
        let mut pattern = line;
        if let Some(rest) = pattern.strip_prefix('!') {
            negated = true;
            pattern = rest;
        }
        let anchored = pattern.starts_with('/');
        if anchored {
            pattern = &pattern[1..];
        }
        let mut dir_only = false;
        if let Some(rest) = pattern.strip_suffix('/') {
            dir_only = true;
            pattern = rest;
        }
        // Drop anything a tiny matcher cannot honour: classes, escapes and empty
        // patterns are ignored so the file stays visible rather than vanishing.
        if pattern.is_empty() || pattern.contains('[') || pattern.contains('\\') {
            return None;
        }
        let base = !anchored && !pattern.contains('/');
        Some(IgnoreRule { prefix: prefix.to_string(), pattern: pattern.to_string(), negated, dir_only, base })
    }

    fn matches(&self, display: &str, is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        let rel = match self.prefix.as_str() {
            "" => display.to_string(),
            prefix => match display.strip_prefix(&format!("{prefix}/")) {
                Some(rest) => rest.to_string(),
                None => return false,
            },
        };
        if self.base {
            segment_glob(&self.pattern, rel.rsplit('/').next().unwrap_or(&rel))
        } else {
            glob_match(&self.pattern, &rel)
        }
    }
}

// Git order: later rules (from a deeper .gitignore) win over earlier ones.
fn ignored(rules: &[IgnoreRule], display: &str, is_dir: bool) -> bool {
    let mut result = false;
    for rule in rules {
        if rule.matches(display, is_dir) {
            result = !rule.negated;
        }
    }
    result
}

// Full-path glob over '/'-separated segments; a lone "**" segment spans any depth.
fn glob_match(pattern: &str, text: &str) -> bool {
    segment_match(&pattern.split('/').collect::<Vec<_>>(), &text.split('/').collect::<Vec<_>>())
}

fn segment_match(pattern: &[&str], text: &[&str]) -> bool {
    match (pattern.first(), text.first()) {
        (None, None) => true,
        (Some(&"**"), _) => (0..=text.len()).any(|skip| segment_match(&pattern[1..], &text[skip..])),
        (None, Some(_)) => false,
        (Some(_), None) => false,
        (Some(pat), Some(seg)) => segment_glob(pat, seg) && segment_match(&pattern[1..], &text[1..]),
    }
}

// One path segment: '*' and '?' never cross a '/', but a segment has none to begin with.
fn segment_glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, ss)) = star {
            pi = sp + 1;
            ti = ss + 1;
            star = Some((sp, ss + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn matching_lines(dir: &Dir, name: &str, query: &str) -> Vec<usize> {
    let mut found = Vec::new();
    let mut options = cap_std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let Ok(file) = dir.open_with(name, &options) else { return found };
    let Ok(metadata) = file.metadata() else { return found };
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return found;
    }
    let mut text = String::new();
    if file.take(MAX_FILE_BYTES + 1).read_to_string(&mut text).is_err() || text.len() as u64 > MAX_FILE_BYTES {
        return found;
    }
    if text.contains('\0') {
        return found;
    }
    for (index, line) in text.lines().enumerate() {
        if line.contains(query) {
            found.push(index + 1);
            if found.len() == MAX_MATCHES_PER_FILE {
                break;
            }
        }
    }
    found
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

    // A tool line like "path:3" exactly as the tool prints it, platform separator included.
    fn result_contains(result: &str, relative: &str, line: usize) -> bool {
        let relative: std::path::PathBuf = Path::new(relative).components().map(|part| part.as_os_str()).collect();
        result.lines().any(|row| row == format!("{}:{line}", relative.display()))
    }

    #[test]
    fn given_an_ignored_directory_when_listing_then_only_the_source_tree_shows_up() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join(".gitignore"), "target/\nnode_modules/\n").unwrap();
        fs::create_dir(project.path().join("src")).unwrap();
        fs::write(project.path().join("src/main.rs"), "fn main() {}").unwrap();
        fs::create_dir(project.path().join("target")).unwrap();
        fs::write(project.path().join("target/build.js"), "compiled").unwrap();
        let context = ToolContext::for_folder(project.path(), true, false, false);

        let listing = ProjectFilesTool.execute(&json!({}), &context).output;
        let search = ProjectFilesTool.execute(&json!({"query":"fn"}), &context).output;

        assert!(listing.contains("src/"), "{listing}");
        assert!(!listing.contains("target/"), "{listing}");
        assert!(result_contains(&search, "src/main.rs", 1), "{search}");
    }

    #[test]
    fn given_a_base_pattern_when_it_appears_at_any_depth_then_the_nested_copy_is_ignored() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join(".gitignore"), "node_modules\n").unwrap();
        fs::create_dir_all(project.path().join("packages/app/node_modules")).unwrap();
        fs::write(project.path().join("packages/app/node_modules/needle.js"), "needle").unwrap();
        fs::create_dir(project.path().join("packages/app/src")).unwrap();
        fs::write(project.path().join("packages/app/src/index.ts"), "needle").unwrap();
        let context = ToolContext::for_folder(project.path(), true, false, false);

        let result = ProjectFilesTool.execute(&json!({"query":"needle"}), &context).output;

        assert!(result_contains(&result, "packages/app/src/index.ts", 1), "{result}");
        assert!(!result.contains("node_modules"), "{result}");
    }

    #[test]
    fn given_a_negated_pattern_when_a_file_is_un_ignored_then_it_is_still_offered() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join(".gitignore"), "*.log\n!keep.log\n").unwrap();
        fs::write(project.path().join("debug.log"), "needle").unwrap();
        fs::write(project.path().join("keep.log"), "needle").unwrap();
        let context = ToolContext::for_folder(project.path(), true, false, false);

        let result = ProjectFilesTool.execute(&json!({"query":"needle"}), &context).output;

        assert!(result_contains(&result, "keep.log", 1), "{result}");
        assert!(!result.contains("debug.log"), "{result}");
    }

    #[test]
    fn given_a_nested_gitignore_when_it_ignores_a_sibling_name_then_only_below_it_is_skipped() {
        let project = tempfile::tempdir().unwrap();
        fs::create_dir(project.path().join("lib")).unwrap();
        fs::write(project.path().join("lib/.gitignore"), "generated.rs\n").unwrap();
        fs::write(project.path().join("lib/generated.rs"), "needle").unwrap();
        fs::write(project.path().join("generated.rs"), "needle").unwrap();
        let context = ToolContext::for_folder(project.path(), true, false, false);

        let result = ProjectFilesTool.execute(&json!({"query":"needle"}), &context).output;

        assert!(result_contains(&result, "generated.rs", 1), "{result}");
        assert!(!result_contains(&result, "lib/generated.rs", 1), "{result}");
    }

    #[test]
    fn given_a_root_anchored_pattern_when_the_name_repeats_deeper_then_only_the_top_copy_hides() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join(".gitignore"), "/build\n").unwrap();
        fs::create_dir(project.path().join("build")).unwrap();
        fs::write(project.path().join("build/out.js"), "needle").unwrap();
        fs::create_dir(project.path().join("packages")).unwrap();
        fs::create_dir(project.path().join("packages/build")).unwrap();
        fs::write(project.path().join("packages/build/out.js"), "needle").unwrap();
        let context = ToolContext::for_folder(project.path(), true, false, false);

        let result = ProjectFilesTool.execute(&json!({"query":"needle"}), &context).output;

        assert!(result_contains(&result, "packages/build/out.js", 1), "{result}");
        assert!(!result_contains(&result, "build/out.js", 1), "{result}");
    }

    #[test]
    fn given_a_pattern_we_cannot_honour_when_listing_then_the_file_is_not_hidden() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join(".gitignore"), "[abc].tmp\nweird\\.file\n").unwrap();
        fs::write(project.path().join("a.tmp"), "needle").unwrap();
        let context = ToolContext::for_folder(project.path(), true, false, false);

        let result = ProjectFilesTool.execute(&json!({"query":"needle"}), &context).output;

        assert!(result_contains(&result, "a.tmp", 1), "{result}");
    }

    #[test]
    fn given_a_file_with_many_matches_when_searching_then_several_lines_are_reported() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join("lines.txt"), "needle\nfiller\nneedle\nfiller\nneedle\nfiller\nneedle\n")
            .unwrap();
        let context = ToolContext::for_folder(project.path(), true, false, false);

        let result = ProjectFilesTool.execute(&json!({"query":"needle"}), &context).output;

        assert!(
            result_contains(&result, "lines.txt", 1)
                && result_contains(&result, "lines.txt", 3)
                && result_contains(&result, "lines.txt", 5),
            "{result}"
        );
        assert!(!result_contains(&result, "lines.txt", 7), "the per-file cap stays: {result}");
    }
}
