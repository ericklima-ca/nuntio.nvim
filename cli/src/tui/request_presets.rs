use std::sync::OnceLock;

use serde::Deserialize;

use crate::document::RequestBlock;
use crate::protocol::Protocol;

#[derive(Deserialize)]
pub(crate) struct RequestPreset {
    pub label: String,
    path: String,
    path_suffix: String,
    root_alias: Option<String>,
    pub body: String,
}

impl RequestPreset {
    pub fn default_url(&self) -> String {
        format!("{{{{openaiBaseUrl}}}}{}", self.path)
    }
}

pub(crate) fn request_presets() -> &'static [RequestPreset] {
    static PRESETS: OnceLock<Vec<RequestPreset>> = OnceLock::new();
    PRESETS.get_or_init(|| {
        serde_json::from_str(include_str!("../../presets/request_presets.json"))
            .expect("valid built-in request presets")
    })
}

pub(crate) fn body_preset(block: &RequestBlock) -> Option<&'static RequestPreset> {
    if block.protocol != Protocol::Http
        || !block.method.eq_ignore_ascii_case("POST")
        || !block.body.trim().is_empty()
        || block.body_file.is_some()
    {
        return None;
    }

    let url = block.url.trim().split(['?', '#']).next()?;
    let path = if let Some(authority) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        &authority[authority.find('/')?..]
    } else if url.starts_with("{{") {
        url.split_once("}}")?.1
    } else {
        url
    };
    if !path.starts_with('/') {
        return None;
    }

    let path = path.trim_end_matches('/');
    request_presets().iter().find(|preset| {
        path.ends_with(&preset.path_suffix) || preset.root_alias.as_deref() == Some(path)
    })
}
