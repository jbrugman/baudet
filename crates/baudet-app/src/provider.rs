use baudet_backend::protocol::Protocol;
use baudet_backend::provider::BackendProviderAdapter;
use baudet_backend::transport::{Endpoint, ResponsesBackend};
use baudet_backend::Backend;
use std::sync::Arc;

pub fn configured_backend(
    settings: &baudet_settings::Settings,
    endpoint: Endpoint,
) -> Result<Arc<dyn Backend>, String> {
    let use_provider_adapter = endpoint.protocol == Protocol::Responses;
    let backend = ResponsesBackend::with_sampling(
        endpoint,
        settings.reasoning.clone(),
        Some(settings.temperature),
        settings.top_p,
    )
    .map_err(|error| error.to_string())?;
    let backend: Arc<dyn Backend> = Arc::new(backend);
    if use_provider_adapter {
        Ok(Arc::new(BackendProviderAdapter::new(backend)) as Arc<dyn Backend>)
    } else {
        Ok(backend)
    }
}

pub fn endpoint_from_settings(settings: &baudet_settings::Settings) -> Result<Endpoint, String> {
    let key = settings.resolved_key();
    let provider =
        baudet_provider::Provider::with_key(&settings.base_url, key.clone()).map_err(|error| error.to_string())?;
    let dialect = settings
        .protocol_word()
        .and_then(Protocol::from_word)
        .ok_or("no protocol chosen; use Scan endpoint in settings")?;
    Ok(Endpoint {
        base_url: provider.base_url().to_string(),
        credential: match key {
            Some(value) => baudet_backend::transport::Credential::typed(value),
            None => baudet_backend::transport::Credential::none(),
        },
        protocol: dialect,
        model: settings.model.clone().unwrap_or_default(),
        store: false,
        thinking_template: settings.thinking_template,
    })
}
