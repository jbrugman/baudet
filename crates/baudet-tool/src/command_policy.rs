pub(crate) fn forbidden_reason(command: &str) -> Option<&'static str> {
    let (segments, _) = shell_segments(command, false);
    segments
        .into_iter()
        .any(removes_root_recursively)
        .then_some("command policy forbids recursive removal of the filesystem root")
}

fn removes_root_recursively(segment: &str) -> bool {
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
    if program.rsplit('/').next() != Some("rm") {
        return false;
    }

    let mut options = true;
    let mut recursive = false;
    let mut root = false;
    for word in words {
        match word {
            "--" if options => options = false,
            "--recursive" if options => recursive = true,
            flag if options && flag.starts_with('-') => {
                recursive |= !flag.starts_with("--") && flag[1..].contains(['r', 'R']);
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
