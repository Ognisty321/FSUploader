//! Litterbox — <https://litterbox.catbox.moe/tools.php> (stan sprawdzony 2026-11-26).
//!
//! Upload:    `POST https://litterbox.catbox.moe/resources/internals/api.php`, multipart:
//!            `reqtype=fileupload`, `time=1h|12h|24h|72h`, `fileNameLength=6|16`
//!            (tego pola używa formularz strony; dokumentacja go pomija) i plik w `fileToUpload`.
//! Sukces:    `200` i sam link w treści odpowiedzi: `https://litter.catbox.moe/abc123.png`.
//! Błąd:      `412` i jedno zdanie po angielsku w treści (tak samo jak Catbox).
//! Limity:    1 GB na plik; zablokowane .exe, .scr, .cpl, .doc*, .jar. Strona wysyła 5 plików naraz,
//!            my 3 (powód i pozostałe uwagi o tym serwisie są w `catbox.rs`).
//! Bez kont. Plik znika sam po wybranym czasie i wcześniej usunąć się go nie da.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use reqwest::multipart::Form;

use super::{
    BlockedTypes, Config, Field, FieldKind, Host, Limits, UploadError, UploadSource, Uploaded,
    catbox::{BLOCKED, VERIFICATION_FIELD, checks, finish_upload},
};

const API: &str = "https://litterbox.catbox.moe/resources/internals/api.php";

/// Pierwsza pozycja jest domyślna, tak jak na stronie Litterbox.
const TIMES: &[(&str, &str)] = &[("1h", "1 godzina"), ("12h", "12 godzin"), ("24h", "1 dzień"), ("72h", "3 dni")];
const NAME_LENGTHS: &[(&str, &str)] = &[("16", "16 znaków"), ("6", "6 znaków")];

const FIELDS: &[Field] = &[
    Field {
        key: "time",
        label: "Plik znika po",
        hint: "Po tym czasie link przestaje działać.",
        kind: FieldKind::Choice(TIMES),
        account_only: false,
    },
    Field {
        key: "name_length",
        label: "Długość nazwy w linku",
        hint: "Dłuższą nazwę trudniej zgadnąć.",
        kind: FieldKind::Choice(NAME_LENGTHS),
        account_only: false,
    },
    VERIFICATION_FIELD,
];

pub fn host() -> Arc<dyn Host> {
    // Lokalny serwer testowy zamiast prawdziwego, tak samo jak w `catbox.rs`.
    #[cfg(debug_assertions)]
    if let Ok(api) = std::env::var("FSUPLOADER_LITTERBOX_URL") {
        return Arc::new(Litterbox { api, verify: false });
    }
    Arc::new(Litterbox { api: API.to_owned(), verify: true })
}

struct Litterbox {
    /// Adres API; testy podstawiają tu lokalny serwer.
    api: String,
    /// Czy po uploadzie sprawdzać link; wyłączone, gdy link z testowego serwera jest zmyślony.
    verify: bool,
}

