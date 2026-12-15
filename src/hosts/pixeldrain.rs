//! Pixeldrain — <https://pixeldrain.com/api> (stan sprawdzony 2026-11-25).
//!
//! Upload:    `PUT https://pixeldrain.com/api/file/<nazwa>`, surowe body, klucz API w haśle
//!            HTTP Basic (nazwa użytkownika dowolna). Uploadu anonimowego już nie ma.
//! Sukces:    `201 {"success":true,"id":"abc123",…}` → link `https://pixeldrain.com/u/abc123`.
//! Błąd:      `{"success":false,"value":"file_too_large","message":"…"}`; `value` jest stałe.
//! Usuwanie:  `DELETE https://pixeldrain.com/api/file/<id>`.
//! Konto:     `GET https://pixeldrain.com/api/user` → `username`, `can_upload`, `subscription.name`.
//! Limit rozmiaru zależy od planu konta, więc sprawdza go serwer.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use reqwest::{
    StatusCode, Url,
    header::{CONTENT_LENGTH, CONTENT_TYPE},
};
use serde_json::Value;

use super::{Access, Account, Config, Host, Limits, Retry, UploadError, UploadSource, Uploaded, retry_after};
use crate::i18n::Message;
use crate::integrity::{Checks, Verification};

const API: &str = "https://pixeldrain.com/api";

pub fn host() -> Arc<dyn Host> {
    Arc::new(Pixeldrain { api: API.to_owned() })
}

struct Pixeldrain {
    api: String,
}

impl Pixeldrain {
    fn key<'a>(&self, config: &'a Config) -> Result<&'a str, UploadError> {
        config.token().ok_or_else(|| UploadError::fatal("Pixeldrain wymaga klucza API. Dodaj go w ustawieniach."))
    }
}

