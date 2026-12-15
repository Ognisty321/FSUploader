//! Catbox — <https://catbox.moe/tools.php> (stan sprawdzony 2026-11-26).
//!
//! Upload:    `POST https://catbox.moe/user/api.php`, multipart: `reqtype=fileupload`,
//!            opcjonalnie `userhash` (konto) i plik w polu `fileToUpload`.
//! Sukces:    `200` i sam link w treści odpowiedzi: `https://files.catbox.moe/abc123.png`.
//! Błąd:      `412` i jedno zdanie po angielsku w treści: `No files given.`, `No file!` (plik
//!            pusty), `Bad file type!`, `No userhash provided!` (sprawdzone prawdziwymi
//!            żądaniami, bo dokumentacja nie opisuje błędów).
//! Usuwanie:  `reqtype=deletefiles`, `userhash` i `files=<nazwa pliku z linku>`.
//!            Działa tylko dla plików wysłanych z kontem; anonimowych usunąć się nie da.
//! Konto:     API nie ma żądania, którym dałoby się sprawdzić `userhash` bez wysyłania pliku.
//! Limity:    200 MB na plik, GIF najwyżej 20 MB; zablokowane .exe, .scr, .cpl, .doc*, .jar
//!            (pełna lista z FAQ, <https://catbox.moe/faq.php>).
//!            Strona wysyła najwyżej 5 plików naraz; my 3, bo zapora serwisu (BunkerWeb)
//!            łatwo blokuje adres IP: po serii odrzuconych żądań odpowiada `403` na wszystko.
//!            Dlatego wszystko, co serwer by odrzucił, odrzucamy sami przed wysłaniem:
//!            zablokowane typy już przy dodawaniu do kolejki ([`BLOCKED`]), resztę tutaj.
//! Uwagi:     ta sama treść dostaje ten sam link (serwer rozpoznaje pliki po treści).
//!            Zdarzyło się, że serwer oddał link do pliku zapisanego jako 0 bajtów,
//!            więc po uploadzie sprawdzamy rozmiar w [`finish_upload`].
//!            Bez nagłówka `User-Agent` serwer zrywa połączenie.
//!
//! Litterbox (`litterbox.rs`) to ten sam serwis i ten sam format odpowiedzi,
//! więc korzysta z [`BLOCKED`] i [`finish_upload`] z tego pliku.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use async_trait::async_trait;
use reqwest::{StatusCode, multipart::Form};
use ring::digest;
use tokio::time::timeout;

use super::{
    Access, Account, BlockedTypes, Config, Field, FieldKind, Host, Limits, UploadError, UploadSource, Uploaded,
    extension, retry_after,
};
use crate::i18n::Message;
use crate::integrity::{Checks, Transferred, UploadCheck, Verification};

const API: &str = "https://catbox.moe/user/api.php";
// Program liczy rozmiary dwójkowo (1 MB = 1024 × 1024 bajtów), tak jak limity serwera.
const MB: u64 = 1024 * 1024;
const GIF_LIMIT: u64 = 20 * MB;

pub(super) const VERIFICATION_FIELD: Field = Field {
    key: "verification",
    label: "Kontrola po wysłaniu",
    hint: "Pełna kontrola wymaga pobrania całego pliku.",
    kind: FieldKind::Choice(&[("size", "Rozmiar pliku"), ("sha256", "Pełna (SHA-256)")]),
    account_only: false,
};

pub(super) fn checks(config: &Config) -> Checks {
    if config.get(VERIFICATION_FIELD.key) == Some("sha256") { Checks::Sha256 } else { Checks::Size }
}

/// Typy plików, których Catbox i Litterbox nie przyjmują.
pub(super) const BLOCKED: BlockedTypes =
    BlockedTypes { extensions: &["exe", "scr", "cpl", "doc*", "jar"], complete: true };

pub fn host() -> Arc<dyn Host> {
    // W buildzie debug można skierować uploady na lokalny serwer testowy,
    // żeby obejrzeć żądanie bez wysyłania czegokolwiek w świat.
    #[cfg(debug_assertions)]
    if let Ok(api) = std::env::var("FSUPLOADER_CATBOX_URL") {
        return Arc::new(Catbox { api, verify: false });
    }
    Arc::new(Catbox { api: API.to_owned(), verify: true })
}

