use crate::{command_signature, safe_commands, tool::ToolContext};

struct HardRule {
    program: &'static str,
    short_options: &'static [char],
    long_option: &'static str,
    reason: &'static str,
}

const HARD_RULES: &[HardRule] = &[HardRule {
    program: "rm",
    short_options: &['r', 'R'],
    long_option: "--recursive",
    reason: "command policy forbids recursive removal of the filesystem root",
}];

pub(crate) fn forbidden_reason(command: &str) -> Option<&'static str> {
    let (segments, _) = shell_segments(command, false);
    HARD_RULES
        .iter()
        .find(|rule| segments.iter().any(|segment| matches_root_rule(segment, rule)))
        .map(|rule| rule.reason)
}

pub(crate) enum ShellDecision<'a> {
    Allow,
    Ask { reason: &'static str, pin: Option<&'a str> },
}

pub(crate) fn shell_decision<'a>(command: &str, pin: &'a str, ctx: &ToolContext, workspace: bool) -> ShellDecision<'a> {
    if cfg!(any(target_os = "macos", target_os = "linux"))
        && workspace
        && ctx.read_granted
        && ctx.auto_approve_safe
        && safe_commands::is_safe_read_sequence(command)
    {
        return ShellDecision::Allow;
    }

    if cfg!(any(target_os = "macos", target_os = "linux", windows)) && workspace && ctx.exec_granted && ctx.codex_mode {
        return ShellDecision::Allow;
    }

    let (_, literal) = shell_segments(command, true);
    let safe = safe_commands::is_safe(command);
    let family = command_signature::trusted_entry(command);
    if cfg!(windows) || !literal || (!safe && family.is_none()) {
        return ShellDecision::Ask {
            reason: "Command policy requires one-time approval for shell syntax it cannot verify.",
            pin: None,
        };
    }
    let allowed = ctx.auto_allow();
    if (safe && ctx.auto_approve_safe)
        || allowed.iter().any(|entry| entry == pin)
        || (!workspace && allowed.contains(&command_signature::pinned(command)))
        || family.as_deref().is_some_and(|key| ctx.trusted_commands().iter().any(|entry| entry == key))
    {
        ShellDecision::Allow
    } else {
        ShellDecision::Ask {
            reason: if safe {
                "Automatic approval for read-only commands is disabled."
            } else {
                "No saved approval or trusted command rule matches this command."
            },
            pin: Some(pin),
        }
    }
}

fn matches_root_rule(segment: &str, rule: &HardRule) -> bool {
    let Some(words) = shlex::split(segment) else {
        return false;
    };
    let mut words = words.iter().map(String::as_str).peekable();
    while matches!(words.peek(), Some(&("sudo" | "command" | "exec" | "env"))) {
        words.next();
    }
    let Some(program) = words.next() else {
        return false;
    };
    if program.rsplit('/').next() != Some(rule.program) {
        return false;
    }

    let mut options = true;
    let mut recursive = false;
    let mut root = false;
    for word in words {
        match word {
            "--" if options => options = false,
            flag if options && flag == rule.long_option => recursive = true,
            flag if options && flag.starts_with('-') => {
                recursive |= !flag.starts_with("--") && flag[1..].contains(rule.short_options);
            }
            operand => {
                root |= operand.starts_with('/') && operand.split('/').all(|part| matches!(part, "" | "." | ".."));
            }
        }
    }
    recursive && root
}

pub(crate) fn shell_segments(command: &str, split_redirections: bool) -> (Vec<&str>, bool) {
    let command = command.trim();
    let mut parts = Vec::new();
    let mut chars = command.char_indices().peekable();
    let mut start = 0;
    let mut quote = None;
    let mut literal = true;
    while let Some((index, ch)) = chars.next() {
        match (quote, ch) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') if chars.next().is_none_or(|(_, next)| next == '\n' || next == '\r') => {
                literal = false;
            }
            (_, '\\') => {}
            (_, '$' | '`') => literal = false,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(ch),
            (None, '#')
                if !split_redirections && (index == start || command[..index].ends_with(char::is_whitespace)) =>
            {
                parts.push(&command[start..index]);
                start = chars.find(|&(_, next)| next == '\n').map_or(command.len(), |(end, _)| end + 1);
            }
            (None, '<' | '>') if !split_redirections => {}
            (None, '&' | '|' | ';' | '\n' | '\r' | '<' | '>') => {
                parts.push(&command[start..index]);
                if ch == '&' && chars.peek().is_some_and(|(_, next)| *next == '&') {
                    let (end, _) = chars.next().unwrap();
                    start = end + 1;
                } else {
                    literal = false;
                    start = index + ch.len_utf8();
                }
            }
            (None, '*' | '?' | '[' | '~' | '#' | '(' | ')' | '{' | '}') => literal = false,
            _ => {}
        }
    }
    parts.push(&command[start..]);
    (parts, literal && quote.is_none())
}

