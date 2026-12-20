use crate::config::Settings;
use baudet_provider::Provider as InnerProvider;
pub use baudet_provider::{ListingError, Model, LISTING_TIMEOUT};

/// Compatibility wrapper retained while the UI still uses the settings facade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provider {
    inner: InnerProvider,
}

impl Provider {
    pub fn from_base_url(raw: &str) -> Result<Provider, ListingError> {
        InnerProvider::from_base_url(raw).map(|inner| Self { inner })
    }

    pub fn from_settings(settings: &Settings) -> Result<Provider, ListingError> {
        Self::with_key(&settings.base_url, settings.resolved_key())
    }

    pub fn with_key(base_url: &str, api_key: Option<String>) -> Result<Provider, ListingError> {
        InnerProvider::with_key(base_url, api_key).map(|inner| Self { inner })
    }

    pub fn base_url(&self) -> &str {
        self.inner.base_url()
    }

    pub fn api_key(&self) -> Option<&str> {
        self.inner.api_key()
    }

    pub fn models_url(&self) -> String {
        self.inner.models_url()
    }

    pub fn list_models(&self) -> Result<Vec<Model>, ListingError> {
        self.inner.list_models()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_settings_when_a_provider_is_built_then_the_resolved_key_is_forwarded() {
        let typed = Settings {
            base_url: "http://127.0.0.1:1234/v1".into(),
            api_key: Some("typed-key".into()),
            api_key_env_var: "BAUDET_UNSET_TEST_KEY".into(),
            ..Default::default()
        };
        assert_eq!(Provider::from_settings(&typed).unwrap().api_key(), Some("typed-key"));
        let none = Settings {
            base_url: "http://127.0.0.1:1234/v1".into(),
            api_key: None,
            api_key_env_var: "BAUDET_UNSET_TEST_KEY".into(),
            ..Default::default()
        };
        assert_eq!(Provider::from_settings(&none).unwrap().api_key(), None);
    }
}