struct Catbox {
    /// Adres API; testy podstawiają tu lokalny serwer.
    api: String,
    /// Czy po uploadzie sprawdzać link; wyłączone, gdy link z testowego serwera jest zmyślony.
    verify: bool,
}

#[async_trait]
impl Host for Catbox {
    fn name(&self) -> &'static str {
        "Catbox"
    }

    fn limits(&self) -> Limits {
        Limits { max_file_size: Some(200 * MB), max_parallel: Some(3), min_request_interval: Duration::ZERO }
    }

    fn blocked_types(&self) -> BlockedTypes {
        BLOCKED
    }

    fn about(&self) -> &'static str {
        "Do 200 MB. Bez konta plik znika po 2 latach bez odwiedzin i nie da się go usunąć; z kontem zostaje na stałe i można go skasować."
    }

    fn access(&self) -> Access {
        Access::Optional(Account { token_label: "Userhash", token_url: "https://catbox.moe/user/manage.php" })
    }

    fn can_check(&self) -> bool {
        false
    }

    fn fields(&self) -> &'static [Field] {
        &[VERIFICATION_FIELD]
    }

    async fn upload(
        &self,
        http: &reqwest::Client,
        config: &Config,
        source: UploadSource,
    ) -> Result<Uploaded, UploadError> {
        if source.size == 0 {
            return Err(UploadError::fatal("Catbox nie przyjmuje pustych plików"));
        }
        if extension(&source.file_name).as_deref() == Some("gif") && source.size > GIF_LIMIT {
            return Err(UploadError::fatal("Catbox przyjmuje pliki GIF tylko do 20 MB"));
        }

        let (source, check) = source.track(checks(config));
        let userhash = config.token().map(str::to_owned);
        let mut form = Form::new().text("reqtype", "fileupload");
        if let Some(userhash) = &userhash {
            form = form.text("userhash", userhash.clone());
        }
        let form = form.part("fileToUpload", source.into_part());

        let response = http.post(&self.api).multipart(form).send().await.map_err(UploadError::network)?;
        let mut uploaded = finish_upload(http, response, "Catbox", check, self.verify).await?;
        // Usunąć można tylko plik przypisany do konta, a do tego wystarcza jego nazwa z linku.
        uploaded.receipt =
            userhash.and_then(|_| uploaded.url.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_owned));
        Ok(uploaded)
    }

    async fn delete(&self, http: &reqwest::Client, config: &Config, receipt: &str) -> Result<(), UploadError> {
        let userhash = config
            .token()
            .ok_or_else(|| UploadError::fatal("Do usunięcia pliku z Catbox potrzebny jest userhash konta"))?;
        let form = Form::new()
            .text("reqtype", "deletefiles")
            .text("userhash", userhash.to_owned())
            .text("files", receipt.to_owned());
        let response = http.post(&self.api).multipart(form).send().await.map_err(UploadError::network)?;

        let status = response.status();
        let retry_after = retry_after(&response);
        let text = response.text().await.map_err(UploadError::network)?;
        if status.is_success() {
            return Ok(());
        }
        Err(describe(status, text.trim(), "Catbox", retry_after))
    }
}

/// Czyta odpowiedź na upload: przy sukcesie jest nią sam link.
async fn read_link(response: reqwest::Response, service: &str) -> Result<String, UploadError> {
    let status = response.status();
    let retry_after = retry_after(&response);
    let text = response.text().await.map_err(UploadError::network)?;
    let text = text.trim();

    if status.is_success() {
        if super::is_file_url(text) {
            return Ok(text.to_owned());
        }
        // Kod 200 bez linku: serwer coś odpisał, ale pliku nie przyjął.
        return Err(match plain(text) {
            Some(text) => UploadError::fatal(Message::with(
                "{} nie przyjął pliku: „{}”",
                [service.to_owned().into(), text.to_owned().into()],
            )),
            None => UploadError::temporary(Message::with("{} nie zwrócił linku", [service.to_owned().into()])),
        });
    }
    Err(describe(status, text, service, retry_after))
}

