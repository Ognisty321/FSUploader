//! BuzzHeavier — <https://buzzheavier.com/developers> (stan sprawdzony 2026-11-25).
//!
//! Upload:    `PUT https://w.buzzheavier.com/<nazwa>`, surowe body; opcjonalnie
//!            `?locationId=<id>` i `?note=<base64>`. Z kontem: `PUT …/<parentId>/<nazwa>`
//!            i nagłówek `Authorization: Bearer <ID konta>`.
//! Odpowiedź: `201 {"code":201,"data":{"id":"h08bg9rmiu16","name":"…","size":12,"expiry":"…",…}}`
//!            (sprawdzone prawdziwym uploadem 12 bajtów, bo dokumentacja nie podaje przykładu);
//!            link to `https://buzzheavier.com/<id>`. Błąd: `{"code":401,"error":"Unauthorized"}`.
//! Konto:     `GET https://buzzheavier.com/api/account`; katalog główny: `GET /api/fs`.
//! Limity:    bez limitu rozmiaru; strona wysyła najwyżej 5 plików naraz.
//! Usuwanie plików nie jest opisane w API, więc go nie oferujemy.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use reqwest::{
    Url,
    header::{CONTENT_LENGTH, CONTENT_TYPE},
};
use serde_json::Value;
use tokio::sync::Mutex;

use super::{
    Access, Account, Config, Field, FieldKind, Host, Limits, UploadError, UploadSource, Uploaded, retry_after,
};
use crate::i18n::Message;
use crate::integrity::Checks;

const UPLOAD: &str = "https://w.buzzheavier.com";
const SITE: &str = "https://buzzheavier.com";

/// Z `GET https://buzzheavier.com/api/locations` (2026-11-25).
const LOCATIONS: &[(&str, &str)] = &[
    ("", "Domyślna"),
    ("3eb9t1559lkv", "Europa Środkowa"),
    ("m8sx6tb1ngx0", "Europa Zachodnia"),
    ("5urmb0o0baxx", "Europa Wschodnia"),
    ("fl54onyz16hm", "Ameryka Płn. (wschód)"),
    ("kj9sybexmjqn", "Ameryka Płn. (zachód)"),
    ("12brteedoy0f", "USA (wschód)"),
    ("95542dt0et21", "USA (zachód)"),
    ("g65gmc5rfv2c", "Azja i Pacyfik"),
];

const FIELDS: &[Field] = &[
    Field {
        key: "location",
        label: "Miejsce przechowywania",
        hint: "Serwer, na którym zostanie zapisany plik.",
        kind: FieldKind::Choice(LOCATIONS),
        account_only: false,
    },
    Field {
        key: "note",
        label: "Notatka",
        hint: "Pokazywana pod linkiem do pobrania, do 500 znaków.",
        kind: FieldKind::Text { placeholder: "Bez notatki" },
        account_only: false,
    },
    Field {
        key: "folder",
        label: "Folder docelowy",
        hint: "ID folderu na koncie; puste pole to katalog główny.",
        kind: FieldKind::Text { placeholder: "Katalog główny" },
        account_only: true,
    },
];

pub fn host() -> Arc<dyn Host> {
    Arc::new(BuzzHeavier::new(UPLOAD, SITE))
}

struct BuzzHeavier {
    upload: String,
    site: String,
    /// Katalog główny ostatnio użytego konta: (ID konta, ID katalogu).
    root: Mutex<Option<(String, String)>>,
}

impl BuzzHeavier {
    fn new(upload: &str, site: &str) -> Self {
        Self { upload: upload.to_owned(), site: site.to_owned(), root: Mutex::new(None) }
    }

    /// Katalog główny konta — potrzebny, bo upload z kontem zawsze wskazuje katalog.
    async fn root_folder(&self, http: &reqwest::Client, account: &str) -> Result<String, UploadError> {
        let mut root = self.root.lock().await;
        if let Some((owner, folder)) = root.as_ref()
            && owner == account
        {
            return Ok(folder.clone());
        }
        let response = http
            .get(format!("{}/api/fs", self.site))
            .bearer_auth(account)
            .send()
            .await
            .map_err(UploadError::network)?;
        let data = ok_data(response).await?;
        let folder = text(&data, "id").ok_or_else(|| UploadError::temporary("BuzzHeavier nie podał katalogu konta"))?;
        *root = Some((account.to_owned(), folder.clone()));
        Ok(folder)
    }
}

