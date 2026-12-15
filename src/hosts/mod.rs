//! Warstwa hostingów.
//!
//! Każdy hosting to jeden plik w tym katalogu. Plik musi:
//!   1. zawierać typ implementujący [`Host`],
//!   2. udostępniać funkcję `pub fn host() -> Arc<dyn Host>`.
//!
//! Nic więcej: `build.rs` sam znajduje plik i dopisuje go do [`all()`].
//! Reszta aplikacji zna hostingi wyłącznie przez trait [`Host`] — także okno
//! ustawień, które buduje się z [`Host::access`] i [`Host::fields`].

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures_util::stream::BoxStream;
use reqwest::{StatusCode, header::RETRY_AFTER};

use crate::i18n::Message;
use crate::integrity::{TransferProgress, Verification};

/// Zawartość pliku czytana z dysku kawałek po kawałku.
pub type ByteStream = BoxStream<'static, std::io::Result<Bytes>>;

/// Ograniczenia hostingu. Kolejka pilnuje ich sama, moduł tylko je deklaruje.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Największy przyjmowany plik w bajtach.
    pub max_file_size: Option<u64>,
    /// Ile uploadów naraz hosting pozwala prowadzić z jednego adresu.
    pub max_parallel: Option<usize>,
    /// Najkrótszy odstęp między rozpoczęciem kolejnych żądań.
    pub min_request_interval: Duration,
}

/// Typy plików, których hosting nie przyjmuje. Kolejka odrzuca takie pliki od razu przy
/// dodawaniu, więc nic nie jest wysyłane tylko po to, żeby dostać odmowę (a niektóre
/// serwisy po serii odmów blokują adres IP).
#[derive(Clone, Copy, Debug)]
pub struct BlockedTypes {
    /// Rozszerzenia małymi literami, bez kropki. Gwiazdka na końcu oznacza wszystkie
    /// rozszerzenia o tym początku: `doc*` to .doc, .docx, .docm i tak dalej.
    pub extensions: &'static [&'static str],
    /// Czy lista jest pełna. `false`, gdy hosting podaje tylko przykłady albo sprawdza też
    /// zawartość pliku; serwer może wtedy odrzucić coś spoza listy.
    pub complete: bool,
}

impl BlockedTypes {
    pub const NONE: Self = Self { extensions: &[], complete: true };

    /// Zablokowane rozszerzenie tego pliku albo `None`, gdy typ jest dozwolony.
    pub fn find(&self, file_name: &str) -> Option<String> {
        let extension = extension(file_name)?;
        let blocked = self.extensions.iter().any(|pattern| match pattern.strip_suffix('*') {
            Some(prefix) => extension.starts_with(prefix),
            None => extension == *pattern,
        });
        blocked.then_some(extension)
    }

    /// Lista do pokazania w ustawieniach, np. „EXE, SCR, DOC*”. Wielkie litery bez kropki,
    /// bo przed kropką po spacji tekst nie może się złamać (Unicode UAX #14), więc lista
    /// „.exe, .scr, …” zawijałaby się jednym długim blokiem.
    pub fn list(&self) -> String {
        self.extensions.iter().map(|extension| extension.to_uppercase()).collect::<Vec<_>>().join(", ")
    }
}

impl Default for BlockedTypes {
    fn default() -> Self {
        Self::NONE
    }
}

/// Rozszerzenie nazwy pliku małymi literami, bez kropki. Liczy się tylko ostatnie
/// (`archiwum.exe.zip` to .zip), a nazwa zaczynająca się od kropki to plik ukryty
/// bez rozszerzenia.
pub fn extension(file_name: &str) -> Option<String> {
    let (stem, extension) = file_name.rsplit_once('.')?;
    (!stem.is_empty() && !extension.is_empty()).then(|| extension.to_lowercase())
}

/// Komunikat dla pliku, którego typu hosting nie przyjmuje; `None`, gdy typ jest dozwolony.
pub fn refusal(host: &dyn Host, file_name: &str) -> Option<Message> {
    let extension = host.blocked_types().find(file_name)?;
    Some(Message::with("{} nie przyjmuje plików {}", [host.name().into(), extension.to_uppercase().into()]))
}

/// Czy i jak hosting obsługuje konta.
#[derive(Clone, Copy, Debug)]
pub enum Access {
    /// Tylko anonimowo.
    Anonymous,
    /// Anonimowo albo z kontem — wybiera użytkownik.
    Optional(Account),
    /// Wyłącznie z kontem.
    Required(Account),
}

impl Access {
    pub fn account(&self) -> Option<&Account> {
        match self {
            Access::Anonymous => None,
            Access::Optional(account) | Access::Required(account) => Some(account),
        }
    }
}

