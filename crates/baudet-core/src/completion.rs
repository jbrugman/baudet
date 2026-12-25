//! Internal completion markers in model output.

pub const FINAL_DONE: &str = "[[BAUDET_DONE]]";
pub const FINAL_BLOCKED: &str = "[[BAUDET_BLOCKED]]";
const FINAL_MARKERS: [&str; 2] = [FINAL_DONE, FINAL_BLOCKED];

pub fn hide_completion_markers(text: &mut String) {
    let trailing = FINAL_MARKERS.iter().any(|marker| text.trim_end().ends_with(marker));
    for marker in FINAL_MARKERS {
        if text.contains(marker) {
            *text = text.replace(marker, "");
        }
    }
    if trailing {
        text.truncate(text.trim_end().len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_text_with_a_trailing_marker_when_markers_are_hidden_then_only_the_answer_remains() {
        let mut text = "het antwoord [[BAUDET_DONE]]\n".to_string();
        hide_completion_markers(&mut text);
        assert_eq!(text, "het antwoord");
    }

    #[test]
    fn given_text_without_a_trailing_marker_when_markers_are_hidden_then_its_trailing_space_is_kept() {
        let mut text = "een deel [[BAUDET_BLOCKED]] en meer ".to_string();
        hide_completion_markers(&mut text);
        assert_eq!(text, "een deel  en meer ");
    }
}
