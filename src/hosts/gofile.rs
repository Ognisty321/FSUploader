//! Gofile — <https://gofile.io/api> (stan sprawdzony 2026-11-25; API jest w wersji beta).
//!
//! Upload:    `POST https://upload.gofile.io/uploadfile` (albo `upload-<region>.gofile.io`),
//!            multipart: `folderId` (opcjonalnie) i `file`; token w `Authorization: Bearer`.
//! Sukces:    `{"status":"ok","data":{"id":…,"parentFolder":…,"downloadPage":"https://gofile.io/d/…",…}}`
//! Błąd:      `{"status":"error-…"}`. O wyniku decyduje pole `status`, nie sam kod HTTP.
//! Konta:     każdy plik należy do jakiegoś konta. Bez tokenu tworzymy jedno konto gościa
//!            na sesję (`POST https://api.gofile.io/accounts`) — dokumentacja prosi, żeby nie
//!            zakładać konta przy każdym pliku — i jego tokenem można potem usuwać pliki.
//!            Bez `folderId` każdy plik trafia do nowego publicznego folderu z własnym linkiem.
//! Usuwanie:  `DELETE https://api.gofile.io/contents` z `{"contentsId":"…"}`.
//! Sprawdzenie tokenu: `GET https://api.gofile.io/accounts/getid` → `data.email`, `data.tier`.
//! Limity:    rozmiar pliku bez limitu; limity żądań są niejawne, więc kolejka jest ostrożna.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use reqwest::{StatusCode, multipart::Form};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{
    Access, Account, Config, Field, FieldKind, Host, Limits, Retry, UploadError, UploadSource, Uploaded, retry_after,
};
use crate::i18n::Message;
use crate::integrity::Checks;

const API: &str = "https://api.gofile.io";

const REGIONS: &[(&str, &str)] = &[
    ("", "Automatycznie (najbliższy)"),
    ("eu-par", "Europa (Paryż)"),
    ("na-phx", "Ameryka Płn. (Phoenix)"),
    ("na-nyc", "Ameryka Płn. (Nowy Jork)"),
    ("ap-sgp", "Azja (Singapur)"),
    ("ap-hkg", "Azja (Hongkong)"),
    ("ap-tyo", "Azja (Tokio)"),
    ("ap-syd", "Australia (Sydney)"),
    ("sa-sao", "Ameryka Płd. (São Paulo)"),
];

const FIELDS: &[Field] = &[
    Field {
        key: "region",
        label: "Serwer uploadu",
        hint: "Zmień, jeśli wysyłanie jest wolne.",
        kind: FieldKind::Choice(REGIONS),
        account_only: false,
    },
    Field {
        key: "folder",
        label: "Folder docelowy (ID)",
        hint: "Puste pole: każdy plik dostaje osobny folder i link.",
        kind: FieldKind::Text { placeholder: "np. 9f8e7d6c-5b4a-3928-1716-151413121110" },
        account_only: true,
    },
];

pub fn host() -> Arc<dyn Host> {
    Arc::new(Gofile::new(API, None))
}

struct Gofile {
    api: String,
    /// Stały adres uploadu (testy); `None` = adres wynikający z regionu.
    upload: Option<String>,
    /// Token konta gościa używanego w tej sesji do uploadów bez konta.
    guest: Mutex<Option<String>>,
}

impl Gofile {
    fn new(api: &str, upload: Option<String>) -> Self {
        Self { api: api.to_owned(), upload, guest: Mutex::new(None) }
    }

    fn upload_url(&self, region: Option<&str>) -> String {
        if let Some(url) = &self.upload {
            return url.clone();
        }
        match region.filter(|region| REGIONS.iter().any(|(value, _)| value == region)) {
            Some(region) => format!("https://upload-{region}.gofile.io/uploadfile"),
            None => "https://upload.gofile.io/uploadfile".to_owned(),
        }
    }

