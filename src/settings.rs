//! Ustawienia zapisane lokalnie: motyw, kolejka, format linków i konta hostingów.

use std::{collections::BTreeMap, fs, io, path::Path, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::hosts::{Access, Config, Host};
use crate::i18n::Language;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Language,
    /// `None` = motyw systemu.
    pub dark: Option<bool>,
    pub parallel: usize,
    /// W starszym formacie zapisywano tylko jeden cel.
    #[serde(skip_serializing)]
    host: Option<String>,
    selected_hosts: Vec<String>,
    /// Łączny limit prędkości w bajtach na sekundę; 0 = bez limitu.
    pub speed_limit: u64,
    pub link_format: LinkFormat,
    /// Po opróżnieniu kolejki nowe linki same trafiają do schowka.
    pub auto_copy: bool,
    /// Konto i opcje każdego hostingu, według jego nazwy.
    pub hosts: BTreeMap<String, HostSettings>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: Language::Auto,
            dark: None,
            parallel: 3,
            host: None,
            selected_hosts: Vec::new(),
            speed_limit: 0,
            link_format: LinkFormat::Plain,
            auto_copy: false,
            hosts: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HostSettings {
    /// Dla hostingów z kontem opcjonalnym: czy wysyłać z kontem.
    pub use_account: bool,
    /// Klucz konta; w pliku zaszyfrowany (patrz `secret.rs`).
    #[serde(with = "sealed")]
    pub token: String,
    /// Wartości dodatkowych pól hostingu.
    pub values: BTreeMap<String, String>,
}

/// Progi limitu prędkości do wyboru w ustawieniach (MB/s; 0 = bez limitu).
pub const SPEED_STEPS: [u64; 9] = [0, 1, 2, 5, 10, 20, 50, 100, 200];

impl Settings {
    pub fn load(path: &Path) -> Self {
        fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    /// Zapis przez plik tymczasowy: przerwany zapis nie zostawi połowy ustawień.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let temp = path.with_extension("tmp");
        fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temp, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&temp, path)
    }

    pub fn host(&self, name: &str) -> HostSettings {
        self.hosts.get(name).cloned().unwrap_or_default()
    }

    pub fn host_mut(&mut self, name: &str) -> &mut HostSettings {
        self.hosts.entry(name.to_owned()).or_default()
    }

    pub fn restore_selection(&mut self, hosts: &[Arc<dyn Host>]) {
        if self.selected_hosts.is_empty() {
            self.selected_hosts.extend(self.host.take());
        }
        self.selected_hosts.retain(|name| hosts.iter().any(|host| host.name() == name));
        self.selected_hosts.sort();
        self.selected_hosts.dedup();
        if self.selected_hosts.is_empty() {
            self.selected_hosts.push(hosts[0].name().to_owned());
        }
    }

    pub fn selected(&self, name: &str) -> bool {
        self.selected_hosts.iter().any(|selected| selected == name)
    }

    /// Nie pozwalamy odznaczyć ostatniego celu.
    pub fn select_host(&mut self, name: &str, only: bool) -> bool {
        if only {
            self.selected_hosts.clear();
        }
        if let Some(index) = self.selected_hosts.iter().position(|selected| selected == name) {
            if self.selected_hosts.len() == 1 {
                return false;
            }
            self.selected_hosts.remove(index);
        } else {
            self.selected_hosts.push(name.to_owned());
        }
        true
    }

    /// Czy upload na ten hosting pójdzie z kontem.
    pub fn uses_account(&self, host: &dyn Host) -> bool {
        match host.access() {
            Access::Anonymous => false,
            Access::Optional(_) => self.hosts.get(host.name()).is_some_and(|saved| saved.use_account),
            Access::Required(_) => true,
        }
    }

    /// Ustawienia, z którymi pójdzie upload na ten hosting.
    pub fn config(&self, host: &dyn Host) -> Config {
        let saved = self.host(host.name());
        let token = self.uses_account(host).then_some(saved.token).filter(|token| !token.trim().is_empty());
        Config { token, values: saved.values }
    }

    /// Indeks bieżącego limitu prędkości w [`SPEED_STEPS`].
    pub fn speed_index(&self) -> usize {
        SPEED_STEPS.iter().position(|&step| step * MB == self.speed_limit).unwrap_or(0)
    }
}

const MB: u64 = 1024 * 1024;

pub fn speed_label(step: u64) -> String {
    if step == 0 { "Bez limitu".to_owned() } else { format!("{step} MB/s") }
}

pub fn speed_bytes(step: u64) -> u64 {
    step * MB
}

/// Postać kopiowanych linków.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkFormat {
    #[default]
    Plain,
    Markdown,
    Bbcode,
    Html,
}

