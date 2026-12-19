//! Извлечение публичного client_id из скриптов soundcloud.com.

use std::sync::LazyLock;

use regex::Regex;
use url::Url;

use super::ApiError;

static CLIENT_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"client_id\s*:\s*"([A-Za-z0-9]{32})""#).unwrap());
static SCRIPT_SRC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<script[^>]*\ssrc="([^"]+\.js)""#).unwrap());

/// Ищет `client_id:"<32 символа>"` в тексте скрипта.
pub fn extract(text: &str) -> Option<String> {
    CLIENT_ID.captures(text).map(|c| c[1].to_string())
}

/// Загружает главную страницу и ищет client_id в её скриптах, начиная с последних.
pub async fn fetch(http: &reqwest::Client, base_web: &Url) -> Result<String, ApiError> {
    let html = http.get(base_web.clone()).send().await?.error_for_status()?.text().await?;
    let scripts: Vec<Url> = SCRIPT_SRC
        .captures_iter(&html)
        .filter_map(|c| base_web.join(&c[1]).ok())
        .collect();
    for src in scripts.iter().rev() {
        let Ok(resp) = http.get(src.clone()).send().await else { continue };
        let Ok(text) = resp.text().await else { continue };
        if let Some(id) = extract(&text) {
            return Ok(id);
        }
    }
    Err(ApiError::Parse("client_id не найден в скриптах сайта".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_client_id_from_js() {
        let js = r#"var a=1;e.exports={client_id:"abcdefghijklmnopqrstuvwxyz123456",env:"production"}"#;
        assert_eq!(extract(js).as_deref(), Some("abcdefghijklmnopqrstuvwxyz123456"));
    }

    #[test]
    fn extract_none_when_absent() {
        assert_eq!(extract("var client_id = short;"), None);
    }
}