/// Ile razy i w jakich odstępach pytamy o świeżo wysłany plik.
const STORED_CHECKS: [Duration; 3] = [Duration::ZERO, Duration::from_secs(2), Duration::from_secs(4)];

/// Serwer plików czasem widzi zapis z opóźnieniem. Ponawiamy tylko kontrolę, nigdy sam upload.
pub(super) async fn finish_upload(
    http: &reqwest::Client,
    response: reqwest::Response,
    service: &str,
    check: UploadCheck,
    verify: bool,
) -> Result<Uploaded, UploadError> {
    let complete = check.completed();
    let url = read_link(response, service).await?;
    let file = complete?;
    let mut uploaded = Uploaded::link(url);
    if verify {
        let domain = if service == "Catbox" { "files.catbox.moe" } else { "litter.catbox.moe" };
        if !uploaded.url.starts_with(&format!("https://{domain}/")) {
            return Err(UploadError::temporary(Message::with(
                "{} zwrócił link spoza domeny {}",
                [service.to_owned().into(), domain.into()],
            )));
        }
        uploaded.verification = ensure_stored_after(http, &uploaded.url, service, file, &STORED_CHECKS).await?;
    }
    Ok(uploaded)
}

async fn ensure_stored_after(
    http: &reqwest::Client,
    url: &str,
    service: &str,
    file: &Transferred,
    delays: &[Duration],
) -> Result<Verification, UploadError> {
    let mut mismatch = None;
    let expected = file.size;
    for &delay in delays {
        tokio::time::sleep(delay).await;
        let request = http.get(url).header(reqwest::header::ACCEPT_ENCODING, "identity");
        let Ok(Ok(response)) = timeout(Duration::from_secs(8), request.send()).await else { continue };
        if response.status() == StatusCode::TOO_MANY_REQUESTS || response.status() == StatusCode::FORBIDDEN {
            break;
        }
        if response.status() != StatusCode::OK
            || response.headers().get(reqwest::header::CONTENT_ENCODING).is_some_and(|value| value != "identity")
        {
            continue;
        }
        if let Some(actual) = response.content_length()
            && actual != expected
        {
            mismatch = Some(actual);
            continue;
        }
        if let Some(hash) = file.sha256 {
            return verify_content(response, file, hash).await;
        }
        if response.content_length().is_some() {
            return Ok(Verification::Size);
        }
        break;
    }
    if let Some(actual) = mismatch {
        return Err(UploadError::fatal(Message::with(
            "{}: niezgodny rozmiar pliku. Na serwerze: {} B, na dysku: {} B.",
            [service.to_owned().into(), actual.to_string().into(), expected.to_string().into()],
        )));
    }
    Ok(Verification::Unverified)
}

async fn verify_content(
    mut response: reqwest::Response,
    file: &Transferred,
    hash: digest::Digest,
) -> Result<Verification, UploadError> {
    let mut received = 0;
    let mut remote = digest::Context::new(&digest::SHA256);
    loop {
        match timeout(Duration::from_secs(45), response.chunk()).await {
            Ok(Ok(Some(bytes))) => {
                received += bytes.len() as u64;
                if received > file.size {
                    break;
                }
                remote.update(&bytes);
                file.progress.read_back.store(received, Ordering::Relaxed);
            }
            Ok(Ok(None)) => break,
            // Błąd pobierania nie dowodzi, że serwer źle zapisał plik.
            _ => return Ok(Verification::Unverified),
        }
    }
    if received != file.size || remote.finish().as_ref() != hash.as_ref() {
        return Err(UploadError::fatal("Pobrany plik różni się od wysłanego. Kontrola SHA-256 nie powiodła się."));
    }
    Ok(Verification::Sha256)
}

/// Krótki tekst od serwera; strony błędów w HTML-u i puste odpowiedzi pomijamy.
fn plain(text: &str) -> Option<&str> {
    (!text.is_empty() && text.len() <= 200 && !text.contains('<')).then_some(text)
}