/// Opis klucza konta pokazywany w ustawieniach.
#[derive(Clone, Copy, Debug)]
pub struct Account {
    /// Jak hosting nazywa klucz: „Token API”, „Klucz API”, „ID konta”.
    pub token_label: &'static str,
    /// Strona, na której użytkownik znajdzie klucz.
    pub token_url: &'static str,
}

/// Dodatkowe ustawienie hostingu (region, folder, notatka…). Okno ustawień
/// rysuje je samo, a wybrana wartość trafia do modułu przez [`Config`].
#[derive(Clone, Copy, Debug)]
pub struct Field {
    /// Klucz, pod którym wartość jest zapisywana i podawana w [`Config::get`].
    pub key: &'static str,
    pub label: &'static str,
    /// Krótkie wyjaśnienie pod polem.
    pub hint: &'static str,
    pub kind: FieldKind,
    /// Pole ma sens tylko z kontem (np. folder na koncie).
    pub account_only: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum FieldKind {
    /// Pole tekstowe; wartość w podpowiedzi pustego pola.
    Text { placeholder: &'static str },
    /// Lista (wartość, etykieta). Pierwsza pozycja jest domyślna.
    Choice(&'static [(&'static str, &'static str)]),
}

/// Ustawienia, z którymi idzie upload: klucz konta i wartości pól.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Klucz konta; `None` = upload anonimowy.
    pub token: Option<String>,
    /// Wartości z [`Host::fields`].
    pub values: BTreeMap<String, String>,
}

impl Config {
    /// Klucz konta, jeśli użytkownik wybrał upload z kontem.
    pub fn token(&self) -> Option<&str> {
        self.token.as_deref().map(str::trim).filter(|token| !token.is_empty())
    }

    /// Wartość pola; puste pola traktujemy jak nieustawione.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(|value| value.trim()).filter(|value| !value.is_empty())
    }
}

/// Plik do wysłania: nazwa, rozmiar i strumień bajtów.
///
/// Strumień jest jednorazowy. Postęp, prędkość, limit prędkości i anulowanie
/// obsługuje kolejka, więc moduł hostingu ma go po prostu przekazać do żądania HTTP.
pub struct UploadSource {
    pub file_name: String,
    pub size: u64,
    pub stream: ByteStream,
    pub progress: Arc<TransferProgress>,
}

impl UploadSource {
    /// Body żądania wysyłane strumieniowo (dla hostingów z surowym PUT/POST).
    pub fn into_body(self) -> reqwest::Body {
        reqwest::Body::wrap_stream(self.stream)
    }

    /// Część formularza multipart o znanej długości (dla hostingów z `multipart/form-data`).
    /// Dzięki znanej długości cały formularz też ma `Content-Length` i nie idzie jako `chunked`.
    pub fn into_part(self) -> reqwest::multipart::Part {
        let (name, size) = (self.file_name.clone(), self.size);
        reqwest::multipart::Part::stream_with_length(self.into_body(), size)
            .file_name(name)
            .mime_str("application/octet-stream")
            .expect("poprawny typ MIME")
    }
}

/// Wynik udanego uploadu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uploaded {
    /// Link do pliku.
    pub url: String,
    /// Dane potrzebne do późniejszego usunięcia pliku przez [`Host::delete`].
    /// `None`, jeśli hosting nie pozwala usuwać.
    pub receipt: Option<String>,
    pub verification: Verification,
    pub recheck: Option<catbox::Readback>,
}

impl Uploaded {
    pub fn link(url: impl Into<String>) -> Self {
        Self { url: url.into(), receipt: None, verification: Verification::Unverified, recheck: None }
    }
}