#[async_trait]
impl Host for BuzzHeavier {
    fn name(&self) -> &'static str {
        "BuzzHeavier"
    }

    fn limits(&self) -> Limits {
        Limits { max_file_size: None, max_parallel: Some(5), min_request_interval: Duration::from_millis(200) }
    }

    fn about(&self) -> &'static str {
        "Bez limitu rozmiaru. Plik bez konta wygasa, jeśli nikt go nie pobiera; każde pobranie wydłuża mu życie."
    }

    fn access(&self) -> Access {
        Access::Optional(Account { token_label: "ID konta", token_url: "https://buzzheavier.com/login" })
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
        if source.file_name.chars().count() > 500 {
            return Err(UploadError::fatal("Nazwa pliku jest dłuższa niż 500 znaków"));
        }
        let account = config.token();
        let folder = match account {
            Some(account) => Some(match config.get("folder") {
                Some(folder) => folder.to_owned(),
                None => self.root_folder(http, account).await?,
            }),
            None => None,
        };

        let mut url = Url::parse(&self.upload).map_err(|error| UploadError::fatal(error.to_string()))?;
        {
            let mut path = url.path_segments_mut().map_err(|_| UploadError::fatal("Zły adres uploadu"))?;
            path.pop_if_empty();
            if let Some(folder) = &folder {
                path.push(folder);
            }
            path.push(&source.file_name);
        }
        if let Some(location) = config.get("location") {
            url.query_pairs_mut().append_pair("locationId", location);
        }
        if let Some(note) = config.get("note") {
            let note: String = note.chars().take(500).collect();
            url.query_pairs_mut().append_pair("note", &base64(note.as_bytes()));
        }

        let (source, check) = source.track(Checks::Sha256AndMd5);
        let mut request = http
            .put(url)
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_LENGTH, source.size)
            .body(source.into_body());
        if let Some(account) = account {
            request = request.bearer_auth(account);
        }
        let response = request.send().await.map_err(UploadError::network)?;
        let complete = check.completed();
        let data = ok_data(response).await?;
        let verification = complete?.verify(&data)?;

        let url = ["url", "link"]
            .iter()
            .filter_map(|key| text(&data, key))
            .find(|url| super::is_file_url(url))
            .or_else(|| text(&data, "id").map(|id| format!("{SITE}/{id}")))
            .filter(|url| super::is_file_url(url))
            .ok_or_else(|| UploadError::temporary("BuzzHeavier nie zwrócił linku"))?;
        Ok(Uploaded { verification, ..Uploaded::link(url) })
    }

    async fn check(&self, http: &reqwest::Client, config: &Config) -> Result<Message, UploadError> {
        let account = config.token().ok_or_else(|| UploadError::fatal("Wpisz ID konta"))?;
        let response = http
            .get(format!("{}/api/account", self.site))
            .bearer_auth(account)
            .send()
            .await
            .map_err(UploadError::network)?;
        let data = ok_data(response).await?;
        let name = ["username", "name", "email"].iter().find_map(|key| text(&data, key));
        Ok(name.map_or_else(|| "Konto działa".into(), |name| Message::with("Konto: {}", [name.into()])))
    }
}