/// Nieznaną odpowiedź serwera zachowujemy w oryginalnym brzmieniu.
fn describe(status: StatusCode, text: &str, service: &str, retry_after: Option<Duration>) -> UploadError {
    let code = status.as_u16();
    let lower = text.to_lowercase();
    let known = if lower.contains("didn't belong to that userhash") {
        "Ten plik nie należy do konta z tym userhash"
    } else if lower.contains("no userhash") {
        "Brakuje userhash konta"
    } else if lower.contains("bad file type") {
        "Serwer nie przyjmuje tego typu pliku"
    } else if lower.contains("no file") {
        // „No files given.” bez pliku i „No file!” dla pliku pustego.
        "Serwer nie dostał pliku"
    } else if lower.contains("no expire time") {
        "Serwer odrzucił czas przechowywania"
    } else if code == 403 {
        // Tak odpowiada zapora serwisu, gdy zablokuje adres IP. Ponawianie tylko przedłuża blokadę.
        "Serwis zablokował połączenia z tego adresu IP. Spróbuj za jakiś czas"
    } else if code == 413 {
        "Plik jest za duży"
    } else if code == 429 {
        "Za dużo żądań naraz"
    } else {
        ""
    };
    let code = Message::Literal(code.to_string());
    let message = match (known, plain(text)) {
        ("", Some(text)) => {
            Message::with("{}: „{}” (HTTP {})", [service.to_owned().into(), text.to_owned().into(), code])
        }
        ("", None) if status.is_server_error() => {
            Message::with("Błąd po stronie {} (HTTP {})", [service.to_owned().into(), code])
        }
        ("", None) => Message::with("Nieoczekiwana odpowiedź serwera (HTTP {})", [code]),
        (known, _) => Message::with("{} (HTTP {})", [known.into(), code]),
    };
    UploadError::http(status, message, retry_after)
}

#[cfg(test)]
mod tests {
    use futures_util::TryStreamExt;

    use super::*;
    use crate::hosts::testing::{client, serve, source};

    fn at(base: &str) -> Catbox {
        Catbox { api: format!("{base}/user/api.php"), verify: false }
    }

    fn with_account() -> Config {
        Config { token: Some("abc123hash".into()), ..Config::default() }
    }

    fn text(body: &[u8]) -> String {
        String::from_utf8_lossy(body).into_owned()
    }

    #[tokio::test]
    async fn anonymous_upload_sends_multipart_with_length_and_returns_link() {
        let (base, server) = serve(vec![("200 OK", "https://files.catbox.moe/k3j9x2.pdf\n".into())]).await;

        let uploaded = at(&base)
            .upload(&client(), &Config::default(), source("raport roczny.pdf", b"zawartosc pliku"))
            .await
            .unwrap();
        assert_eq!(uploaded, Uploaded::link("https://files.catbox.moe/k3j9x2.pdf"));

        let seen = server.await.unwrap().remove(0);
        assert_eq!(seen.request_line, "post /user/api.php http/1.1");
        assert!(seen.headers.contains("content-type: multipart/form-data"), "{}", seen.headers);
        assert!(seen.headers.contains("content-length:"), "{}", seen.headers);
        assert!(!seen.headers.contains("transfer-encoding"), "{}", seen.headers);
        let body = text(&seen.body);
        assert!(body.contains("name=\"reqtype\"\r\n\r\nfileupload"), "{body}");
        assert!(body.contains("name=\"fileToUpload\"; filename=\"raport roczny.pdf\""), "{body}");
        assert!(body.contains("zawartosc pliku"), "{body}");
        assert!(!body.contains("userhash"), "{body}");
    }

    #[tokio::test]
    async fn account_upload_sends_userhash_and_keeps_the_name_for_deleting() {
        let (base, server) = serve(vec![("200 OK", "https://files.catbox.moe/k3j9x2.png".into())]).await;

        let uploaded = at(&base).upload(&client(), &with_account(), source("a.png", b"abcd")).await.unwrap();
        assert_eq!(uploaded.receipt.as_deref(), Some("k3j9x2.png"));

        let body = text(&server.await.unwrap().remove(0).body);
        assert!(body.contains("name=\"userhash\"\r\n\r\nabc123hash"), "{body}");
    }