impl LinkFormat {
    pub const ALL: [LinkFormat; 4] = [LinkFormat::Plain, LinkFormat::Markdown, LinkFormat::Bbcode, LinkFormat::Html];

    pub fn label(self) -> &'static str {
        match self {
            LinkFormat::Plain => "Sam link",
            LinkFormat::Markdown => "Markdown",
            LinkFormat::Bbcode => "BBCode (fora)",
            LinkFormat::Html => "HTML",
        }
    }

    pub fn render(self, name: &str, url: &str) -> String {
        match self {
            LinkFormat::Plain => url.to_owned(),
            LinkFormat::Markdown => {
                let name = name.replace('\\', "\\\\").replace('[', "\\[").replace(']', "\\]");
                let url = url.replace('(', "%28").replace(')', "%29").replace(' ', "%20");
                format!("[{name}]({url})")
            }
            LinkFormat::Bbcode => format!("[url={url}]{name}[/url]"),
            LinkFormat::Html => format!("<a href=\"{}\">{}</a>", escape_html(url), escape_html(name)),
        }
    }
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

mod sealed {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(token: &str, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&crate::secret::seal(token))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
        Ok(crate::secret::open(&String::deserialize(deserializer)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_formats() {
        let (name, url) = ("raport [v2] <a>.pdf", "https://x.test/a(1)");
        assert_eq!(LinkFormat::Plain.render(name, url), url);
        assert_eq!(LinkFormat::Markdown.render(name, url), r"[raport \[v2\] <a>.pdf](https://x.test/a%281%29)");
        assert_eq!(LinkFormat::Bbcode.render(name, url), "[url=https://x.test/a(1)]raport [v2] <a>.pdf[/url]");
        assert_eq!(LinkFormat::Html.render(name, url), "<a href=\"https://x.test/a(1)\">raport [v2] &lt;a&gt;.pdf</a>");
    }

    #[test]
    fn tokens_survive_a_save_and_load_and_are_not_stored_as_plain_text_on_windows() {
        let dir = std::env::temp_dir().join(format!("fsuploader-settings-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut settings = Settings::default();
        settings.host_mut("Gofile").token = "tajny-token".into();
        settings.host_mut("Gofile").use_account = true;
        settings.save(&path).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.contains("tajny-token"), !cfg!(windows), "{text}");
        let loaded = Settings::load(&path);
        assert_eq!(loaded.host("Gofile").token, "tajny-token");
        assert!(loaded.host("Gofile").use_account);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn old_settings_files_still_load() {
        let settings: Settings = serde_json::from_str(r#"{"dark":true,"parallel":5,"host":"LegacyHost"}"#).unwrap();
        assert_eq!((settings.parallel, settings.speed_limit, settings.link_format), (5, 0, LinkFormat::Plain));
        assert_eq!(settings.language, Language::Auto);
    }

    #[test]
    fn language_round_trip_and_unknown_language_preserve_preferences() {
        for language in Language::ALL {
            let settings = Settings { language, ..Default::default() };
            let saved = serde_json::to_vec(&settings).unwrap();
            assert_eq!(serde_json::from_slice::<Settings>(&saved).unwrap().language, language);
        }
        let settings: Settings = serde_json::from_str(r#"{"language":"fr","parallel":5,"dark":true}"#).unwrap();
        assert_eq!((settings.language, settings.parallel, settings.dark), (Language::Auto, 5, Some(true)));
    }

    #[test]
    fn selection_migrates_and_survives_a_restart() {
        let hosts = crate::hosts::all();
        let mut settings: Settings = serde_json::from_str(r#"{"host":"Gofile"}"#).unwrap();
        settings.restore_selection(&hosts);
        assert_eq!(settings.selected_hosts, ["Gofile"]);
        assert!(!settings.select_host("Gofile", false));
        assert!(settings.select_host("Catbox", false));
        let mut loaded: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        loaded.restore_selection(&hosts);
        assert_eq!(loaded.selected_hosts, ["Catbox", "Gofile"]);
        assert!(loaded.select_host("Catbox", false));
        assert_eq!(loaded.selected_hosts, ["Gofile"]);
        assert!(loaded.select_host("Litterbox", true));
        assert_eq!(loaded.selected_hosts, ["Litterbox"]);
    }

    #[test]
    fn unavailable_and_repeated_targets_do_not_add_extra_uploads() {
        let hosts = crate::hosts::all();
        let mut settings: Settings =
            serde_json::from_str(r#"{"selected_hosts":["Unknown","Gofile","Gofile"]}"#).unwrap();
        settings.restore_selection(&hosts);
        assert_eq!(settings.selected_hosts, ["Gofile"]);
        settings.selected_hosts = vec!["Unknown".into()];
        settings.restore_selection(&hosts);
        assert_eq!(settings.selected_hosts, [hosts[0].name()]);
    }
}
