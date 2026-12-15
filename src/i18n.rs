use std::{fmt::Display, sync::LazyLock};

use serde::{Deserialize, Serialize};

include!(concat!(env!("OUT_DIR"), "/translations.rs"));

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[serde(rename = "pl")]
    Polish,
    #[serde(rename = "en")]
    English,
    #[default]
    #[serde(rename = "auto", other)]
    Auto,
}

impl Language {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Polish, Self::English];

    pub fn name(self, display: Self) -> &'static str {
        display.tr(match self {
            Self::Auto => "Automatyczny",
            Self::Polish => "polski",
            Self::English => "angielski",
        })
    }

    // Nazwa języka na liście zawsze we własnym języku, niezależnie od ustawień.
    pub fn option(self, display: Self) -> &'static str {
        match self {
            Self::Auto => self.name(display),
            Self::Polish => "Polski",
            Self::English => "English",
        }
    }

    fn from_locale(locale: &str) -> Self {
        match locale.split(['-', '_', '.', '@']).next() {
            Some(code) if code.eq_ignore_ascii_case("pl") => Self::Polish,
            _ => Self::English,
        }
    }

    pub fn resolved(self) -> Self {
        static SYSTEM: LazyLock<Language> =
            LazyLock::new(|| Language::from_locale(&sys_locale::get_locale().unwrap_or_default()));
        if self == Self::Auto { *SYSTEM } else { self }
    }

    pub fn bundle(self) -> &'static str {
        match self {
            Self::Polish => "", // Język źródłowy Slint.
            Self::English => "en",
            Self::Auto => self.resolved().bundle(),
        }
    }

    pub fn tr(self, key: &str) -> &str {
        translation(self.bundle(), key).unwrap_or(key)
    }

    pub fn format(self, key: &str, args: &[&dyn Display]) -> String {
        interpolate(self.tr(key), args.iter().map(ToString::to_string))
    }
}

fn interpolate(template: &str, mut args: impl Iterator<Item = String>) -> String {
    let mut parts = template.split("{}");
    let mut result = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        result.push_str(&args.next().expect("brak argumentu tłumaczenia"));
        result.push_str(part);
    }
    debug_assert!(args.next().is_none());
    result
}

/// Zadania w tle przechowują klucze, a nie tekst w języku obowiązującym na początku wysyłki.
#[derive(Clone, Debug)]
pub enum Message {
    Text(&'static str),
    Literal(String),
    Bytes(u64),
    Template(&'static str, Vec<Message>),
}

impl Message {
    pub fn with<const N: usize>(key: &'static str, args: [Self; N]) -> Self {
        Self::Template(key, args.into())
    }

    pub fn render(&self, language: Language) -> String {
        match self {
            Self::Text(key) => language.tr(key).to_owned(),
            Self::Literal(value) => value.clone(),
            Self::Bytes(size) => language.bytes(*size),
            Self::Template(key, args) => interpolate(language.tr(key), args.iter().map(|arg| arg.render(language))),
        }
    }

    #[cfg(test)]
    pub fn polish(&self) -> String {
        self.render(Language::Polish)
    }
}

impl From<&'static str> for Message {
    fn from(key: &'static str) -> Self {
        Self::Text(key)
    }
}

impl From<String> for Message {
    fn from(value: String) -> Self {
        Self::Literal(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_language_matches_polish_and_defaults_to_english() {
        for locale in ["pl", "pl-PL", "PL_pl.UTF-8", "pl@latin"] {
            assert_eq!(Language::from_locale(locale), Language::Polish);
        }
        for locale in ["en", "en-GB", "de_DE.UTF-8", "C", "", "pluto"] {
            assert_eq!(Language::from_locale(locale), Language::English);
        }
    }

    #[test]
    fn english_catalog_covers_window_and_controls() {
        for source in [include_str!("../ui/app.slint"), include_str!("../ui/widgets.slint")] {
            for tr in source.split("@tr(\"").skip(1) {
                let key = tr.split_once('"').unwrap().0;
                assert!(translation("en", key).is_some(), "Missing translation: {key}");
            }
        }
    }

    #[test]
    fn existing_messages_follow_language_without_translating_server_data() {
        let message =
            Message::with("{} nie przyjął pliku: „{}”", ["Catbox".into(), Message::Literal("Kolejka {}".into())]);
        assert_eq!(message.render(Language::English), "Catbox rejected the file: “Kolejka {}”");
        assert_eq!(message.polish(), "Catbox nie przyjął pliku: „Kolejka {}”");
        let size = Message::with("Plik przekracza limit {} ({})", ["Host".into(), Message::Bytes(1536)]);
        assert_eq!(size.polish(), "Plik przekracza limit Host (1,50 KB)");
        assert_eq!(size.render(Language::English), "File exceeds the size limit for Host (1.50 KB)");
    }
}