    #[test]
    fn documented_types_are_blocked() {
        let host = at("http://127.0.0.1:9");
        for name in ["setup.EXE", "wygaszacz.scr", "panel.cpl", "list.doc", "list.docx", "makro.docm", "gra.jar"] {
            let message = crate::hosts::refusal(&host, name).unwrap().polish();
            assert!(message.starts_with("Catbox nie przyjmuje plików "), "{name}: {message}");
        }
        for name in ["zdjecie.png", "archiwum.exe.zip", "film.mp4", "notatki.txt", "plik"] {
            assert!(crate::hosts::refusal(&host, name).is_none(), "{name}");
        }
    }

    #[tokio::test]
    async fn big_gifs_and_empty_files_are_rejected_before_any_request() {
        let host = Catbox { api: "http://127.0.0.1:9/user/api.php".into(), verify: false };
        let empty = host.upload(&client(), &Config::default(), source("pusty.txt", b"")).await.unwrap_err();
        assert!(!empty.retryable());

        let mut gif = source("animacja.gif", b"GIF8");
        gif.size = GIF_LIMIT + 1;
        let error = host.upload(&client(), &Config::default(), gif).await.unwrap_err();
        assert_eq!(error.message.polish(), "Catbox przyjmuje pliki GIF tylko do 20 MB");
    }

    #[tokio::test]
    async fn server_refusal_is_shown_and_not_retried_but_server_errors_are() {
        let (base, _server) = serve(vec![
            ("412 Precondition Failed", "No files given.".into()),
            ("412 Precondition Failed", "Jakis nowy powod odmowy".into()),
            ("502 Bad Gateway", "<html><body>502</body></html>".into()),
            ("200 OK", "".into()),
        ])
        .await;
        let host = at(&base);

        let known = host.upload(&client(), &Config::default(), source("a.txt", b"ab")).await.unwrap_err();
        assert_eq!((known.message.polish().as_str(), known.retryable()), ("Serwer nie dostał pliku (HTTP 412)", false));
        let unknown = host.upload(&client(), &Config::default(), source("a.txt", b"ab")).await.unwrap_err();
        assert_eq!(unknown.message.polish(), "Catbox: „Jakis nowy powod odmowy” (HTTP 412)");
        assert!(!unknown.retryable());
        let gateway = host.upload(&client(), &Config::default(), source("a.txt", b"ab")).await.unwrap_err();
        assert_eq!(
            (gateway.message.polish().as_str(), gateway.retryable()),
            ("Błąd po stronie Catbox (HTTP 502)", true)
        );
        let empty = host.upload(&client(), &Config::default(), source("a.txt", b"ab")).await.unwrap_err();
        assert!(empty.retryable());
    }

    #[tokio::test]
    async fn delete_posts_the_file_name_with_userhash() {
        let (base, server) = serve(vec![
            ("200 OK", "Files successfully deleted.".into()),
            ("412 Precondition Failed", "Tried to delete a file that didn't belong to that userhash.".into()),
        ])
        .await;
        let host = at(&base);

        host.delete(&client(), &with_account(), "k3j9x2.png").await.unwrap();
        let error = host.delete(&client(), &with_account(), "cudzy.png").await.unwrap_err();
        assert_eq!(error.message.polish(), "Ten plik nie należy do konta z tym userhash (HTTP 412)");

        let body = text(&server.await.unwrap().remove(0).body);
        assert!(body.contains("name=\"reqtype\"\r\n\r\ndeletefiles"), "{body}");
        assert!(body.contains("name=\"userhash\"\r\n\r\nabc123hash"), "{body}");
        assert!(body.contains("name=\"files\"\r\n\r\nk3j9x2.png"), "{body}");
    }

