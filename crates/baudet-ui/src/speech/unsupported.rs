use super::EventSender;

pub(crate) struct Recorder;

impl Recorder {
    pub(crate) fn new(_events: EventSender) -> Self {
        Self
    }

    pub(crate) fn supported(&self) -> bool {
        false
    }

    pub(crate) fn supported_locale_ids() -> Vec<String> {
        Vec::new()
    }

    pub(crate) fn set_generation(&mut self, _generation: u64) {}

    pub(crate) fn start(&mut self, _ctx: &egui::Context, _locale: Option<&str>) -> Result<(), String> {
        Ok(())
    }

    pub(crate) fn stop(&mut self) {}

    pub(crate) fn pump(&mut self, _locale: Option<&str>) {}
}
