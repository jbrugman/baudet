#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub old_text: String,
    pub new_text: String,
    pub replace_all: bool,
}

impl Edit {
    pub fn one(old_text: impl Into<String>, new_text: impl Into<String>) -> Edit {
        Edit { old_text: old_text.into(), new_text: new_text.into(), replace_all: false }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchOutcome {
    Applied { content: String },
    Rejected { reason: String },
}

pub struct PatchApplier;

impl PatchApplier {
    pub fn apply(content: &str, edits: &[Edit]) -> PatchOutcome {
        Self::apply_with_match(content, edits).0
    }

    pub(crate) fn apply_with_match(content: &str, edits: &[Edit]) -> (PatchOutcome, bool) {
        let mut tolerant = false;
        let outcome = Self::apply_impl(content, edits, &mut tolerant);
        (outcome, tolerant)
    }

    fn apply_impl(content: &str, edits: &[Edit], tolerant: &mut bool) -> PatchOutcome {
        if edits.is_empty() {
            return PatchOutcome::Rejected { reason: "no edits were given".into() };
        }
        let mut text = content.to_owned();
        for (index, edit) in edits.iter().enumerate() {
            let at = index + 1;
            if edit.old_text.is_empty() {
                return PatchOutcome::Rejected { reason: format!("edit {at}: old_text must not be empty") };
            }
            let hits = occurrences(&text, &edit.old_text);
            if hits == 0 {
                if edit.replace_all {
                    return PatchOutcome::Rejected { reason: format!("edit {at}: old_text was not found") };
                }
                match tolerant_match(&text, edit) {
                    TolerantMatch::Unique(range, replacement) => {
                        text.replace_range(range, &replacement);
                        *tolerant = true;
                        continue;
                    }
                    TolerantMatch::Ambiguous => {
                        return PatchOutcome::Rejected {
                            reason: format!(
                                "edit {at}: multiple whitespace-equivalent matches; include more surrounding text"
                            ),
                        }
                    }
                    TolerantMatch::Missing => {
                        return PatchOutcome::Rejected { reason: format!("edit {at}: old_text was not found") }
                    }
                }
            }
            if hits > 1 && !edit.replace_all {
                return PatchOutcome::Rejected {
                    reason: format!(
                        "edit {at}: old_text matches {hits} times; add surrounding context or set replace_all"
                    ),
                };
            }
            text = if edit.replace_all {
                text.replace(&edit.old_text, &edit.new_text)
            } else {
                text.replacen(&edit.old_text, &edit.new_text, 1)
            };
        }
        PatchOutcome::Applied { content: text }
    }
}

enum TolerantMatch {
    Unique(std::ops::Range<usize>, String),
    Ambiguous,
    Missing,
}

fn line_body(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n']).trim_end_matches([' ', '\t'])
}

fn indentation(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IndentShift<'a> {
    Add(&'a str),
    Remove(&'a str),
}

fn tolerant_match(content: &str, edit: &Edit) -> TolerantMatch {
    let wanted: Vec<_> = edit.old_text.split_inclusive('\n').map(line_body).collect();
    if wanted.iter().all(|line| line.is_empty()) {
        return TolerantMatch::Missing;
    }
    let includes_end = edit.old_text.ends_with('\n');
    let mut offset = 0;
    let lines: Vec<_> = content
        .split_inclusive('\n')
        .map(|line| {
            let start = offset;
            offset += line.len();
            (start, line)
        })
        .collect();
    for allow_shift in [false, true] {
        if allow_shift && wanted.len() < 2 {
            break;
        }
        let mut found = None;
        for window in lines.windows(wanted.len()) {
            if includes_end && !window[window.len() - 1].1.ends_with('\n') {
                continue;
            }
            let mut shift = None;
            let matches = window.iter().zip(&wanted).all(|((_, actual), expected)| {
                let actual = line_body(actual);
                if !allow_shift || actual.is_empty() || expected.is_empty() {
                    return actual == *expected;
                }
                if actual.trim_start_matches([' ', '\t']) != expected.trim_start_matches([' ', '\t']) {
                    return false;
                }
                let (actual, expected) = (indentation(actual), indentation(expected));
                let candidate = if let Some(extra) = actual.strip_suffix(expected) {
                    IndentShift::Add(extra)
                } else if let Some(extra) = expected.strip_suffix(actual) {
                    IndentShift::Remove(extra)
                } else {
                    return false;
                };
                *shift.get_or_insert(candidate) == candidate
            });
            if !matches {
                continue;
            }
            if found.is_some() {
                return TolerantMatch::Ambiguous;
            }
            found = Some((window, shift));
        }
        if let Some((window, shift)) = found {
            let (start, _) = window[0];
            let (last, line) = window[window.len() - 1];
            let end = last + if includes_end { line.len() } else { line.trim_end_matches(['\r', '\n']).len() };
            let eol = if window.iter().any(|(_, line)| line.ends_with("\r\n")) { "\r\n" } else { "\n" };
            let mut replacement = String::new();
            for line in edit.new_text.split_inclusive('\n') {
                let body = line.trim_end_matches(['\r', '\n']);
                match shift.filter(|_| !body.trim_matches([' ', '\t']).is_empty()) {
                    Some(IndentShift::Add(prefix)) => {
                        replacement.push_str(prefix);
                        replacement.push_str(body);
                    }
                    Some(IndentShift::Remove(prefix)) => {
                        let Some(body) = body.strip_prefix(prefix) else { return TolerantMatch::Missing };
                        replacement.push_str(body);
                    }
                    None => replacement.push_str(body),
                }
                if line.ends_with('\n') {
                    replacement.push_str(eol);
                }
            }
            return TolerantMatch::Unique(start..end, replacement);
        }
    }
    TolerantMatch::Missing
}

fn occurrences(haystack: &str, needle: &str) -> i32 {
    if needle.is_empty() {
        return -1;
    }
    let mut count = 0i32;
    let mut from = 0usize;
    loop {
        match haystack[from..].find(needle) {
            None => return count,
            Some(at) => {
                count += 1;
                from += at + needle.len();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applied(content: &str) -> PatchOutcome {
        PatchOutcome::Applied { content: content.into() }
    }

    fn rejected(reason: &str) -> PatchOutcome {
        PatchOutcome::Rejected { reason: reason.into() }
    }

    fn content_of(outcome: &PatchOutcome) -> &str {
        match outcome {
            PatchOutcome::Applied { content } => content,
            PatchOutcome::Rejected { reason } => panic!("verwacht toegepast, gekregen geweigerd: {reason}"),
        }
    }

    #[test]
    fn given_a_unique_indented_crlf_block_when_a_local_model_uses_lf_then_replacement_keeps_the_file_style() {
        let input = "fn demo() {\r\n    first();  \r\n    second();\r\n}\r\n";
        let edits = [Edit::one("first();\nsecond();\n", "first();\nupdated();\n")];
        let (outcome, tolerant) = PatchApplier::apply_with_match(input, &edits);
        assert!(tolerant);
        assert_eq!(outcome, applied("fn demo() {\r\n    first();\r\n    updated();\r\n}\r\n"));
    }

    #[test]
    fn given_two_whitespace_equivalent_blocks_when_an_edit_omits_indentation_then_the_edit_is_refused() {
        let input = "  first();\n  second();\n\n    first();\n    second();\n";
        let edits = [Edit::one("first();\nsecond();", "updated();")];
        assert_eq!(
            PatchApplier::apply(input, &edits),
            rejected("edit 1: multiple whitespace-equivalent matches; include more surrounding text"),
        );
    }

    #[test]
    fn it_applies_one_edit_and_returns_the_whole_new_text() {
        let outcome = PatchApplier::apply("eerste regel\n", &[Edit::one("eerste", "tweede")]);
        assert_eq!(outcome, applied("tweede regel\n"));
    }

    #[test]
    fn it_folds_edits_in_order_each_on_the_result_of_the_previous() {
        let edits = [Edit::one("a", "b"), Edit::one("b", "c")];
        assert_eq!(content_of(&PatchApplier::apply("a\n", &edits)), "c\n");
    }

    #[test]
    fn it_refuses_when_there_are_no_edits() {
        assert_eq!(PatchApplier::apply("iets\n", &[]), rejected("no edits were given"));
    }

    #[test]
    fn it_refuses_an_empty_old_text_with_the_numbered_edit() {
        let edits = [Edit::one("iets", "goed"), Edit::one("", "leeg")];
        assert_eq!(PatchApplier::apply("iets\n", &edits), rejected("edit 2: old_text must not be empty"));
    }

    #[test]
    fn it_names_the_numbered_edit_that_was_not_found() {
        let edits = [Edit::one("iets", "goed"), Edit::one("ontbreekt", "goed")];
        assert_eq!(PatchApplier::apply("iets\n", &edits), rejected("edit 2: old_text was not found"));
    }

    #[test]
    fn it_refuses_an_ambiguous_match_and_offers_the_two_ways_out() {
        let outcome = PatchApplier::apply("x x x\n", &[Edit::one("x", "y")]);
        assert_eq!(outcome, rejected("edit 1: old_text matches 3 times; add surrounding context or set replace_all"));
    }

    #[test]
    fn replace_all_turns_the_refusal_into_a_change_of_every_occurrence() {
        let edit = Edit { old_text: "x".into(), new_text: "y".into(), replace_all: true };
        assert_eq!(content_of(&PatchApplier::apply("x x x\n", &[edit])), "y y y\n");
    }

    #[test]
    fn without_replace_all_only_the_first_occurrence_moves() {
        let edits = [Edit::one("doel", "Vervangen")];
        assert_eq!(content_of(&PatchApplier::apply("kop doel staart\n", &edits)), "kop Vervangen staart\n");
    }

    #[test]
    fn a_needle_appearing_inside_other_words_still_counts_as_multiple_matches() {
        let outcome = PatchApplier::apply("ab ab2 ab3\n", &[Edit::one("ab", "Z")]);
        assert_eq!(outcome, rejected("edit 1: old_text matches 3 times; add surrounding context or set replace_all"));
    }

    #[test]
    fn occurrences_do_not_double_count_an_overlapping_needle() {
        assert_eq!(occurrences("aaaa", "aa"), 2);
        assert_eq!(occurrences("aaa", "aa"), 1);
        assert_eq!(occurrences("niets", "aa"), 0);
        assert_eq!(occurrences("iets", ""), -1);
    }

    #[test]
    fn an_edit_may_insert_and_may_delete() {
        let insert = Edit::one("b\n", "b\nc\n");
        assert_eq!(content_of(&PatchApplier::apply("a\nb\n", &[insert])), "a\nb\nc\n");
        let delete = Edit::one("b\n", "");
        assert_eq!(content_of(&PatchApplier::apply("a\nb\n", &[delete])), "a\n");
    }

    #[test]
    fn utf8_survives_because_counting_is_in_bytes_but_replacing_keeps_characters() {
        let outcome = PatchApplier::apply("café\nnaïef\n", &[Edit::one("naïef", "droog")]);
        assert_eq!(content_of(&outcome), "café\ndroog\n");
    }
}