#[cfg(test)]
mod tests {
    use super::forbidden_reason;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use super::{shell_decision, ShellDecision, ToolContext};

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn given_codex_mode_with_execute_in_a_workspace_when_shell_syntax_is_complex_then_no_approval_is_needed() {
        let context = ToolContext { exec_granted: true, codex_mode: true, ..Default::default() };
        for command in [
            r#"find crates -name "*.rs" | wc -l; find crates -name "*.rs" -exec wc -l {} + | tail -1"#,
            r#"echo === LOC PER CRATE ===; for d in crates/*/; do printf "%-24s " "$d"; find "$d" -name "*.rs" -exec wc -l {} +; done"#,
        ] {
            assert!(matches!(shell_decision(command, "", &context, true), ShellDecision::Allow), "{command}");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn given_codex_mode_when_execute_or_workspace_is_missing_then_approval_is_required() {
        let command = r#"find crates -name "*.rs" | wc -l; find crates -name "*.rs" -exec wc -l {} + | tail -1"#;
        let without_execute = ToolContext { codex_mode: true, ..Default::default() };
        assert!(matches!(shell_decision(command, "", &without_execute, true), ShellDecision::Ask { .. }));
        let with_execute = ToolContext { exec_granted: true, codex_mode: true, ..Default::default() };
        assert!(matches!(shell_decision(command, "", &with_execute, false), ShellDecision::Ask { .. }));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn given_read_auto_approval_when_research_uses_verified_pipelines_and_sed_print_ranges_then_no_approval_is_needed()
    {
        let context = ToolContext { read_granted: true, auto_approve_safe: true, ..Default::default() };
        for command in [
            r#"grep -rn "zenoStartDatum" tools/ | head; echo "=== verwerker test ==="; sed -n '100,150p' src/test/java/mhnl/externalorders/batch/verloning/sharepoint/service/ExportVerwerkerTest.java"#,
            r#"sed -n '55,125p' tools/mock-verloning.py"#,
        ] {
            assert!(matches!(shell_decision(command, "", &context, true), ShellDecision::Allow), "{command}");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn given_read_auto_approval_when_grep_uses_quoted_regex_alternation_then_no_approval_is_needed() {
        let context = ToolContext { read_granted: true, auto_approve_safe: true, ..Default::default() };
        for command in [
            r#"grep -n "send\|Send\|keydown" crates/baudet-ui/src/app.rs | head -80"#,
            r#"grep -rn 'SUMMARY_PROMPT\|const.*PROMPT' crates/baudet-app/src | head -30"#,
        ] {
            assert!(matches!(shell_decision(command, "", &context, true), ShellDecision::Allow), "{command}");
        }
        let unquoted = r#"grep -n send\|Send file"#;
        assert!(matches!(shell_decision(unquoted, "", &context, true), ShellDecision::Ask { .. }));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn given_a_readable_workspace_when_listing_and_searching_with_stderr_suppressed_then_no_approval_is_needed() {
        let context = ToolContext { read_granted: true, auto_approve_safe: true, ..Default::default() };
        for command in [
            r#"ls -la crates/baudet-ui/src 2>/dev/null; echo "---"; find crates -type d -iname "*chat*" -o -type d -iname "*message*" 2>/dev/null | head -20"#,
            r#"ls -la crates/baudet-ui/src 2>/dev/null; echo "---"; find crates -type d -iname "\*chat\*" -o -type d -iname "\*message\*" 2>/dev/null | head -20"#,
        ] {
            assert!(matches!(shell_decision(command, "", &context, true), ShellDecision::Allow), "{command}");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn given_a_readable_workspace_when_grep_searches_source_globs_in_a_pipeline_then_no_approval_is_needed() {
        let context = ToolContext { read_granted: true, auto_approve_safe: true, ..Default::default() };
        let command = r#"grep -rn "auto_approve_safe" crates --include=*.rs | grep -v test | head -12; echo === DEFAULT ===; grep -rn "auto_approve_safe" crates/baudet-settings/src/*.rs | head -12"#;
        assert!(matches!(shell_decision(command, "", &context, true), ShellDecision::Allow));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn given_read_auto_approval_when_a_sequence_has_an_unverified_operation_then_approval_is_required() {
        let context = ToolContext { read_granted: true, auto_approve_safe: true, ..Default::default() };
        for command in [
            "ls | tee output.txt",
            "ls > output.txt",
            "ls 2>/dev/null.extra",
            "ls 2>/dev/null; find . -delete | head -20",
            r#"ls; find . "-exec" echo '{}' ';'"#,
            r#"ls; rg pattern '--pre' helper"#,
            "ls && echo $(pwd)",
            "ls & echo ready",
            "ls; cat *",
            "grep pattern *.rs",
            "grep pattern --include=*",
            "grep pattern src/*/*.rs",
            "grep pattern src/*.rs > out.txt",
            "ls; sort --out result.txt",
        ] {
            assert!(matches!(shell_decision(command, "", &context, true), ShellDecision::Ask { .. }), "{command}");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn given_read_auto_approval_when_workspace_isolation_or_read_permission_is_missing_then_a_pipeline_still_asks() {
        let mut context = ToolContext { read_granted: true, auto_approve_safe: true, ..Default::default() };
        let command = "ls 2>/dev/null | head -20";
        assert!(matches!(shell_decision(command, "", &context, false), ShellDecision::Ask { .. }));
        context.read_granted = false;
        assert!(matches!(shell_decision(command, "", &context, true), ShellDecision::Ask { .. }));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn given_read_auto_approval_is_disabled_when_a_read_pipeline_runs_then_approval_is_required() {
        let context = ToolContext { read_granted: true, ..Default::default() };
        assert!(matches!(shell_decision("ls | head -20", "", &context, true), ShellDecision::Ask { .. }));
    }

    #[test]
    fn given_root_removal_text_when_it_is_quoted_or_commented_then_it_is_allowed() {
        for command in ["printf '%s' 'rm -rf /'", "echo ready # text; rm -rf /"] {
            assert_eq!(forbidden_reason(command), None, "{command}");
        }
    }

    #[test]
    fn given_recursive_removal_when_the_target_is_project_relative_then_it_is_allowed() {
        assert_eq!(forbidden_reason("rm -rf ./build"), None);
    }
}
