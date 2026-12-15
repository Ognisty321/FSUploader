//! Porównanie danych z odpowiedzi API z dokładnie tymi bajtami, które pobrał klient HTTP.

use std::{
    sync::{Arc, OnceLock, atomic::AtomicU64},
    time::Duration,
};

use futures_util::{StreamExt, TryStreamExt};
use ring::digest;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::hosts::{UploadError, UploadSource};
use crate::i18n::Message;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verification {
    Unverified,
    Mismatch,
    Size,
    Md5,
    Sha256,
}

impl Verification {
    pub fn confirmed(self) -> bool {
        matches!(self, Self::Size | Self::Md5 | Self::Sha256)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Unverified => "Nie zweryfikowano",
            Self::Mismatch => "Plik na serwerze różni się od wysłanego",
            Self::Size => "Rozmiar zgodny",
            Self::Md5 => "MD5 zgodne",
            Self::Sha256 => "SHA-256 zgodne",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Checks {
    Size,
    Sha256,
    Sha256AndMd5,
}

#[derive(Default)]
pub struct TransferProgress {
    pub sent: AtomicU64,
    pub read_back: AtomicU64,
    /// Limit podczas kontroli nie unieważnia linku do już przyjętego pliku.
    pub cooldown: OnceLock<Duration>,
}

pub struct Transferred {
    pub size: u64,
    pub sha256: Option<digest::Digest>,
    pub progress: Arc<TransferProgress>,
    md5: Option<md5::Digest>,
}

pub struct UploadCheck(Arc<OnceLock<Transferred>>);

impl UploadSource {
    /// Liczymy wyłącznie zawartość pliku, bez nagłówków i granic multipart.
    pub fn track(mut self, checks: Checks) -> (Self, UploadCheck) {
        let size = self.size;
        let progress = self.progress.clone();
        let complete = Arc::new(OnceLock::new());
        let result = complete.clone();
        let mut sha256 = (checks != Checks::Size).then(|| digest::Context::new(&digest::SHA256));
        let mut md5 = (checks == Checks::Sha256AndMd5).then(md5::Context::new);
        let mut count = 0;
        let mut update = move |bytes: &[u8]| {
            if let Some(hash) = &mut sha256 {
                hash.update(bytes);
            }
            if let Some(hash) = &mut md5 {
                hash.consume(bytes);
            }
            count += bytes.len() as u64;
            if count == size {
                let _ = result.set(Transferred {
                    size,
                    progress: progress.clone(),
                    sha256: sha256.take().map(digest::Context::finish),
                    md5: md5.take().map(md5::Context::finalize),
                });
            }
        };
        if size == 0 {
            update(&[]);
        }
        self.stream = self.stream.inspect_ok(move |bytes| update(bytes)).boxed();
        (self, UploadCheck(complete))
    }
}

impl UploadCheck {
    /// Stan z chwili odebrania nagłówków, zanim zaczniemy czytać odpowiedź serwera.
    pub fn completed(&self) -> Result<&Transferred, UploadError> {
        self.0.get().ok_or_else(|| UploadError::fatal("Serwer zgłosił sukces przed wysłaniem całego pliku."))
    }
}

impl Transferred {
    pub fn verify(&self, data: &Value) -> Result<Verification, UploadError> {
        let mut verification = Verification::Unverified;
        if let Some(value) = field(data, "size") {
            let size = value.as_u64().or_else(|| value.as_str()?.parse().ok());
            if size != Some(self.size) {
                return Err(UploadError::fatal("Rozmiar podany przez serwer nie zgadza się z rozmiarem pliku."));
            }
            verification = Verification::Size;
        }
        if let (Some(hash), Some(value)) = (self.md5, field(data, "md5")) {
            compare("MD5", value, &hash.0)?;
            verification = Verification::Md5;
        }
        if let Some(hash) = self.sha256 {
            for key in ["sha256", "hash_sha256"] {
                if let Some(value) = field(data, key) {
                    compare("SHA-256", value, hash.as_ref())?;
                    verification = Verification::Sha256;
                }
            }
        }
        Ok(verification)
    }
}

fn field<'a>(data: &'a Value, key: &str) -> Option<&'a Value> {
    data.get(key).filter(|value| !value.is_null() && value.as_str() != Some(""))
}

fn compare(name: &str, remote: &Value, local: &[u8]) -> Result<(), UploadError> {
    let matches = remote.as_str().is_some_and(|text| {
        text.len() == local.len() * 2
            && text.bytes().all(|byte| byte.is_ascii_hexdigit())
            && local.iter().enumerate().all(|(i, &byte)| u8::from_str_radix(&text[2 * i..2 * i + 2], 16) == Ok(byte))
    });
    if !matches {
        return Err(UploadError::fatal(Message::with(
            "Suma {} z serwera nie zgadza się z wysłanym plikiem.",
            [name.to_owned().into()],
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::hosts::testing::source;

    #[tokio::test]
    async fn only_complete_content_can_match_the_servers_checksums() {
        let (mut file, check) = source("sample", b"abc").track(Checks::Sha256AndMd5);
        file.stream.try_next().await.unwrap().unwrap();
        assert!(check.completed().is_err());
        file.stream.try_next().await.unwrap().unwrap();
        let check = check.completed().unwrap();
        assert_eq!(check.verify(&json!({})).unwrap(), Verification::Unverified);
        assert_eq!(check.verify(&json!({"size":"3"})).unwrap(), Verification::Size);
        let md5 = "900150983CD24FB0D6963F7D28E17F72";
        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(check.verify(&json!({"md5":md5})).unwrap(), Verification::Md5);
        assert_eq!(check.verify(&json!({"hash_sha256":sha})).unwrap(), Verification::Sha256);
        for metadata in [
            json!({"size":2,"sha256":sha}),
            json!({"size":3,"sha256":"0".repeat(64)}),
            json!({"md5":"0".repeat(32),"sha256":sha}),
            json!({"hash_sha256":"bad"}),
            json!({"size":"?"}),
        ] {
            assert!(!check.verify(&metadata).unwrap_err().retryable());
        }
    }
}