#[async_trait]
impl Host for Pixeldrain {
    fn name(&self) -> &'static str {
        "Pixeldrain"
    }

    fn limits(&self) -> Limits {
        Limits { max_file_size: None, max_parallel: Some(5), min_request_interval: Duration::ZERO }
    }

    fn about(&self) -> &'static str {
        "Wymaga darmowego konta z potwierdzonym e-mailem. Limit rozmiaru zależy od planu."
    }

    fn access(&self) -> Access {
        Access::Required(Account { token_label: "Klucz API", token_url: "https://pixeldrain.com/user/api_keys" })
    }

    async fn upload(
        &self,
        http: &reqwest::Client,
        config: &Config,
        source: UploadSource,
    ) -> Result<Uploaded, UploadError> {
        let key = self.key(config)?;
        if source.file_name.chars().count() > 255 {
            return Err(UploadError::fatal("Nazwa pliku jest dłuższa niż 255 znaków"));
        }
        let mut url =
            Url::parse(&format!("{}/file/", self.api)).map_err(|error| UploadError::fatal(error.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| UploadError::fatal("Zły adres API"))?
            .pop_if_empty()
            .push(&source.file_name);

        let (source, check) = source.track(Checks::Sha256);
        let response = http
            .put(url)
            .basic_auth("", Some(key))
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_LENGTH, source.size)
            .body(source.into_body())
            .send()
            .await
            .map_err(UploadError::network)?;
        let complete = check.completed();
        let reply = ok_reply(response).await?;
        let check = complete?;
        let id = reply["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')));
        let id = id.ok_or_else(|| UploadError::temporary("Pixeldrain nie zwrócił identyfikatora pliku"))?;
        let mut verification = check.verify(&reply)?;
        // Starsza odpowiedź PUT bywa skrócona. Dopytujemy o metadane, nie powtarzamy PUT.
        if verification != Verification::Sha256
            && let Ok(response) =
                http.get(format!("{}/file/{id}/info", self.api)).timeout(Duration::from_secs(8)).send().await
            && !super::verification_limited(&response, &check.progress)
            && let Ok(info) = ok_reply(response).await
            && info["id"].as_str() == Some(id)
        {
            let extra = check.verify(&info)?;
            if extra != Verification::Unverified {
                verification = extra;
            }
        }
        Ok(Uploaded {
            receipt: Some(id.to_owned()),
            verification,
            ..Uploaded::link(format!("https://pixeldrain.com/u/{id}"))
        })
    }

    async fn check(&self, http: &reqwest::Client, config: &Config) -> Result<Message, UploadError> {
        let key = self.key(config)?;
        let response = http
            .get(format!("{}/user", self.api))
            .basic_auth("", Some(key))
            .send()
            .await
            .map_err(UploadError::network)?;
        let user = ok_reply(response).await?;
        if user["can_upload"].as_bool() == Some(false) {
            return Err(UploadError::fatal("Konto nie może jeszcze wysyłać plików. Potwierdź adres e-mail."));
        }
        let name = user["username"].as_str().map_or(Message::Text("konto"), |s| s.to_owned().into());
        Ok(match user["subscription"]["name"].as_str().filter(|plan| !plan.is_empty()) {
            Some(plan) => Message::with("{} · {}", [name, plan.to_owned().into()]),
            None => name,
        })
    }

    async fn delete(&self, http: &reqwest::Client, config: &Config, receipt: &str) -> Result<(), UploadError> {
        let key = self.key(config)?;
        let mut url =
            Url::parse(&format!("{}/file/", self.api)).map_err(|error| UploadError::fatal(error.to_string()))?;
        url.path_segments_mut().map_err(|_| UploadError::fatal("Zły adres API"))?.pop_if_empty().push(receipt);
        let response = http.delete(url).basic_auth("", Some(key)).send().await.map_err(UploadError::network)?;
        match ok_reply(response).await {
            Ok(_) => Ok(()),
            Err(error) if matches!(error.message, Message::Text(NOT_FOUND)) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

const NOT_FOUND: &str = "Pixeldrain nie znalazł pliku";

/// Zwraca odpowiedź przy sukcesie, a przy błędzie tłumaczy stały kod `value`.
async fn ok_reply(response: reqwest::Response) -> Result<Value, UploadError> {
    let status = response.status();
    let retry_after = retry_after(&response);
    let body = response.bytes().await.map_err(UploadError::network)?;
    let reply: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if status.is_success() && reply["success"].as_bool() != Some(false) {
        return Ok(reply);
    }
    Err(describe(status, reply["value"].as_str().unwrap_or_default(), reply["message"].as_str(), retry_after))
}

fn describe(status: StatusCode, value: &str, message: Option<&str>, retry_after: Option<Duration>) -> UploadError {
    let known = match value {
        "authentication_required" => "Pixeldrain wymaga klucza API",
        "authentication_failed" => "Pixeldrain odrzucił klucz API",
        "key_permission_denied" => "Klucz API nie ma uprawnień do tej operacji",
        "forbidden" => "To nie jest plik tego konta",
        "email_address_not_verified" => "Konto nie ma jeszcze potwierdzonego adresu e-mail",
        "file_too_large" => "Plik jest większy, niż pozwala plan konta",
        "no_file" => "Plik jest pusty",
        "name_contains_illegal_character" => "Nazwa pliku zawiera niedozwolone znaki",
        "string_out_of_range" => "Nazwa pliku jest za długa",
        "user_out_of_space" => "Na koncie skończyło się miejsce",
        "too_many_files" => "Na koncie jest za dużo plików",
        "ip_banned" | "account_banned" => "Pixeldrain zablokował wysyłanie z tego konta lub adresu",
        "ip_rate_limit_reached" => "Za dużo żądań z tego adresu IP",
        "read_only_mode_enabled" => "Pixeldrain chwilowo nie przyjmuje plików",
        "writing" => "Pixeldrain nie mógł zapisać pliku",
        "error_reading_input" => "Upload został przerwany",
        "not_found" => NOT_FOUND,
        _ => "",
    };
    let code = status.as_u16();
    let message = match (known, message) {
        ("", Some(message)) => format!("{message} (HTTP {code})").into(),
        ("", None) => Message::with("Nieoczekiwana odpowiedź serwera (HTTP {})", [code.to_string().into()]),
        (known, _) => known.into(),
    };
    let mut error = UploadError::http(status, message, retry_after);
    // Przerwany upload (400) warto powtórzyć mimo kodu 4xx.
    if value == "error_reading_input" && status != StatusCode::TOO_MANY_REQUESTS {
        error.retry = Retry::Safe;
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosts::testing::{client, serve, source};

    fn with_key() -> Config {
        Config { token: Some("klucz-1".into()), ..Config::default() }
    }

    #[tokio::test]
    async fn upload_requires_a_key_before_any_request() {
        let host = Pixeldrain { api: "http://127.0.0.1:9/api".into() };
        let error = host.upload(&client(), &Config::default(), source("a.txt", b"ab")).await.unwrap_err();
        assert!(!error.retryable());
    }

    #[tokio::test]
    async fn upload_puts_raw_body_with_basic_auth() {
        let (base, server) =
            serve(vec![("201 Created", r#"{"success":true,"id":"abc123","name":"a b.txt","size":4}"#.into())]).await;
        let host = Pixeldrain { api: format!("{base}/api") };

        let uploaded = host.upload(&client(), &with_key(), source("a b.txt", b"abcd")).await.unwrap();
        assert_eq!(uploaded.url, "https://pixeldrain.com/u/abc123");
        assert_eq!(uploaded.receipt.as_deref(), Some("abc123"));
        assert_eq!(uploaded.verification, Verification::Size);

        let seen = server.await.unwrap().remove(0);
        assert_eq!(seen.request_line, "put /api/file/a%20b.txt http/1.1");
        // ":klucz-1" w base64
        assert!(seen.headers.contains("authorization: basic omtsdwn6lte="), "{}", seen.headers);
        assert!(seen.headers.contains("content-length: 4"));
        assert_eq!(seen.body, b"abcd");
    }

    #[tokio::test]
    async fn missing_hash_triggers_a_metadata_check_not_another_upload() {
        let (base, server) = serve(vec![
            ("201 Created", r#"{"success":true,"id":"abc123"}"#.into()),
            ("200 OK", r#"{"id":"abc123","size":3,"hash_sha256":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"}"#.into()),
        ]).await;
        let host = Pixeldrain { api: format!("{base}/api") };
        let result = host.upload(&client(), &with_key(), source("test", b"abc")).await.unwrap();
        assert_eq!(result.verification, Verification::Sha256);
        let requests = server.await.unwrap();
        assert_eq!(requests[1].request_line, "get /api/file/abc123/info http/1.1");
    }

    #[tokio::test]
    async fn metadata_rate_limit_keeps_the_upload_and_pauses_the_host() {
        let (base, server) = serve(vec![
            ("201 Created", r#"{"success":true,"id":"abc123","size":3}"#.into()),
            ("429 Too Many Requests\r\nRetry-After: 300", String::new()),
        ])
        .await;
        let host = Pixeldrain { api: format!("{base}/api") };
        let file = source("test", b"abc");
        let progress = file.progress.clone();
        let uploaded = host.upload(&client(), &with_key(), file).await.unwrap();
        assert_eq!(uploaded.url, "https://pixeldrain.com/u/abc123");
        assert_eq!(uploaded.verification, Verification::Size);
        assert_eq!(server.await.unwrap()[1].request_line, "get /api/file/abc123/info http/1.1");
        assert_eq!(progress.cooldown.get(), Some(&Duration::from_secs(300)));
    }

    #[tokio::test]
    async fn wrong_digest_rejects_an_otherwise_successful_response() {
        let (base, _server) = serve(vec![(
            "201 Created",
            format!(r#"{{"success":true,"id":"abc123","size":3,"hash_sha256":"{}"}}"#, "0".repeat(64)),
        )])
        .await;
        let host = Pixeldrain { api: format!("{base}/api") };
        let error = host.upload(&client(), &with_key(), source("test", b"abc")).await.unwrap_err();
        assert!(error.message.polish().contains("SHA-256") && !error.retryable());
    }

    #[tokio::test]
    async fn stable_error_codes_are_translated() {
        let (base, _server) = serve(vec![
            ("401 Unauthorized", r#"{"success":false,"value":"authentication_failed","message":"x"}"#.into()),
            ("413 Payload Too Large", r#"{"success":false,"value":"file_too_large","message":"x"}"#.into()),
            ("500 Internal Server Error", r#"{"success":false,"value":"writing","message":"x"}"#.into()),
        ])
        .await;
        let host = Pixeldrain { api: format!("{base}/api") };

        let key = host.upload(&client(), &with_key(), source("a", b"ab")).await.unwrap_err();
        assert_eq!((key.message.polish().as_str(), key.retryable()), ("Pixeldrain odrzucił klucz API", false));
        let size = host.upload(&client(), &with_key(), source("a", b"ab")).await.unwrap_err();
        assert!(!size.retryable());
        let disk = host.upload(&client(), &with_key(), source("a", b"ab")).await.unwrap_err();
        assert!(disk.retryable());
    }

    #[tokio::test]
    async fn check_reports_unverified_accounts() {
        let (base, _server) = serve(vec![
            ("200 OK", r#"{"username":"jan","can_upload":true,"subscription":{"name":"Free"}}"#.into()),
            ("200 OK", r#"{"username":"ola","can_upload":false,"subscription":{"name":"Free"}}"#.into()),
        ])
        .await;
        let host = Pixeldrain { api: format!("{base}/api") };
        assert_eq!(host.check(&client(), &with_key()).await.unwrap().polish(), "jan · Free");
        assert!(host.check(&client(), &with_key()).await.is_err());
    }

    #[tokio::test]
    async fn delete_treats_a_missing_file_as_done() {
        let (base, server) = serve(vec![(
            "404 Not Found",
            r#"{"success":false,"value":"not_found","message":"The entity you requested could not be found"}"#.into(),
        )])
        .await;
        let host = Pixeldrain { api: format!("{base}/api") };
        host.delete(&client(), &with_key(), "abc123").await.unwrap();
        assert_eq!(server.await.unwrap()[0].request_line, "delete /api/file/abc123 http/1.1");
    }
}
