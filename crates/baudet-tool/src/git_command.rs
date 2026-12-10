use std::path::Path;

// Keep the read-only command allowlist separate from write verbs.
const READ_ONLY: [&str; 9] =
    ["status", "diff", "diff_staged", "log", "show", "branch", "ls_files", "rev_parse", "blame"];

const WRITE: [&str; 4] = ["add", "commit", "checkout", "stash"];
const NETWORK: [&str; 2] = ["pull", "push"];

const STASH_SUBS: [&str; 5] = ["push", "pop", "apply", "save", "list"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitWrites {
    Disabled,
    Enabled,
}

pub fn is_write(command: &str) -> bool {
    WRITE.contains(&command) || NETWORK.contains(&command)
}

pub fn advertised(writes: GitWrites) -> Vec<&'static str> {
    match writes {
        GitWrites::Disabled => READ_ONLY.to_vec(),
        GitWrites::Enabled => READ_ONLY.into_iter().chain(WRITE).chain(NETWORK).collect(),
    }
}

pub fn check_allowed(command: &str, args: &[String], writes: GitWrites, message: Option<&str>) -> Option<String> {
    if command.trim().is_empty() {
        return Some("git: a command is required".to_owned());
    }
    if READ_ONLY.contains(&command) {
        return check_read_only(command, args);
    }
    if NETWORK.contains(&command) {
        return match (writes, args) {
            (GitWrites::Enabled, [remote, branch])
                if !remote.is_empty() && !remote.starts_with('-') && !branch.is_empty() && !branch.starts_with('-') =>
            {
                None
            }
            (GitWrites::Disabled, _) => {
                Some("git: pull and push require project Read, Write and Execute rights".into())
            }
            _ => Some("git: supply exactly one configured remote name and one branch".into()),
        };
    }
    if WRITE.contains(&command) {
        if writes == GitWrites::Disabled {
            return Some(format!(
                "git: '{command}' changes the repository. Git writes are disabled without the project folder’s Read and Write permissions."
            ));
        }
        return check_write(command, args, message);
    }
    Some(format!("git: '{command}' is not an offered command. Allowed: {}.", advertised(writes).join(", ")))
}

pub fn argv(root: &Path, command: &str, args: &[String], message: Option<&str>) -> Vec<String> {
    let mut out = vec![
        "git".to_owned(),
        "-C".to_owned(),
        root.to_string_lossy().into_owned(),
        "-c".to_owned(),
        "core.quotePath=false".to_owned(),
        "--no-pager".to_owned(),
    ];
    out.extend(base(command, message));
    out.extend(args.iter().cloned());
    out
}

pub fn summary(command: &str, args: &[String], message: Option<&str>) -> String {
    let tail: Vec<String> = base(command, message).into_iter().chain(args.iter().cloned()).collect();
    let joined = tail
        .iter()
        .map(|token| if token.contains(' ') { format!("\"{token}\"") } else { token.clone() })
        .collect::<Vec<_>>()
        .join(" ");
    format!("git {joined}")
}

fn check_read_only(command: &str, args: &[String]) -> Option<String> {
    if let Some(flag) = args.iter().find(|arg| arg.starts_with('-') && *arg != "--") {
        return Some(format!("git: the argument '{flag}' is not allowed; git global options cannot be passed."));
    }
    if command == "branch" && args.iter().any(|arg| arg != "--") {
        return Some("git: branch lists only here; it cannot create, rename or delete a branch.".to_owned());
    }
    None
}

fn check_write(command: &str, args: &[String], message: Option<&str>) -> Option<String> {
    let flags: Vec<&String> = args.iter().filter(|arg| arg.starts_with('-') && *arg != "--").collect();
    let positional: Vec<&String> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
    match command {
        "add" => {
            if let Some(flag) = flags.first() {
                Some(flag_refusal(flag))
            } else if positional.is_empty() {
                Some("git: add needs at least one path to stage.".to_owned())
            } else {
                None
            }
        }
        "commit" => {
            if message.is_none_or(|text| text.trim().is_empty()) {
                Some("git: commit needs a message in the 'message' argument.".to_owned())
            } else {
                flags.first().map(|flag| flag_refusal(flag))
            }
        }
        "checkout" => check_checkout(args, &flags, &positional),
        "stash" => {
            if let Some(flag) = flags.first() {
                Some(flag_refusal(flag))
            } else if positional.len() > 1 {
                Some("git: stash takes a single subcommand.".to_owned())
            } else if positional.first().is_some_and(|sub| !STASH_SUBS.contains(&sub.as_str())) {
                Some(format!("git: stash '{}' is not allowed; only {} are.", positional[0], STASH_SUBS.join(", ")))
            } else {
                None
            }
        }
        _ => Some(format!("git: '{command}' is not an offered write.")),
    }
}