    /// Token konta gościa — zakładany raz, przy pierwszym uploadzie bez konta.
    /// Równoległe uploady czekają na blokadzie, więc powstaje dokładnie jedno konto.
    async fn guest_token(&self, http: &reqwest::Client) -> Result<String, UploadError> {
        let mut guest = self.guest.lock().await;
        if let Some(token) = guest.as_ref() {
            return Ok(token.clone());
        }
        let response =
            http.post(format!("{}/accounts", self.api)).json(&json!({})).send().await.map_err(UploadError::network)?;
        let data = ok_data(response).await?;
        let token = data["token"].as_str().filter(|token| !token.is_empty());
        let token = token.ok_or_else(|| UploadError::temporary("Gofile nie założył konta gościa"))?.to_owned();
        *guest = Some(token.clone());
        Ok(token)
    }

    async fn forget_guest(&self, token: &str) {
        let mut guest = self.guest.lock().await;
        if guest.as_deref() == Some(token) {
            *guest = None;
        }
    }
}

#[async_trait]
impl Host for Gofile {
    fn name(&self) -> &'static str {
        "Gofile"
    }

    fn limits(&self) -> Limits {
        Limits { max_file_size: None, max_parallel: Some(6), min_request_interval: Duration::from_millis(250) }
    }

    fn about(&self) -> &'static str {
        "Bez konta pliki trafiają na tymczasowe konto gościa tej sesji, więc można je potem usunąć z historii."
    }

    fn access(&self) -> Access {
        Access::Optional(Account { token_label: "Token API", token_url: "https://gofile.io/myprofile" })
    }

    fn fields(&self) -> &'static [Field] {
        FIELDS
    }

    async fn upload(
        &self,
        http: &reqwest::Client,
        config: &Config,
        source: UploadSource,
    ) -> Result<Uploaded, UploadError> {
        let (token, guest) = match config.token() {
            Some(token) => (token.to_owned(), false),
            None => (self.guest_token(http).await?, true),
        };
        let folder = config.token().and(config.get("folder"));

        // `folderId` przed plikiem: serwer zna folder, zanim zacznie przyjmować dane.
        let mut form = Form::new();
        if let Some(folder) = folder {
            form = form.text("folderId", folder.to_owned());
        }
        let (source, check) = source.track(Checks::Sha256AndMd5);
        let form = form.part("file", source.into_part());

        let response = http
            .post(self.upload_url(config.get("region")))
            .bearer_auth(&token)
            .multipart(form)
            .send()
            .await
            .map_err(UploadError::network)?;

        let complete = check.completed();
        let data = match ok_data(response).await {
            Ok(data) => data,
            Err(error) if guest && matches!(error.message, Message::Text(TOKEN_REJECTED)) => {
                // Konto gościa wygasło: następna próba założy nowe.
                self.forget_guest(&token).await;
                return Err(UploadError::rejected("Gofile odrzucił konto gościa"));
            }
            Err(error) => return Err(error),
        };

        let verification = complete?.verify(&data)?;
        let text = |key: &str| data[key].as_str().filter(|value| !value.is_empty()).map(str::to_owned);
        let url = text("downloadPage")
            .filter(|url| super::is_file_url(url))
            .ok_or_else(|| UploadError::temporary("Gofile nie zwrócił linku"))?;
        // Własny folder pliku usuwamy w całości; we wskazanym folderze — tylko sam plik.
        let content = if folder.is_some() { text("id") } else { text("parentFolder").or_else(|| text("id")) };
        let receipt = content.map(|content| if guest { format!("{content} {token}") } else { content });
        Ok(Uploaded { receipt, verification, ..Uploaded::link(url) })
    }

    async fn check(&self, http: &reqwest::Client, config: &Config) -> Result<Message, UploadError> {
        let token = config.token().ok_or_else(|| UploadError::fatal("Wpisz token API"))?;
        let response = http
            .get(format!("{}/accounts/getid", self.api))
            .bearer_auth(token)
            .send()
            .await
            .map_err(UploadError::network)?;
        let data = ok_data(response).await?;
        let tier = match data["tier"].as_str().unwrap_or_default() {
            "guest" => Message::Text("konto gościa"),
            "standard" => "konto darmowe".into(),
            "premium" => "Premium".into(),
            other => other.to_owned().into(),
        };
        Ok(match data["email"].as_str().filter(|email| !email.is_empty()) {
            Some(email) => Message::with("{} · {}", [email.to_owned().into(), tier]),
            None => tier,
        })
    }

    async fn delete(&self, http: &reqwest::Client, config: &Config, receipt: &str) -> Result<(), UploadError> {
        let (content, token) = match receipt.split_once(' ') {
            Some((content, token)) => (content, Some(token)),
            None => (receipt, config.token()),
        };
        let token =
            token.ok_or_else(|| UploadError::fatal("Plik wysłano z konta. Wpisz jego token w ustawieniach."))?;
        let response = http
            .delete(format!("{}/contents", self.api))
            .bearer_auth(token)
            .json(&json!({ "contentsId": content }))
            .send()
            .await
            .map_err(UploadError::network)?;
        match ok_data(response).await {
            Ok(_) => Ok(()),
            // Pliku już nie ma — cel osiągnięty.
            Err(error) if matches!(error.message, Message::Text(NOT_FOUND)) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

const TOKEN_REJECTED: &str = "Gofile odrzucił token";
const NOT_FOUND: &str = "Gofile nie znalazł pliku ani folderu";

/// Czyta odpowiedź w kopercie `{"status":…, "data":…}` i zwraca `data` przy `status == "ok"`.
async fn ok_data(response: reqwest::Response) -> Result<Value, UploadError> {
    let status = response.status();
    let retry_after = retry_after(&response);
    let body = response.bytes().await.map_err(UploadError::network)?;
    let reply: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    match reply["status"].as_str() {
        Some("ok") if status.is_success() => Ok(reply["data"].clone()),
        Some("ok") => Err(UploadError::http(
            status,
            Message::with("Niespójna odpowiedź Gofile (HTTP {})", [status.as_u16().to_string().into()]),
            retry_after,
        )),
        Some(code) => Err(describe(status, code, retry_after)),
        None if status.is_success() => Err(UploadError::temporary("Nieoczekiwana odpowiedź serwera")),
        None => Err(UploadError::http(
            status,
            Message::with("Błąd po stronie {} (HTTP {})", ["Gofile".into(), status.as_u16().to_string().into()]),
            retry_after,
        )),
    }
}

fn describe(status: StatusCode, code: &str, retry_after: Option<std::time::Duration>) -> UploadError {
    if status == StatusCode::TOO_MANY_REQUESTS || code == "error-rateLimit" {
        return UploadError {
            message: "Za dużo żądań, Gofile prosi o przerwę".into(),
            retry: Retry::RateLimited,
            retry_after: retry_after.or(Some(Duration::from_secs(30))),
        };
    }
    let fatal = UploadError::fatal;
    match code {
        "error-token" => fatal(TOKEN_REJECTED),
        "error-limits" => fatal("Przekroczono limit konta (miejsce albo liczba plików)"),
        "error-notPremium" => fatal("Ta funkcja Gofile wymaga konta Premium"),
        "error-notFound" => fatal(NOT_FOUND),
        "error-owner" | "error-notOwner" | "error-accountId" => fatal("Ten folder należy do innego konta"),
        "error-protectedFolder" => fatal("Tego folderu nie można usunąć"),
        code if code.starts_with("error-folder") || code == "error-field" => {
            fatal("Nieprawidłowy identyfikator folderu docelowego")
        }
        code => UploadError::http(
            status,
            Message::with("Gofile odrzucił żądanie ({})", [code.to_owned().into()]),
            retry_after,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosts::testing::{client, serve, source};

    fn account(token: &str, folder: Option<&str>) -> Config {
        let mut config = Config { token: Some(token.into()), ..Config::default() };
        if let Some(folder) = folder {
            config.values.insert("folder".into(), folder.into());
        }
        config
    }

    const UPLOADED: &str = r#"{"status":"ok","data":{"id":"file-1","type":"file","name":"a.txt","parentFolder":"folder-1","parentFolderCode":"x7k2p9Qm","downloadPage":"https://gofile.io/d/x7k2p9Qm","code":"Qp9w8eR7","size":4}}"#;

    #[tokio::test]
    async fn anonymous_upload_creates_one_guest_account_and_reuses_it() {
        let (base, server) = serve(vec![
            (
                "200 OK",
                r#"{"status":"ok","data":{"id":"acc","rootFolder":"root","tier":"guest","token":"guest-1"}}"#.into(),
            ),
            ("200 OK", UPLOADED.into()),
            ("200 OK", UPLOADED.into()),
        ])
        .await;
        let host = Gofile::new(&base, Some(format!("{base}/uploadfile")));

        let first = host.upload(&client(), &Config::default(), source("a.txt", b"abcd")).await.unwrap();
        assert_eq!(first.url, "https://gofile.io/d/x7k2p9Qm");
        assert_eq!(first.verification, crate::integrity::Verification::Size);
        // Własny folder pliku i token gościa — tym da się później usunąć plik.
        assert_eq!(first.receipt.as_deref(), Some("folder-1 guest-1"));
        host.upload(&client(), &Config::default(), source("b.txt", b"efgh")).await.unwrap();

        let seen = server.await.unwrap();
        assert_eq!(seen[0].request_line, "post /accounts http/1.1");
        assert_eq!(seen[0].body, b"{}");
        for upload in &seen[1..] {
            assert_eq!(upload.request_line, "post /uploadfile http/1.1");
            assert!(upload.headers.contains("authorization: bearer guest-1"), "{}", upload.headers);
            assert!(upload.headers.contains("content-length:"), "{}", upload.headers);
            assert!(!upload.headers.contains("transfer-encoding"), "{}", upload.headers);
            assert!(!String::from_utf8_lossy(&upload.body).contains("folderId"));
        }
        assert!(String::from_utf8_lossy(&seen[1].body).contains("abcd"));
    }

    #[tokio::test]
    async fn account_upload_into_a_folder_sends_folder_first_and_keeps_file_id() {
        let (base, server) = serve(vec![("200 OK", UPLOADED.into())]).await;
        let host = Gofile::new(&base, Some(format!("{base}/uploadfile")));

        let uploaded =
            host.upload(&client(), &account("moj-token", Some("folder-9")), source("a.txt", b"abcd")).await.unwrap();
        assert_eq!(uploaded.receipt.as_deref(), Some("file-1"));

        let seen = server.await.unwrap().remove(0);
        assert!(seen.headers.contains("authorization: bearer moj-token"), "{}", seen.headers);
        let body = String::from_utf8_lossy(&seen.body);
        let folder = body.find("name=\"folderId\"").expect("pole folderId");
        let file = body.find("name=\"file\"").expect("pole file");
        assert!(folder < file, "{body}");
        assert!(body.contains("folder-9") && body.contains("filename=\"a.txt\"") && body.contains("abcd"));
    }

    #[tokio::test]
    async fn folder_is_ignored_without_an_account() {
        let config = Config { values: [("folder".to_owned(), "folder-9".to_owned())].into(), ..Config::default() };
        let (base, server) = serve(vec![
            ("200 OK", r#"{"status":"ok","data":{"token":"guest-1"}}"#.into()),
            ("200 OK", UPLOADED.into()),
        ])
        .await;
        Gofile::new(&base, Some(format!("{base}/uploadfile")))
            .upload(&client(), &config, source("a.txt", b"abcd"))
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&server.await.unwrap()[1].body).contains("folderId"));
    }

    #[tokio::test]
    async fn link_with_wrong_size_is_not_a_success() {
        let (base, _server) = serve(vec![("200 OK", UPLOADED.into())]).await;
        let host = Gofile::new(&base, Some(format!("{base}/uploadfile")));
        let error = host.upload(&client(), &account("t", None), source("a.txt", b"abcdef")).await.unwrap_err();
        assert!(!error.retryable());
        assert!(error.message.polish().contains("Rozmiar"));
    }

    #[tokio::test]
    async fn invalid_link_or_http_error_is_not_a_success_even_if_status_is_ok() {
        let (base, _server) = serve(vec![
            ("200 OK", UPLOADED.replace("https://gofile.io/d/x7k2p9Qm", "missing")),
            ("502 Bad Gateway", UPLOADED.into()),
        ])
        .await;
        let host = Gofile::new(&base, Some(format!("{base}/uploadfile")));
        for _ in 0..2 {
            let error = host.upload(&client(), &account("t", None), source("a.txt", b"abcd")).await.unwrap_err();
            assert_eq!(error.retry, Retry::IfIncomplete);
        }
    }

    #[tokio::test]
    async fn errors_follow_the_status_field() {
        let (base, _server) = serve(vec![
            ("429 Too Many Requests", r#"{"status":"error-rateLimit","data":{}}"#.into()),
            ("200 OK", r#"{"status":"error-limits","data":{}}"#.into()),
            ("401 Unauthorized", r#"{"status":"error-token","data":{}}"#.into()),
        ])
        .await;
        let host = Gofile::new(&base, Some(format!("{base}/uploadfile")));
        let config = account("t", None);

        let limited = host.upload(&client(), &config, source("a", b"ab")).await.unwrap_err();
        assert_eq!(limited.retry, Retry::RateLimited);
        let quota = host.upload(&client(), &config, source("a", b"ab")).await.unwrap_err();
        assert!(!quota.retryable(), "error-limits przy HTTP 200 to też błąd");
        let token = host.upload(&client(), &config, source("a", b"ab")).await.unwrap_err();
        assert!(!token.retryable());
        assert_eq!(token.message.polish(), TOKEN_REJECTED);
    }

    #[tokio::test]
    async fn delete_uses_the_guest_token_from_the_receipt() {
        let (base, server) = serve(vec![("200 OK", r#"{"status":"ok","data":{}}"#.into())]).await;
        let host = Gofile::new(&base, None);
        host.delete(&client(), &Config::default(), "folder-1 guest-1").await.unwrap();

        let seen = server.await.unwrap().remove(0);
        assert_eq!(seen.request_line, "delete /contents http/1.1");
        assert!(seen.headers.contains("authorization: bearer guest-1"));
        assert_eq!(seen.body, br#"{"contentsId":"folder-1"}"#);
    }

    #[tokio::test]
    async fn check_describes_the_account() {
        let (base, _server) = serve(vec![(
            "200 OK",
            r#"{"status":"ok","data":{"id":"x","email":"jan@example.com","tier":"premium"}}"#.into(),
        )])
        .await;
        let text = Gofile::new(&base, None).check(&client(), &account("t", None)).await.unwrap();
        assert_eq!(text.polish(), "jan@example.com · Premium");
    }

    #[test]
    fn region_picks_the_regional_endpoint() {
        let host = Gofile::new(API, None);
        assert_eq!(host.upload_url(None), "https://upload.gofile.io/uploadfile");
        assert_eq!(host.upload_url(Some("eu-par")), "https://upload-eu-par.gofile.io/uploadfile");
        assert_eq!(host.upload_url(Some("nieznany")), "https://upload.gofile.io/uploadfile");
    }

    /// Prawdziwy upload małego pliku jako gość. Uruchamiany tylko ręcznie:
    /// `cargo test -- --ignored gofile::tests::live --nocapture`
    #[tokio::test]
    #[ignore = "wysyła plik na prawdziwy serwer"]
    async fn live() {
        let host = Gofile::new(API, None);
        let uploaded = host.upload(&client(), &Config::default(), source("upload-test.txt", b"upload test\n")).await;
        let uploaded = uploaded.unwrap();
        println!("link: {}", uploaded.url);
        host.delete(&client(), &Config::default(), uploaded.receipt.as_deref().unwrap()).await.unwrap();
        println!("usunięto");
    }
}