    #[tokio::test]
    async fn blocked_address_is_explained_and_not_retried() {
        let (base, _server) =
            serve(vec![("403 Forbidden", "<html><title>403 | Forbidden</title></html>".into())]).await;
        let error = at(&base).upload(&client(), &Config::default(), source("a.txt", b"ab")).await.unwrap_err();
        assert!(!error.retryable(), "ponawianie przedłużałoby blokadę");
        assert_eq!(
            error.message.polish(),
            "Serwis zablokował połączenia z tego adresu IP. Spróbuj za jakiś czas (HTTP 403)"
        );
    }

    #[tokio::test]
    async fn stored_size_must_match_even_if_the_file_is_not_empty() {
        const NOW: [Duration; 3] = [Duration::ZERO; 3];
        let (mut source, check) = source("a", b"tresc").track(Checks::Size);
        while source.stream.try_next().await.unwrap().is_some() {}
        let file = check.completed().unwrap();

        // Trzy razy pusty plik: błąd.
        let (base, _server) = serve(vec![("200 OK", "".into()), ("200 OK", "".into()), ("200 OK", "".into())]).await;
        let error = ensure_stored_after(&client(), &format!("{base}/abc.txt"), "Catbox", file, &NOW).await.unwrap_err();
        assert!(!error.retryable(), "ta sama treść dostałaby ten sam, pusty link");

        let (base, _server) = serve(vec![("200 OK", "abc".into()), ("404 Not Found", "".into())]).await;
        let error = ensure_stored_after(&client(), &base, "Litterbox", file, &NOW[..2]).await.unwrap_err();
        assert!(error.message.polish().contains("3 B"));

        // Najpierw pusty, potem z treścią: plik dotarł z opóźnieniem.
        let (base, _server) = serve(vec![("200 OK", "".into()), ("200 OK", "tresc".into())]).await;
        assert_eq!(ensure_stored_after(&client(), &base, "Catbox", file, &NOW).await.unwrap(), Verification::Size);

        // Brak informacji o rozmiarze nie jest potwierdzeniem.
        let (base, _server) = serve(vec![("404 Not Found", "".into())]).await;
        assert_eq!(
            ensure_stored_after(&client(), &base, "Catbox", file, &NOW[..1]).await.unwrap(),
            Verification::Unverified
        );
    }

    #[tokio::test]
    async fn streamed_readback_rejects_corruption_of_the_same_size() {
        let mut config = Config::default();
        config.values.insert("verification".into(), "sha256".into());
        let (mut file, check) = source("a", b"tresc").track(checks(&config));
        while file.stream.try_next().await.unwrap().is_some() {}
        let file = check.completed().unwrap();
        let (base, server) = serve(vec![("200 OK", "tresc".into()), ("200 OK", "treSc".into())]).await;
        let now = &[Duration::ZERO];
        let verified = ensure_stored_after(&client(), &base, "Catbox", file, now).await.unwrap();
        assert_eq!(verified, Verification::Sha256);
        assert_eq!(file.progress.read_back.load(Ordering::Relaxed), file.size);
        let error = ensure_stored_after(&client(), &base, "Litterbox", file, now).await.unwrap_err();
        assert!(!error.retryable() && error.message.polish().contains("SHA-256"));
        assert!(server.await.unwrap().iter().all(|request| request.request_line.starts_with("get ")));
    }

    #[tokio::test]
    async fn delete_needs_an_account() {
        let host = Catbox { api: "http://127.0.0.1:9/user/api.php".into(), verify: false };
        assert!(host.delete(&client(), &Config::default(), "k3j9x2.png").await.is_err());
    }

    /// Prawdziwy upload małego pliku na Catbox. Plik anonimowy zostaje na serwerze
    /// (do 2 lat bez odwiedzin), więc uruchamiany tylko ręcznie:
    /// `cargo test -- --ignored catbox::tests::live --nocapture`
    #[tokio::test]
    #[ignore = "wysyła plik na prawdziwy serwer"]
    async fn live() {
        let uploaded =
            host().upload(&client(), &Config::default(), source("upload-test.txt", b"upload test\n")).await.unwrap();
        println!("link: {}", uploaded.url);
        assert!(uploaded.url.starts_with("https://files.catbox.moe/"));
        assert_eq!(uploaded.receipt, None);
    }
}