fn is_file_url(text: &str) -> bool {
    !text.chars().any(|c| c.is_whitespace() || c.is_control())
        && reqwest::Url::parse(text).is_ok_and(|url| {
            url.scheme() == "https"
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && !url.path().trim_matches('/').is_empty()
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retry {
    Never,
    /// Serwer jednoznacznie odmówił, np. z powodu limitu żądań.
    Safe,
    /// Odmowa dotyczy całego hostingu, nie tylko tej próby.
    RateLimited,
    /// Po przekazaniu całego pliku nie wiadomo, czy serwer zdążył go zapisać.
    IfIncomplete,
}

/// Błąd uploadu wraz z informacją, czy warto próbować ponownie.
#[derive(Clone, Debug)]
pub struct UploadError {
    pub message: Message,
    pub retry: Retry,
    /// Czas, o który prosi serwer (np. nagłówek `Retry-After`).
    pub retry_after: Option<Duration>,
}

impl UploadError {
    /// Błąd trwały: ponawianie nic nie da (zły typ pliku, za duży plik, zły klucz itp.).
    pub fn fatal(message: impl Into<Message>) -> Self {
        Self { message: message.into(), retry: Retry::Never, retry_after: None }
    }

    /// Ponawiamy, o ile serwer nie mógł już zapisać całego pliku.
    pub fn temporary(message: impl Into<Message>) -> Self {
        Self { message: message.into(), retry: Retry::IfIncomplete, retry_after: None }
    }

    pub fn rejected(message: impl Into<Message>) -> Self {
        Self { message: message.into(), retry: Retry::Safe, retry_after: None }
    }

    pub fn retryable(&self) -> bool {
        self.retry != Retry::Never
    }

    /// Błąd sieci z `reqwest` — zawsze przejściowy.
    pub fn network(error: reqwest::Error) -> Self {
        let message = if error.is_connect() {
            "Nie można połączyć się z serwerem"
        } else if error.is_timeout() {
            "Serwer nie odpowiedział na czas"
        } else {
            "Połączenie zostało przerwane"
        };
        Self::temporary(message)
    }

    /// Błąd z kodem HTTP: 429, 408 i 5xx mijają same, reszta to wina żądania.
    pub fn http(status: StatusCode, message: impl Into<Message>, retry_after: Option<Duration>) -> Self {
        let retry = match status {
            StatusCode::TOO_MANY_REQUESTS => Retry::RateLimited,
            StatusCode::REQUEST_TIMEOUT => Retry::Safe,
            _ if status.is_server_error() => Retry::IfIncomplete,
            _ => Retry::Never,
        };
        Self { message: message.into(), retry, retry_after }
    }
}

pub fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    let value = response.headers().get(RETRY_AFTER)?.to_str().ok()?;
    parse_retry_after(value.trim(), Utc::now())
}

/// Limit przy sprawdzaniu metadanych nie jest odmową przyjęcia samego pliku.
fn verification_limited(response: &reqwest::Response, progress: &TransferProgress) -> bool {
    if response.status() != StatusCode::TOO_MANY_REQUESTS {
        return false;
    }
    let _ = progress.cooldown.set(retry_after(response).unwrap_or(Duration::from_secs(2)));
    true
}

fn parse_retry_after(value: &str, now: DateTime<Utc>) -> Option<Duration> {
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = DateTime::parse_from_rfc2822(value).ok()?;
    Some(date.signed_duration_since(now).to_std().unwrap_or_default())
}

/// Wspólny interfejs hostingu.
#[async_trait]
pub trait Host: Send + Sync + 'static {
    /// Nazwa widoczna w interfejsie i zapisywana w historii.
    fn name(&self) -> &'static str;

    /// Ograniczenia hostingu.
    fn limits(&self) -> Limits;

    /// Typy plików, których hosting nie przyjmuje (według jego dokumentacji).
    fn blocked_types(&self) -> BlockedTypes {
        BlockedTypes::NONE
    }

    /// Jedno zdanie o hostingu do okna ustawień (np. jak długo trzyma pliki).
    fn about(&self) -> &'static str {
        ""
    }

    /// Czy hosting obsługuje konta.
    fn access(&self) -> Access {
        Access::Anonymous
    }

    /// Dodatkowe ustawienia hostingu.
    fn fields(&self) -> &'static [Field] {
        &[]
    }

    /// Wysyła jeden plik ze strumienia i zwraca link.
    ///
    /// Wywoływane ponownie przy każdej próbie, zawsze ze świeżym strumieniem.
    /// Przerwanie (anulowanie) polega na porzuceniu zwróconej przyszłości.
    async fn upload(
        &self,
        http: &reqwest::Client,
        config: &Config,
        source: UploadSource,
    ) -> Result<Uploaded, UploadError>;

    /// Czy [`Host::check`] potrafi sprawdzić klucz. `false`, gdy API hostingu nie ma do tego
    /// żadnego żądania; okno ustawień nie pokazuje wtedy przycisku sprawdzania.
    fn can_check(&self) -> bool {
        true
    }

    /// Sprawdza klucz konta i zwraca krótki opis konta (np. „jan@example.com · Premium”).
    async fn check(&self, _http: &reqwest::Client, _config: &Config) -> Result<Message, UploadError> {
        Err(UploadError::fatal("Ten hosting nie obsługuje kont"))
    }

    /// Usuwa plik z serwera. `receipt` pochodzi z [`Uploaded::receipt`].
    async fn delete(&self, _http: &reqwest::Client, _config: &Config, _receipt: &str) -> Result<(), UploadError> {
        Err(UploadError::fatal("Ten hosting nie pozwala usuwać plików"))
    }
}