/// Zapisana wartość pola, o ile nadal jest na liście; inaczej wartość domyślna.
fn choice(config: &Config, key: &str, options: &'static [(&'static str, &'static str)]) -> &'static str {
    let saved = config.get(key);
    options.iter().map(|(value, _)| *value).find(|value| Some(*value) == saved).unwrap_or(options[0].0)
}

#[async_trait]
impl Host for Litterbox {
    fn name(&self) -> &'static str {
        "Litterbox"
    }

    fn limits(&self) -> Limits {
        // Formularz strony przepuszcza pliki do 1005 MB, a strona obiecuje 1 GB, więc trzymamy się 1000 MB.
        Limits { max_file_size: Some(1000 * 1024 * 1024), max_parallel: Some(3), min_request_interval: Duration::ZERO }
    }

    fn blocked_types(&self) -> BlockedTypes {
        BLOCKED
    }

    fn about(&self) -> &'static str {
        "Pliki tymczasowe do 1 GB, bez konta. Plik znika sam po wybranym czasie; wcześniej usunąć się go nie da."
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
        if source.size == 0 {
            return Err(UploadError::fatal("Litterbox nie przyjmuje pustych plików"));
        }

        let (source, check) = source.track(checks(config));
        let form = Form::new()
            .text("reqtype", "fileupload")
            .text("time", choice(config, "time", TIMES))
            .text("fileNameLength", choice(config, "name_length", NAME_LENGTHS))
            .part("fileToUpload", source.into_part());
        let response = http.post(&self.api).multipart(form).send().await.map_err(UploadError::network)?;
        finish_upload(http, response, "Litterbox", check, self.verify).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosts::testing::{client, serve, source};

    fn at(base: &str) -> Litterbox {
        Litterbox { api: format!("{base}/resources/internals/api.php"), verify: false }
    }

    fn with(values: &[(&str, &str)]) -> Config {
        Config { token: None, values: values.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect() }
    }

    #[tokio::test]
    async fn sends_multipart_with_defaults_and_returns_link() {
        let (base, server) = serve(vec![("200 OK", "https://litter.catbox.moe/a1b2c3d4e5f6g7h8.txt".into())]).await;

        let uploaded = at(&base).upload(&client(), &Config::default(), source("notatki.txt", b"tresc")).await.unwrap();
        assert_eq!(uploaded, Uploaded::link("https://litter.catbox.moe/a1b2c3d4e5f6g7h8.txt"));

        let seen = server.await.unwrap().remove(0);
        assert_eq!(seen.request_line, "post /resources/internals/api.php http/1.1");
        assert!(seen.headers.contains("content-length:"), "{}", seen.headers);
        assert!(!seen.headers.contains("transfer-encoding"), "{}", seen.headers);
        let body = String::from_utf8_lossy(&seen.body).into_owned();
        assert!(body.contains("name=\"reqtype\"\r\n\r\nfileupload"), "{body}");
        assert!(body.contains("name=\"time\"\r\n\r\n1h"), "{body}");
        assert!(body.contains("name=\"fileNameLength\"\r\n\r\n16"), "{body}");
        assert!(body.contains("name=\"fileToUpload\"; filename=\"notatki.txt\""), "{body}");
    }

    #[tokio::test]
    async fn chosen_time_and_name_length_are_sent() {
        let (base, server) = serve(vec![("200 OK", "https://litter.catbox.moe/a1b2c3.txt".into())]).await;
        let config = with(&[("time", "72h"), ("name_length", "6")]);
        at(&base).upload(&client(), &config, source("a.txt", b"ab")).await.unwrap();

        let body = String::from_utf8_lossy(&server.await.unwrap().remove(0).body).into_owned();
        assert!(body.contains("name=\"time\"\r\n\r\n72h"), "{body}");
        assert!(body.contains("name=\"fileNameLength\"\r\n\r\n6"), "{body}");
    }

    #[test]
    fn values_outside_the_list_fall_back_to_the_default() {
        assert_eq!(choice(&with(&[("time", "9h")]), "time", TIMES), "1h");
        assert_eq!(choice(&with(&[("time", "24h")]), "time", TIMES), "24h");
        assert_eq!(choice(&Config::default(), "name_length", NAME_LENGTHS), "16");
    }

    #[test]
    fn blocks_the_same_types_as_catbox() {
        let host = at("http://127.0.0.1:9");
        assert_eq!(crate::hosts::refusal(&host, "setup.exe").unwrap().polish(), "Litterbox nie przyjmuje plików EXE");
        assert!(crate::hosts::refusal(&host, "notatki.txt").is_none());
    }

    #[tokio::test]
    async fn empty_files_are_rejected_before_any_request() {
        let host = Litterbox { api: "http://127.0.0.1:9/api.php".into(), verify: false };
        let empty = host.upload(&client(), &Config::default(), source("pusty.txt", b"")).await.unwrap_err();
        assert!(!empty.retryable());
    }

    /// Prawdziwy upload małego pliku na Litterbox (znika po godzinie). Uruchamiany tylko ręcznie:
    /// `cargo test -- --ignored litterbox::tests::live --nocapture`
    #[tokio::test]
    #[ignore = "wysyła plik na prawdziwy serwer"]
    async fn live() {
        let uploaded =
            host().upload(&client(), &Config::default(), source("upload-test.txt", b"upload test\n")).await.unwrap();
        println!("link: {}", uploaded.url);
        assert!(uploaded.url.starts_with("https://litter.catbox.moe/"));
    }
}
