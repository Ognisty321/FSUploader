//! Historia uploadów zapisana lokalnie jako JSON Lines (jeden wpis na linię).
//!
//! Dopisanie wpisu to dopisanie jednej linii, bez przepisywania pliku.
//! Zapisy wykonuje osobne zadanie w tle, po kolei, więc interfejs nigdy nie czeka na dysk.

use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::AsyncWriteExt,
    sync::{mpsc, oneshot},
};

use crate::{hosts::Uploaded, integrity::Verification};

/// Starsze wpisy są obcinane przy starcie.
const MAX_ENTRIES: usize = 5000;

#[derive(Clone, Serialize, Deserialize)]
pub struct Entry {
    /// Identyfikator ważny tylko w tej sesji (do usuwania z listy).
    #[serde(skip)]
    pub id: i32,
    pub name: String,
    pub size: u64,
    pub url: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<Verification>,
    /// Czas zakończenia uploadu, sekundy od epoki Unix.
    pub time: i64,
    /// Dane do usunięcia pliku z serwera (patrz `Host::delete`); brak = nie da się usunąć.
    /// Mogą zawierać token (np. konta gościa Gofile), więc w pliku są zaszyfrowane jak klucze.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "sealed")]
    pub receipt: Option<String>,
}

mod sealed {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(receipt: &Option<String>, serializer: S) -> Result<S::Ok, S::Error> {
        match receipt {
            Some(receipt) => serializer.serialize_some(&crate::secret::seal(receipt)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
        let stored = Option::<String>::deserialize(deserializer)?;
        Ok(stored.map(|stored| crate::secret::open(&stored)).filter(|receipt| !receipt.is_empty()))
    }
}

enum Write {
    Append(String),
    Replace(String),
    Flush(oneshot::Sender<()>),
}

pub struct History {
    /// Od najstarszego do najnowszego.
    entries: Vec<Entry>,
    next_id: i32,
    writer: mpsc::UnboundedSender<Write>,
}

impl History {
    #[cfg(debug_assertions)]
    pub fn preview(entries: Vec<Entry>) -> Self {
        // W trybie pokazowym nie ma zadania zapisującego historię na dysku.
        let (writer, _) = mpsc::unbounded_channel();
        Self { next_id: entries.len() as i32, entries, writer }
    }

    pub fn open(path: PathBuf, rt: &tokio::runtime::Handle) -> Self {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        // Uszkodzona linia (np. po nagłym wyłączeniu) nie psuje reszty historii.
        let mut entries: Vec<Entry> = text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        let overflow = entries.len().saturating_sub(MAX_ENTRIES);
        entries.drain(..overflow);
        for (index, entry) in entries.iter_mut().enumerate() {
            entry.id = index as i32;
        }

        let (writer, rx) = mpsc::unbounded_channel();
        rt.spawn(write_loop(path, rx));

        let history = Self { next_id: entries.len() as i32, entries, writer };
        if overflow > 0 {
            history.rewrite();
        }
        history
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn get(&self, id: i32) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub fn push(&mut self, name: String, size: u64, uploaded: &Uploaded, host: &str) -> &Entry {
        let entry = Entry {
            id: self.next_id,
            name,
            size,
            url: uploaded.url.clone(),
            host: host.to_owned(),
            verification: Some(uploaded.verification),
            time: chrono::Utc::now().timestamp(),
            receipt: uploaded.receipt.clone(),
        };
        self.next_id += 1;
        if let Ok(line) = serde_json::to_string(&entry) {
            let _ = self.writer.send(Write::Append(line));
        }
        self.entries.push(entry);
        self.entries.last().expect("przed chwilą dodany")
    }

    pub fn set_verification(&mut self, id: i32, result: Verification) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) else { return false };
        if entry.verification == Some(result) {
            return false;
        }
        entry.verification = Some(result);
        self.rewrite();
        true
    }

    pub fn remove(&mut self, id: i32) {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.id != id);
        if self.entries.len() != before {
            self.rewrite();
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.rewrite();
    }

    /// Czeka (krótko), aż wszystkie zlecone zapisy trafią na dysk. Do wywołania przy zamykaniu.
    pub fn flush(&self, rt: &tokio::runtime::Handle) {
        let (done, wait) = oneshot::channel();
        if self.writer.send(Write::Flush(done)).is_ok() {
            let _ = rt.block_on(async { tokio::time::timeout(Duration::from_secs(2), wait).await });
        }
    }

    fn rewrite(&self) {
        let mut text = String::new();
        for entry in &self.entries {
            if let Ok(line) = serde_json::to_string(entry) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        let _ = self.writer.send(Write::Replace(text));
    }
}

async fn write_loop(path: PathBuf, mut rx: mpsc::UnboundedReceiver<Write>) {
    if let Some(dir) = path.parent() {
        let _ = tokio::fs::create_dir_all(dir).await;
    }
    while let Some(write) = rx.recv().await {
        let result = match write {
            Write::Append(line) => append(&path, &line).await,
            Write::Replace(text) => replace(&path, &text).await,
            Write::Flush(done) => {
                let _ = done.send(());
                Ok(())
            }
        };
        if let Err(error) = result {
            eprintln!("Nie udało się zapisać historii: {error}");
        }
    }
}

async fn append(path: &Path, line: &str) -> io::Result<()> {
    let mut file = tokio::fs::OpenOptions::new().create(true).append(true).open(path).await?;
    file.write_all(format!("{line}\n").as_bytes()).await?;
    file.flush().await
}

/// Zapis przez plik tymczasowy i zamianę nazwy: historia nigdy nie zostaje w połowie zapisana.
async fn replace(path: &Path, text: &str) -> io::Result<()> {
    let temp = path.with_extension("tmp");
    tokio::fs::write(&temp, text).await?;
    tokio::fs::rename(&temp, path).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipts_are_sealed_on_disk_and_open_back() {
        let entry = Entry {
            id: 0,
            name: "a.txt".into(),
            size: 1,
            url: "https://gofile.io/d/x".into(),
            host: "Gofile".into(),
            verification: Some(Verification::Sha256),
            time: 0,
            receipt: Some("folder-1 tajny-token".into()),
        };
        let line = serde_json::to_string(&entry).unwrap();
        assert_eq!(line.contains("tajny-token"), !cfg!(windows), "{line}");
        let back: Entry = serde_json::from_str(&line).unwrap();
        assert_eq!(back.receipt.as_deref(), Some("folder-1 tajny-token"));
        assert_eq!(back.verification, Some(Verification::Sha256));

        let old: Entry =
            serde_json::from_str(r#"{"name":"a","size":1,"url":"u","host":"LegacyHost","time":0}"#).unwrap();
        assert_eq!(old.host, "LegacyHost");
        assert_eq!(old.verification, None);
        assert_eq!(old.receipt, None, "wpisy sprzed tej wersji wczytują się bez zmian");
    }
}
