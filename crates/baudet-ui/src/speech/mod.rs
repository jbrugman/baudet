#[cfg(all(target_os = "macos", not(test)))]
mod macos;
#[cfg(all(not(target_os = "macos"), not(test)))]
mod unsupported;

use std::sync::mpsc;

#[cfg(all(target_os = "macos", not(test)))]
type Platform = macos::Recorder;
#[cfg(all(not(target_os = "macos"), not(test)))]
type Platform = unsupported::Recorder;

pub(crate) type EventSender = mpsc::Sender<(u64, SpeechEvent)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SpeechLocale {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
}

const SPEECH_LOCALES: &[SpeechLocale] = &[
    SpeechLocale { id: "nl-NL", label: "Nederlands (Nederland)" },
    SpeechLocale { id: "nl-BE", label: "Nederlands (België)" },
    SpeechLocale { id: "en-GB", label: "English (UK)" },
    SpeechLocale { id: "en-US", label: "English (US)" },
    SpeechLocale { id: "fr-FR", label: "Français (France)" },
    SpeechLocale { id: "de-DE", label: "Deutsch (Deutschland)" },
    SpeechLocale { id: "es-ES", label: "Español (España)" },
];

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) enum SpeechEvent {
    Transcript(String),
    Finished,
    Error(String),
}

pub(crate) struct Speech {
    platform: Platform,
    events: mpsc::Receiver<(u64, SpeechEvent)>,
    generation: u64,
    listening: bool,
    locale: Option<String>,
}

#[cfg(test)]
mod test_double {
    use super::{EventSender, SpeechEvent};

    pub(crate) struct Recorder {
        events: EventSender,
        supported: bool,
        generation: u64,
    }

    impl Recorder {
        pub(crate) fn new(events: EventSender) -> Self {
            Self { events, supported: false, generation: 0 }
        }

        pub(crate) fn with_supported(events: EventSender, supported: bool) -> Self {
            Self { events, supported, generation: 0 }
        }

        pub(crate) fn supported(&self) -> bool {
            self.supported
        }

        pub(crate) fn supported_locale_ids() -> Vec<String> {
            vec!["nl-NL".into(), "en-GB".into(), "en-US".into()]
        }

        pub(crate) fn set_generation(&mut self, generation: u64) {
            self.generation = generation;
        }

        pub(crate) fn start(&mut self, _ctx: &egui::Context, _locale: Option<&str>) -> Result<(), String> {
            Ok(())
        }

        pub(crate) fn stop(&mut self) {}

        pub(crate) fn pump(&mut self, _locale: Option<&str>) {}

        #[cfg(test)]
        pub(crate) fn emit(&self, event: SpeechEvent) {
            let _ = self.events.send((self.generation, event));
        }
    }
}

#[cfg(test)]
type Platform = test_double::Recorder;

impl Speech {
    pub(crate) fn new() -> Self {
        let (tx, events) = mpsc::channel();
        Self { platform: Platform::new(tx), events, generation: 0, listening: false, locale: None }
    }

    #[cfg(test)]
    pub(crate) fn test_double(supported: bool) -> (Self, EventSender) {
        let (tx, events) = mpsc::channel();
        (
            Self {
                platform: Platform::with_supported(tx.clone(), supported),
                events,
                generation: 0,
                listening: false,
                locale: None,
            },
            tx,
        )
    }

    pub(crate) fn available_locales() -> Vec<SpeechLocale> {
        let supported = Platform::supported_locale_ids();
        SPEECH_LOCALES.iter().copied().filter(|locale| supported.iter().any(|id| id == locale.id)).collect()
    }

    #[cfg(test)]
    pub(crate) fn locale(&self) -> Option<&str> {
        self.locale.as_deref()
    }

    pub(crate) fn set_locale(&mut self, locale: Option<String>) {
        if self.locale != locale {
            self.stop();
            self.locale = locale;
        }
    }

    #[cfg(test)]
    pub(crate) fn emit(&self, event: SpeechEvent) {
        self.platform.emit(event);
    }

    pub(crate) fn supported(&self) -> bool {
        self.platform.supported()
    }

    pub(crate) fn listening(&self) -> bool {
        self.listening
    }

    pub(crate) fn start(&mut self, ctx: &egui::Context) -> Result<(), String> {
        if self.listening {
            return Ok(());
        }
        self.generation += 1;
        self.platform.set_generation(self.generation);
        self.platform.start(ctx, self.locale.as_deref())?;
        self.listening = true;
        Ok(())
    }

    pub(crate) fn stop(&mut self) {
        if self.listening {
            self.platform.stop();
            self.listening = false;
        }
    }

    pub(crate) fn poll(&mut self) -> Option<SpeechEvent> {
        self.platform.pump(self.locale.as_deref());
        loop {
            let (generation, event) = self.events.try_recv().ok()?;
            if generation != self.generation {
                continue;
            }
            if matches!(event, SpeechEvent::Finished | SpeechEvent::Error(_)) {
                self.listening = false;
            }
            return Some(event);
        }
    }
}

pub(crate) fn dictated_text(base: &str, transcript: &str) -> String {
    let transcript = transcript.trim();
    if transcript.is_empty() {
        return base.to_owned();
    }
    let base = base.trim_end();
    if base.is_empty() {
        transcript.to_owned()
    } else {
        format!("{base} {transcript}")
    }
}

#[cfg(test)]
mod tests {
    use super::{dictated_text, Speech, SpeechLocale};

    #[test]
    fn given_an_empty_composer_when_dictation_arrives_then_it_becomes_the_input() {
        assert_eq!(dictated_text("", "  open the README  "), "open the README");
    }

    #[test]
    fn given_existing_text_when_dictation_arrives_then_the_transcript_is_appended_with_a_space() {
        assert_eq!(dictated_text("Please ", "summarize this"), "Please summarize this");
    }

    #[test]
    fn given_a_new_partial_transcript_when_it_replaces_the_previous_one_then_the_base_stays_intact() {
        let base = "Fix the bug";
        let first = dictated_text(base, "in the parser");
        let second = dictated_text(base, "in the speech module");
        assert_eq!(first, "Fix the bug in the parser");
        assert_eq!(second, "Fix the bug in the speech module");
    }

    #[test]
    fn given_silence_when_a_transcript_arrives_then_the_input_does_not_change() {
        assert_eq!(dictated_text("hello", "   "), "hello");
    }

    #[test]
    fn given_only_some_locales_are_supported_when_available_locales_are_listed_then_others_are_omitted() {
        assert_eq!(
            Speech::available_locales(),
            vec![
                SpeechLocale { id: "nl-NL", label: "Nederlands (Nederland)" },
                SpeechLocale { id: "en-GB", label: "English (UK)" },
                SpeechLocale { id: "en-US", label: "English (US)" },
            ]
        );
    }

    #[test]
    fn given_active_dictation_when_the_speech_locale_changes_then_listening_stops_and_the_new_locale_is_kept() {
        let (mut speech, _events) = Speech::test_double(true);
        let ctx = egui::Context::default();
        speech.start(&ctx).unwrap();
        assert!(speech.listening());

        speech.set_locale(Some("nl-NL".into()));

        assert!(!speech.listening());
        assert_eq!(speech.locale(), Some("nl-NL"));
    }
}