/// Pole tekstowe z obiektu `data` (albo liczba zamieniona na tekst).
fn text(data: &Value, key: &str) -> Option<String> {
    match &data[key] {
        Value::String(value) if !value.is_empty() => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

/// Czyta kopertę `{"code":…,"data":…}`. Bez koperty zwraca cały obiekt (gdyby PUT odpowiadał inaczej).
async fn ok_data(response: reqwest::Response) -> Result<Value, UploadError> {
    let status = response.status();
    let retry_after = retry_after(&response);
    let body = response.bytes().await.map_err(UploadError::network)?;
    let reply: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);

    if status.is_success() {
        if reply.get("error").is_some_and(|error| !error.is_null())
            || reply["code"].as_u64().is_some_and(|code| !(200..300).contains(&code))
        {
            return Err(UploadError::temporary("Niespójna odpowiedź BuzzHeavier"));
        }
        return match reply.get("data") {
            Some(data) if data.is_object() => Ok(data.clone()),
            _ if reply.is_object() && reply.get("error").is_none() => Ok(reply),
            _ => Err(UploadError::temporary("Nieoczekiwana odpowiedź serwera")),
        };
    }

    let code = status.as_u16();
    let server = reply["error"].as_str().or(reply["message"].as_str()).filter(|text| !text.is_empty());
    let message: Message = match code {
        401 => "BuzzHeavier odrzucił ID konta".into(),
        403 => "Brak dostępu do tego folderu".into(),
        404 => "Nie znaleziono folderu docelowego".into(),
        413 => "Plik jest za duży".into(),
        429 => "Za dużo żądań naraz".into(),
        _ if status.is_server_error() => {
            Message::with("Błąd po stronie {} (HTTP {})", ["BuzzHeavier".into(), code.to_string().into()])
        }
        _ => match server {
            Some(server) => format!("{server} (HTTP {code})").into(),
            None => Message::with("Nieoczekiwana odpowiedź serwera (HTTP {})", [code.to_string().into()]),
        },
    };
    Err(UploadError::http(status, message, retry_after))
}

/// Base64 (RFC 4648, z dopełnieniem) — tylko do notatki, więc bez osobnej biblioteki.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = u32::from(chunk[0]) << 16
            | u32::from(chunk.get(1).copied().unwrap_or(0)) << 8
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * index) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosts::testing::{client, serve, source};

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64("zażółć".as_bytes()), "emHFvMOzxYLEhw==");
    }

    #[tokio::test]
    async fn anonymous_upload_puts_raw_body_with_options() {
        // Prawdziwa odpowiedź serwera z 2026-11-25.
        let reply = r#"{"code":201,"data":{"id":"abc123xyz","name":"mój plik.txt","size":4,"sha256":"88d4266fd4e6338d13b845fcf289579d209c897823b9217da3e161936f031589","md5":"e2fc714c4727ee9395f324cd2e7f331f"}}"#;
        let (base, server) = serve(vec![("201 Created", reply.into())]).await;
        let host = BuzzHeavier::new(&base, &base);
        let config = Config {
            values: [("location".to_owned(), "3eb9t1559lkv".to_owned()), ("note".to_owned(), "hej".to_owned())].into(),
            ..Config::default()
        };

        let uploaded = host.upload(&client(), &config, source("mój plik.txt", b"abcd")).await.unwrap();
        assert_eq!(uploaded.url, "https://buzzheavier.com/abc123xyz");
        assert_eq!(uploaded.verification, crate::integrity::Verification::Sha256);

        let seen = server.await.unwrap().remove(0);
        assert_eq!(seen.request_line, "put /m%c3%b3j%20plik.txt?locationid=3eb9t1559lkv&note=agvq http/1.1");
        assert!(seen.headers.contains("content-length: 4"), "{}", seen.headers);
        assert!(!seen.headers.contains("authorization"), "{}", seen.headers);
        assert_eq!(seen.body, b"abcd");
    }

    #[tokio::test]
    async fn account_upload_goes_to_the_root_folder_of_the_account() {
        let (base, server) = serve(vec![
            ("200 OK", r#"{"code":200,"data":{"id":"root42","name":"root","children":[]}}"#.into()),
            ("201 Created", r#"{"code":201,"data":{"id":"f1"}}"#.into()),
            ("201 Created", r#"{"code":201,"data":{"id":"f2"}}"#.into()),
        ])
        .await;
        let host = BuzzHeavier::new(&base, &base);
        let config = Config { token: Some("ACC1".into()), ..Config::default() };

        host.upload(&client(), &config, source("a.txt", b"ab")).await.unwrap();
        host.upload(&client(), &config, source("b.txt", b"cd")).await.unwrap();

        let seen = server.await.unwrap();
        assert_eq!(seen[0].request_line, "get /api/fs http/1.1");
        assert_eq!(seen[1].request_line, "put /root42/a.txt http/1.1");
        assert_eq!(seen[2].request_line, "put /root42/b.txt http/1.1", "katalog główny pobrany tylko raz");
        assert!(seen[1].headers.contains("authorization: bearer acc1"));
    }

    #[tokio::test]
    async fn errors_are_described() {
        let (base, _server) = serve(vec![
            ("401 Unauthorized", r#"{"code":401,"error":"Unauthorized"}"#.into()),
            ("502 Bad Gateway", String::new()),
        ])
        .await;
        let host = BuzzHeavier::new(&base, &base);
        let config = Config { token: Some("zly".into()), values: [("folder".into(), "x".into())].into() };

        let rejected = host.upload(&client(), &config, source("a", b"ab")).await.unwrap_err();
        assert!(!rejected.retryable());
        assert_eq!(rejected.message.polish(), "BuzzHeavier odrzucił ID konta");
        let gateway = host.upload(&client(), &config, source("a", b"ab")).await.unwrap_err();
        assert!(gateway.retryable());
    }
}