fn check_checkout(args: &[String], flags: &[&String], positional: &[&String]) -> Option<String> {
    if args.iter().any(|arg| arg == "--") {
        return Some(
            "git: checkout switches or creates a branch here; it cannot check out paths or discard changes.".to_owned(),
        );
    }
    match flags.len() {
        0 if positional.len() == 1 => None,
        0 => Some("git: checkout needs exactly one branch to switch to.".to_owned()),
        1 => {
            let flag = flags[0].as_str();
            if flag != "-b" && flag != "-B" {
                Some(flag_refusal(flag))
            } else if positional.len() == 1 {
                None
            } else {
                Some(format!("git: {flag} needs exactly one new branch name."))
            }
        }
        _ => Some("git: checkout takes at most one -b/-B flag.".to_owned()),
    }
}

fn flag_refusal(flag: &str) -> String {
    format!("git: the argument '{flag}' is not allowed for this command.")
}

fn base(command: &str, message: Option<&str>) -> Vec<String> {
    let words: &[&str] = match command {
        "status" => &["status", "--short", "--branch"],
        "diff" => &["diff"],
        "diff_staged" => &["diff", "--cached"],
        "log" => &["log", "--oneline", "-25"],
        "show" => &["show"],
        "branch" => &["branch"],
        "ls_files" => &["ls-files"],
        "rev_parse" => &["rev-parse"],
        "blame" => &["blame"],
        "add" => &["add", "--"],
        "commit" => &["commit", "-m"],
        "checkout" => &["checkout"],
        "stash" => &["stash"],
        _ => &[],
    };
    let mut out: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
    if command == "commit" && !words.is_empty() {
        out.push(message.unwrap_or_default().to_owned());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::base;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn list(items: &[&str]) -> Vec<String> {
        args(items)
    }

    fn ok(command: &str, extra: &[&str], writes: GitWrites, message: Option<&str>) -> bool {
        check_allowed(command, &args(extra), writes, message).is_none()
    }

    fn refusal(command: &str, extra: &[&str], writes: GitWrites, message: Option<&str>) -> String {
        check_allowed(command, &args(extra), writes, message).unwrap_or_default()
    }

    #[test]
    fn every_advertised_verb_is_read_only_until_writes_are_on() {
        assert_eq!(advertised(GitWrites::Disabled).len(), 9);
        assert_eq!(advertised(GitWrites::Disabled).last().copied(), Some("blame"));
        for verb in advertised(GitWrites::Enabled) {
            assert_eq!(is_write(verb), !advertised(GitWrites::Disabled).contains(&verb), "{verb}");
        }
        assert!(is_write("commit"));
        assert!(!is_write("status"));
    }

    #[test]
    fn an_unknown_verb_is_refused_with_the_offered_list() {
        let text = refusal("reset", &[], GitWrites::Disabled, None);
        assert!(text.starts_with("git: 'reset' is not an offered command."), "{text}");
        assert!(text.contains("status, diff, diff_staged, log, show, branch, ls_files, rev_parse, blame"), "{text}");
        assert!(!text.contains("commit"), "disabled does not mean advertised: {text}");
        assert!(refusal("reset", &[], GitWrites::Enabled, None).contains("commit"));
        assert!(refusal("--help", &[], GitWrites::Enabled, None).contains("not an offered command"));
    }

    #[test]
    fn a_blank_verb_asks_for_one() {
        for command in ["", "   "] {
            assert_eq!(refusal(command, &[], GitWrites::Enabled, None), "git: a command is required");
        }
    }

    #[test]
    fn no_dash_option_reaches_a_read_only_verb() {
        for flag in ["-C", "/tmp/other", "--git-dir=/tmp/x", "--work-tree=/x", "-c", "core.pager=less"] {
            let why = refusal("status", &["-c", flag], GitWrites::Disabled, None);
            assert!(why.contains("global options cannot be passed"), "{flag}: {why}");
        }
        assert!(ok("status", &[], GitWrites::Disabled, None));
        assert!(refusal("log", &["--oneline"], GitWrites::Disabled, None).contains("global options"));
        assert!(ok("log", &["src/main.rs"], GitWrites::Disabled, None));
    }

    #[test]
    fn the_literal_double_dash_stays_allowed_as_a_separator() {
        assert!(ok("diff", &["--", "src/main.rs"], GitWrites::Disabled, None));
        assert!(ok("status", &["--"], GitWrites::Disabled, None));
    }

    #[test]
    fn branch_lists_and_never_creates() {
        assert!(ok("branch", &[], GitWrites::Disabled, None));
        assert!(
            refusal("branch", &["--all"], GitWrites::Disabled, None).contains("global options"),
            "no dash token except `--` gets through the read-only route"
        );
        let why = refusal("branch", &["new"], GitWrites::Disabled, None);
        assert_eq!(why, "git: branch lists only here; it cannot create, rename or delete a branch.");
    }

    #[test]
    fn a_write_verb_is_refused_with_an_honest_reason_when_writes_are_off() {
        for verb in WRITE {
            let why = refusal(verb, &[], GitWrites::Disabled, Some("message"));
            assert!(why.contains("changes the repository"), "{verb}: {why}");
            assert!(why.contains("Read and Write permissions"), "{verb}: {why}");
            assert!(!why.contains("run_command"), "{verb}: {why}");
        }
    }

    #[test]
    fn add_stages_only_named_paths() {
        assert!(ok("add", &["src/a.rs"], GitWrites::Enabled, None));
        assert!(ok("add", &["src/a.rs", "README.md"], GitWrites::Enabled, None));
        assert_eq!(refusal("add", &[], GitWrites::Enabled, None), "git: add needs at least one path to stage.");
        assert!(refusal("add", &["-A"], GitWrites::Enabled, None).contains("not allowed for this command"));
    }

    #[test]
    fn commit_carries_its_message_as_its_own_argument() {
        assert!(ok("commit", &[], GitWrites::Enabled, Some("fixed the parser")));
        for message in [None, Some(""), Some("   ")] {
            assert_eq!(
                refusal("commit", &[], GitWrites::Enabled, message),
                "git: commit needs a message in the 'message' argument."
            );
        }
        assert!(refusal("commit", &["-a"], GitWrites::Enabled, Some("x")).contains("not allowed"));
        assert!(refusal("commit", &["--amend"], GitWrites::Enabled, Some("x")).contains("not allowed"));
    }

    #[test]
    fn checkout_switches_or_creates_a_branch_and_never_touches_a_path() {
        assert!(ok("checkout", &["main"], GitWrites::Enabled, None));
        assert!(ok("checkout", &["-b", "feature"], GitWrites::Enabled, None));
        assert!(ok("checkout", &["-B", "feature"], GitWrites::Enabled, None));
        assert_eq!(
            refusal("checkout", &[], GitWrites::Enabled, None),
            "git: checkout needs exactly one branch to switch to."
        );
        assert_eq!(
            refusal("checkout", &["main", "feature"], GitWrites::Enabled, None),
            "git: checkout needs exactly one branch to switch to."
        );
        assert_eq!(
            refusal("checkout", &["-b"], GitWrites::Enabled, None),
            "git: -b needs exactly one new branch name."
        );
        assert_eq!(
            refusal("checkout", &["-b", "a", "b"], GitWrites::Enabled, None),
            "git: -b needs exactly one new branch name."
        );
        assert!(refusal("checkout", &["-f", "main"], GitWrites::Enabled, None).contains("not allowed"));
        assert_eq!(
            refusal("checkout", &["-b", "-B"], GitWrites::Enabled, None),
            "git: checkout takes at most one -b/-B flag."
        );
        assert_eq!(
            refusal("checkout", &["--", "src/a.rs"], GitWrites::Enabled, None),
            "git: checkout switches or creates a branch here; it cannot check out paths or discard changes."
        );
    }

    #[test]
    fn stash_stops_at_its_non_destructive_subcommands() {
        for sub in STASH_SUBS {
            assert!(ok("stash", &[sub], GitWrites::Enabled, None), "{sub}");
        }
        assert!(ok("stash", &[], GitWrites::Enabled, None), "a bare stash is a push");
        for verb in ["drop", "clear", "create"] {
            let why = refusal("stash", &[verb], GitWrites::Enabled, None);
            assert!(why.contains(&format!("stash '{verb}' is not allowed")), "{why}");
            assert!(why.contains("push, pop, apply, save, list"), "{why}");
        }
        assert_eq!(
            refusal("stash", &["push", "message"], GitWrites::Enabled, None),
            "git: stash takes a single subcommand."
        );
        assert!(refusal("stash", &["-u"], GitWrites::Enabled, None).contains("not allowed"));
    }

    #[test]
    fn the_argv_carries_its_routing_before_the_verb() {
        let root = Path::new("/repo");
        assert_eq!(
            argv(root, "status", &[], None),
            args(&["git", "-C", "/repo", "-c", "core.quotePath=false", "--no-pager", "status", "--short", "--branch"])
        );
        assert_eq!(argv(root, "diff_staged", &list(&["--", "a.rs"]), None).last().unwrap(), "a.rs");
        assert!(argv(root, "diff_staged", &[], None).contains(&"--cached".to_owned()));
        assert_eq!(
            argv(root, "ls_files", &[], None),
            args(&["git", "-C", "/repo", "-c", "core.quotePath=false", "--no-pager", "ls-files"])
        );
        assert_eq!(
            argv(root, "rev_parse", &list(&["HEAD"]), None),
            args(&["git", "-C", "/repo", "-c", "core.quotePath=false", "--no-pager", "rev-parse", "HEAD"])
        );
        let commit = argv(root, "commit", &[], Some("fixed the parser"));
        let pos = commit.iter().position(|t| t == "-m").unwrap();
        assert_eq!(commit[pos + 1], "fixed the parser");
        assert!(base("reset", None).is_empty());
    }

    #[test]
    fn the_summary_reads_as_a_command_a_person_would_type() {
        assert_eq!(summary("status", &[], None), "git status --short --branch");
        assert_eq!(summary("add", &list(&["src/a.rs"]), None), "git add -- src/a.rs");
        assert_eq!(summary("commit", &[], Some("fixed the parser")), "git commit -m \"fixed the parser\"");
        assert!(!summary("commit", &[], Some("x")).contains("-C"));
        assert!(!summary("commit", &[], Some("x")).contains("no-pager"));
    }
}
