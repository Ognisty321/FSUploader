//! Formatowanie liczb i czasu w języku interfejsu.

use chrono::{Local, TimeZone};

use crate::i18n::Language;

impl Language {
    /// `1536` → `"1,50 KB"`. Jednostki binarne, trzy cyfry znaczące.
    pub fn bytes(self, n: u64) -> String {
        const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
        let mut value = n as f64;
        let mut unit = 0;
        while value >= 1024.0 && unit < UNITS.len() - 1 {
            value /= 1024.0;
            unit += 1;
        }
        if unit == 0 {
            return format!("{n} B");
        }
        let decimals = if value >= 99.95 {
            0
        } else if value >= 9.995 {
            1
        } else {
            2
        };
        let text = format!("{value:.decimals$} {}", UNITS[unit]);
        if self.resolved() == Self::Polish { text.replace('.', ",") } else { text }
    }

    /// Prędkość w bajtach na sekundę → `"3,20 MB/s"`.
    pub fn speed(self, bytes_per_second: f64) -> String {
        format!("{}/s", self.bytes(bytes_per_second.max(0.0) as u64))
    }

    pub fn when(self, unix_seconds: i64) -> String {
        let Some(time) = Local.timestamp_opt(unix_seconds, 0).single() else {
            return String::new();
        };
        let days = (Local::now().date_naive() - time.date_naive()).num_days();
        let pattern = match days {
            0 => "dziś %H:%M",
            1 => "wczoraj %H:%M",
            _ => "%d.%m.%Y",
        };
        time.format(self.tr(pattern)).to_string()
    }
}

/// Czas w sekundach → `"8 s"`, `"3 min 05 s"`, `"1 h 20 min"`.
pub fn duration(seconds: u64) -> String {
    let (h, m, s) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min {s:02} s")
    } else {
        format!("{s} s")
    }
}

/// Polska odmiana rzeczownika: `1 plik`, `2 pliki`, `5 plików`.
pub fn plural<'a>(n: usize, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    if n == 1 {
        one
    } else if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) {
        few
    } else {
        many
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_use_three_significant_digits() {
        let bytes = |n| Language::Polish.bytes(n);
        assert_eq!(Language::English.bytes(1536), "1.50 KB");
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1536), "1,50 KB");
        assert_eq!(bytes(13 * 1024 * 1024), "13,0 MB");
        assert_eq!(bytes(150 * 1024 * 1024 * 1024), "150 GB");
    }

    #[test]
    fn durations_pick_two_units() {
        assert_eq!(duration(8), "8 s");
        assert_eq!(duration(185), "3 min 05 s");
        assert_eq!(duration(4800), "1 h 20 min");
    }

    #[test]
    fn polish_plural_forms() {
        let form = |n| plural(n, "plik", "pliki", "plików");
        assert_eq!(form(1), "plik");
        assert_eq!(form(3), "pliki");
        assert_eq!(form(5), "plików");
        assert_eq!(form(12), "plików");
        assert_eq!(form(22), "pliki");
    }
}
