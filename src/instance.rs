//! Jedno okno na użytkownika.
//!
//! Pliki podane przy uruchomieniu (przeciągnięte na ikonę programu, „Wyślij do”,
//! skrót z argumentami) trafiają do już otwartego okna zamiast otwierać drugie.
//! Pierwsza instancja nasłuchuje na lokalnym kanale (potok nazwany na Windows,
//! gniazdo uniksowe na Linuksie); kolejna wysyła tam ścieżki, po jednej w linii, i kończy.
//! Kanał jest dostępny tylko dla tego samego użytkownika i tylko lokalnie.

use std::path::PathBuf;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Wynik startu.
pub enum Claim {
    /// Jesteśmy pierwszą instancją; serwer przekazuje ścieżki od kolejnych.
    Primary(Server),
    /// Okno już działa i dostało nasze pliki — można kończyć.
    Forwarded,
}

/// Najwięcej, ile przyjmujemy od innej instancji (ścieżki tekstem).
const MAX_MESSAGE: u64 = 4 * 1024 * 1024;

fn channel_name() -> String {
    let user: String = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    format!("fsuploader-{user}")
}

fn encode(paths: &[PathBuf]) -> Vec<u8> {
    let mut message = String::new();
    for path in paths {
        message.push_str(&path.to_string_lossy());
        message.push('\n');
    }
    message.into_bytes()
}

fn decode(bytes: &[u8]) -> Vec<PathBuf> {
    String::from_utf8_lossy(bytes).lines().filter(|line| !line.trim().is_empty()).map(PathBuf::from).collect()
}

async fn read_message(mut stream: impl AsyncReadExt + Unpin) -> Vec<PathBuf> {
    let mut bytes = Vec::new();
    let _ = (&mut stream).take(MAX_MESSAGE).read_to_end(&mut bytes).await;
    decode(&bytes)
}

// ───────────────────────────── Windows ─────────────────────────────

#[cfg(windows)]
pub struct Server {
    name: String,
    first: tokio::net::windows::named_pipe::NamedPipeServer,
}

#[cfg(windows)]
pub fn claim(rt: &tokio::runtime::Handle, paths: &[PathBuf]) -> Option<Claim> {
    use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};

    let name = format!(r"\\.\pipe\{}", channel_name());
    let _guard = rt.enter();
    // `first_pipe_instance` zawodzi, jeśli potok już istnieje — czyli okno już działa.
    match ServerOptions::new().first_pipe_instance(true).reject_remote_clients(true).create(&name) {
        Ok(first) => Some(Claim::Primary(Server { name, first })),
        Err(_) => {
            let message = encode(paths);
            let sent = rt.block_on(async {
                // Serwer może akurat obsługiwać innego klienta — chwilę próbujemy.
                for _ in 0..20 {
                    match ClientOptions::new().open(&name) {
                        Ok(mut client) => return client.write_all(&message).await.is_ok(),
                        Err(_) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
                    }
                }
                false
            });
            // Jeśli się nie udało (np. zawieszony proces), uruchamiamy się normalnie, bez nasłuchu.
            sent.then_some(Claim::Forwarded)
        }
    }
}

#[cfg(windows)]
impl Server {
    pub fn serve(self, rt: &tokio::runtime::Handle, deliver: impl Fn(Vec<PathBuf>) + Send + Sync + 'static) {
        use tokio::net::windows::named_pipe::ServerOptions;

        rt.spawn(async move {
            let Server { name, first } = self;
            let mut server = first;
            loop {
                if server.connect().await.is_err() {
                    break;
                }
                let client = server;
                server = match ServerOptions::new().reject_remote_clients(true).create(&name) {
                    Ok(next) => next,
                    Err(_) => break,
                };
                deliver(read_message(client).await);
            }
        });
    }
}

// ───────────────────────────── Linux i inne ─────────────────────────────

#[cfg(unix)]
pub struct Server {
    listener: tokio::net::UnixListener,
}

#[cfg(unix)]
fn socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join(format!("{}.sock", channel_name()))
}

#[cfg(unix)]
pub fn claim(rt: &tokio::runtime::Handle, paths: &[PathBuf]) -> Option<Claim> {
    use std::os::unix::fs::PermissionsExt;

    let path = socket_path();
    let _guard = rt.enter();
    let message = encode(paths);
    let sent = rt.block_on(async {
        match tokio::net::UnixStream::connect(&path).await {
            Ok(mut stream) => stream.write_all(&message).await.is_ok(),
            Err(_) => false,
        }
    });
    if sent {
        return Some(Claim::Forwarded);
    }
    // Nikt nie słucha: stare gniazdo po awarii można bezpiecznie usunąć.
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path).ok()?;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    Some(Claim::Primary(Server { listener }))
}

#[cfg(unix)]
impl Server {
    pub fn serve(self, rt: &tokio::runtime::Handle, deliver: impl Fn(Vec<PathBuf>) + Send + Sync + 'static) {
        rt.spawn(async move {
            while let Ok((stream, _)) = self.listener.accept().await {
                deliver(read_message(stream).await);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_round_trip_keeps_spaces_and_unicode() {
        let paths = vec![PathBuf::from(r"C:\Pliki\zdjęcie 1.png"), PathBuf::from("/home/ola/raport roczny.pdf")];
        assert_eq!(decode(&encode(&paths)), paths);
        assert!(decode(b"").is_empty());
    }
}