// Moduły hostingów i funkcja `all()` — generowane przez build.rs.
include!(concat!(env!("OUT_DIR"), "/hosts.rs"));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_accepts_http_dates_and_seconds() {
        let now = "2026-12-15T15:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let five_minutes = Some(Duration::from_secs(300));
        assert_eq!(parse_retry_after("300", now), five_minutes);
        assert_eq!(parse_retry_after("Tue, 15 Dec 2026 15:05:00 GMT", now), five_minutes);
        assert_eq!(parse_retry_after("Tue, 15 Dec 2026 14:59:00 GMT", now), Some(Duration::ZERO));
        assert_eq!(parse_retry_after("bad date", now), None);
    }

    const SAMPLE: BlockedTypes = BlockedTypes { extensions: &["exe", "doc*"], complete: true };

    #[test]
    fn only_the_last_extension_decides_and_case_does_not_matter() {
        assert_eq!(SAMPLE.find("setup.EXE").as_deref(), Some("exe"));
        assert_eq!(SAMPLE.find("archiwum.exe.zip"), None);
        assert_eq!(SAMPLE.find("program.exe.txt"), None);
        assert_eq!(SAMPLE.find("bez-rozszerzenia"), None);
        assert_eq!(SAMPLE.find("plik."), None);
        assert_eq!(SAMPLE.find(".exe"), None, "kropka na początku to plik ukryty, nie rozszerzenie");
    }

    #[test]
    fn star_covers_every_extension_with_that_beginning() {
        for name in ["a.doc", "a.docx", "a.docm", "a.DOCX"] {
            assert!(SAMPLE.find(name).is_some(), "{name}");
        }
        assert_eq!(SAMPLE.find("a.do"), None);
        assert_eq!(SAMPLE.find("a.odt"), None);
        assert_eq!(SAMPLE.list(), "EXE, DOC*");
        assert_eq!(BlockedTypes::NONE.find("a.exe"), None);
    }
}

/// Wspólne narzędzia do testów modułów: jednorazowy lokalny serwer HTTP.
#[cfg(test)]
pub mod testing {
    use bytes::Bytes;
    use futures_util::{StreamExt, stream};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::UploadSource;

    /// To, co lokalny serwer zobaczył w żądaniu.
    pub struct Seen {
        /// Pierwsza linia żądania, małymi literami (`put /x?y=z http/1.1`).
        pub request_line: String,
        /// Nagłówki, małymi literami.
        pub headers: String,
        pub body: Vec<u8>,
    }

    /// Serwer odpowiadający kolejno podanymi odpowiedziami (status, body) — po jednej na połączenie.
    pub async fn serve(replies: Vec<(&'static str, String)>) -> (String, tokio::task::JoinHandle<Vec<Seen>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for (status, body) in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut raw = Vec::new();
                let head_end = loop {
                    let mut buffer = [0u8; 8192];
                    let read = socket.read(&mut buffer).await.unwrap();
                    assert!(read > 0, "połączenie zamknięte przed końcem nagłówków");
                    raw.extend_from_slice(&buffer[..read]);
                    if let Some(position) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                        break position + 4;
                    }
                };
                let head = String::from_utf8_lossy(&raw[..head_end]).to_lowercase();
                let length: usize = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map(|value| value.trim().parse().unwrap())
                    .unwrap_or(0);
                let mut body_seen = raw[head_end..].to_vec();
                while body_seen.len() < length {
                    let mut buffer = [0u8; 8192];
                    let read = socket.read(&mut buffer).await.unwrap();
                    assert!(read > 0, "połączenie zamknięte przed końcem body");
                    body_seen.extend_from_slice(&buffer[..read]);
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.ok();
                let request_line = head.lines().next().unwrap_or_default().to_owned();
                seen.push(Seen { request_line, headers: head, body: body_seen });
            }
            seen
        });
        (base, server)
    }

    /// Plik testowy podany w dwóch kawałkach, żeby sprawdzić, że body naprawdę idzie strumieniem.
    pub fn source(name: &str, content: &'static [u8]) -> UploadSource {
        let (first, second) = content.split_at(content.len() / 2);
        let chunks = vec![Ok(Bytes::from_static(first)), Ok(Bytes::from_static(second))];
        UploadSource {
            file_name: name.to_owned(),
            size: content.len() as u64,
            stream: stream::iter(chunks).boxed(),
            progress: Default::default(),
        }
    }

    pub fn client() -> reqwest::Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        // Ten sam User-Agent co w programie: Catbox zrywa połączenie, gdy nagłówka nie ma wcale.
        reqwest::Client::builder().user_agent(concat!("uploader/", env!("CARGO_PKG_VERSION"))).build().unwrap()
    }
}
