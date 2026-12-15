use std::{collections::HashSet, sync::Arc};

use super::{PARALLEL_CAP, Row};
use crate::{
    engine::{JobId, NewJob, Phase},
    hosts::{self, Access, Config, Host},
    i18n::Message,
    scan::FoundFile,
    settings::Settings,
};

/// Wybór i ustawienia z chwili dodania plików, jeszcze przed skanowaniem folderów.
pub(super) struct Target {
    host: Arc<dyn Host>,
    config: Arc<Config>,
}

pub(super) fn targets(hosts: &[Arc<dyn Host>], settings: &Settings) -> Vec<Target> {
    hosts
        .iter()
        .filter(|host| settings.selected(host.name()))
        .map(|host| Target { host: host.clone(), config: Arc::new(settings.config(&**host)) })
        .collect()
}

pub(super) fn max_parallel(hosts: &[Arc<dyn Host>], settings: &Settings) -> usize {
    hosts
        .iter()
        .filter(|host| settings.selected(host.name()))
        .map(|host| host.limits().max_parallel.unwrap_or(PARALLEL_CAP).min(PARALLEL_CAP))
        .sum::<usize>()
        .clamp(1, PARALLEL_CAP)
}

pub(super) fn plan(
    files: &[FoundFile],
    targets: &[Target],
    existing: &[Row],
    first_id: JobId,
) -> (Vec<Row>, Vec<NewJob>) {
    let mut busy: HashSet<_> =
        existing.iter().filter(|row| row.is_pending()).map(|row| (&row.path, row.host.name())).collect();
    let mut rows = Vec::new();
    let mut jobs = Vec::new();
    // Grupujemy według pliku: kopie na różne hostingi trafiają do kolejki obok siebie.
    for file in files {
        for Target { host, config } in targets {
            if !busy.insert((&file.path, host.name())) {
                continue;
            }
            let id = first_id + rows.len() as JobId;
            let refusal = match host.limits().max_file_size.filter(|&max| file.version.size > max) {
                Some(max) => {
                    Some(Message::with("Plik przekracza limit {} ({})", [host.name().into(), Message::Bytes(max)]))
                }
                None => hosts::refusal(&**host, &file.name),
            };
            let needs_key =
                refusal.is_none() && matches!(host.access(), Access::Required(_)) && config.token().is_none();
            let phase = if let Some(message) = refusal {
                Phase::Failed { message }
            } else if needs_key {
                Phase::Failed {
                    message: Message::with(
                        "{} wymaga klucza konta. Dodaj go w Ustawieniach i ponów.",
                        [host.name().into()],
                    ),
                }
            } else {
                jobs.push(NewJob {
                    id,
                    path: file.path.clone(),
                    file_name: file.name.clone(),
                    version: file.version,
                    host: host.clone(),
                    config: config.clone(),
                });
                Phase::Queued
            };
            rows.push(Row {
                id,
                path: file.path.clone(),
                name: file.name.clone(),
                host: host.clone(),
                version: file.version,
                sent: 0,
                read_back: 0,
                speed: 0.0,
                eta: None,
                in_engine: matches!(phase, Phase::Queued),
                history_id: None,
                phase,
                needs_key,
            });
        }
    }
    (rows, jobs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, size: u64) -> FoundFile {
        FoundFile {
            path: name.into(),
            name: name.into(),
            version: crate::scan::FileVersion { size, ..Default::default() },
        }
    }

    #[test]
    fn files_are_paired_with_each_target_and_keep_separate_settings() {
        let hosts = hosts::all();
        let mut settings = Settings::default();
        settings.select_host("Catbox", true);
        settings.select_host("Litterbox", false);
        settings.host_mut("Catbox").use_account = true;
        settings.host_mut("Catbox").token = "catbox-test".into();
        settings.host_mut("Litterbox").values.insert("time".into(), "24h".into());
        let selected = targets(&hosts, &settings);
        assert_eq!(max_parallel(&hosts, &settings), 6);
        settings.select_host("Gofile", true);
        settings.host_mut("Catbox").token.clear();

        let files = [file("a.txt", 123), file("b.txt", 456), file("a.txt", 123)];
        let (rows, jobs) = plan(&files, &selected, &[], 7);
        assert_eq!(rows.len(), 4);
        let pairs: Vec<_> = jobs.iter().map(|job| (job.id, job.file_name.as_str(), job.host.name())).collect();
        assert_eq!(
            pairs,
            [(7, "a.txt", "Catbox"), (8, "a.txt", "Litterbox"), (9, "b.txt", "Catbox"), (10, "b.txt", "Litterbox")]
        );
        assert_eq!(jobs[0].config.token(), Some("catbox-test"));
        assert_eq!(jobs[1].config.token(), None);
        assert_eq!(jobs[1].config.get("time"), Some("24h"));
        assert_eq!(jobs[0].config.get("time"), None);

        settings.select_host("Catbox", false);
        let (_, added) = plan(&files, &targets(&hosts, &settings), &rows, 11);
        assert_eq!(added.len(), 2);
        assert!(added.iter().all(|job| job.host.name() == "Gofile"));
    }

    #[test]
    fn refusal_or_missing_key_does_not_block_other_hosts() {
        let hosts = hosts::all();
        let mut settings = Settings::default();
        for name in ["Catbox", "Gofile", "Pixeldrain"] {
            settings.select_host(name, false);
        }
        let files = [file("huge.zip", 300 * 1024 * 1024), file("setup.exe", 100)];
        let (rows, jobs) = plan(&files, &targets(&hosts, &settings), &[], 1);
        assert_eq!(jobs.len(), 2);
        assert!(jobs.iter().all(|job| job.host.name() == "Gofile"));
        assert_eq!(rows.iter().filter(|row| row.is_skipped()).count(), 2);
        assert_eq!(rows.iter().filter(|row| row.needs_key).count(), 2);
        assert_eq!(rows.iter().filter(|row| row.is_pending()).count(), 2);
    }
}
