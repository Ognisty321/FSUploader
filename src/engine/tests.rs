//! Testy silnika z podstawionym hostingiem: bez sieci, za to z prawdziwymi plikami na dysku.

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;

use super::*;
use crate::hosts::{BlockedTypes, Config, Limits, catbox::Readback, testing::serve};
use crate::integrity::Checks;

/// Hosting, który czyta strumień do końca i odpowiada według scenariusza.
#[derive(Default)]
struct FakeHost {
    name: Option<&'static str>,
    interval: Duration,
    readback_url: Option<String>,
    /// Wyniki kolejnych prób; gdy scenariusz się skończy, każda próba się udaje.
    script: Mutex<VecDeque<UploadError>>,
    /// Przerwa po każdym kawałku — pozwala złapać upload „w trakcie”.
    chunk_delay: Duration,
    answer_after_one_chunk: bool,
    blocked: BlockedTypes,
    active: AtomicUsize,
    peak: AtomicUsize,
    received: AtomicU64,
}

struct ActiveGuard<'a>(&'a AtomicUsize);

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl Host for FakeHost {
    fn name(&self) -> &'static str {
        self.name.unwrap_or("Fake")
    }

    fn limits(&self) -> Limits {
        Limits { max_file_size: None, max_parallel: None, min_request_interval: self.interval }
    }

    fn blocked_types(&self) -> BlockedTypes {
        self.blocked
    }

    async fn upload(
        &self,
        _http: &reqwest::Client,
        _config: &Config,
        mut source: UploadSource,
    ) -> Result<Uploaded, UploadError> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        let _guard = ActiveGuard(&self.active);

        if let Some(url) = &self.readback_url {
            let (mut source, check) = source.track(Checks::Sha256);
            while let Some(bytes) = source.stream.try_next().await.unwrap() {
                self.received.fetch_add(bytes.len() as u64, Ordering::SeqCst);
            }
            let recheck = Some(Readback::from(check.completed()?));
            return Ok(Uploaded { recheck, ..Uploaded::link(url) });
        }

        let mut received = 0u64;
        while let Some(chunk) = source.stream.next().await {
            received += chunk.map_err(|error| UploadError::temporary(error.to_string()))?.len() as u64;
            if self.answer_after_one_chunk {
                break;
            }
            tokio::time::sleep(self.chunk_delay).await;
        }
        self.received.fetch_add(received, Ordering::SeqCst);

        match self.script.lock().unwrap().pop_front() {
            Some(error) => Err(error),
            None => Ok(Uploaded::link(format!("https://example.test/{}?bytes={received}", source.file_name))),
        }
    }
}

struct Harness {
    engine: Handle,
    events: mpsc::UnboundedReceiver<Event>,
    host: Arc<FakeHost>,
    dir: PathBuf,
    next_id: JobId,
}

impl Harness {
    fn new(host: FakeHost, parallel: usize) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = std::env::temp_dir().join(format!(
            "fsuploader-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let (tx, events) = mpsc::unbounded_channel();
        let engine = spawn(&tokio::runtime::Handle::current(), reqwest::Client::new(), parallel, move |batch| {
            for event in batch {
                let _ = tx.send(event);
            }
        });
        Self { engine, events, host: Arc::new(host), dir, next_id: 1 }
    }

    /// Tworzy plik o podanym rozmiarze i wstawia go do kolejki.
    fn enqueue(&mut self, size: usize) -> JobId {
        self.enqueue_on(size, self.host.clone())
    }

    fn enqueue_on(&mut self, size: usize, host: Arc<dyn Host>) -> JobId {
        let id = self.next_id;
        self.next_id += 1;
        let file_name = format!("plik-{id}.bin");
        let path = self.dir.join(&file_name);
        std::fs::write(&path, vec![0xA5u8; size]).unwrap();
        self.engine.send(Command::Enqueue(vec![NewJob {
            id,
            version: FileVersion::from(&path.metadata().unwrap()),
            path,
            file_name,
            host,
            config: Arc::default(),
        }]));
        id
    }

    async fn next(&mut self) -> Event {
        tokio::time::timeout(Duration::from_secs(10), self.events.recv())
            .await
            .expect("silnik nie przysłał zdarzenia na czas")
            .expect("silnik zakończył pracę")
    }

    /// Czeka na pierwszą fazę zadania `id`, która spełnia warunek; resztę pomija.
    async fn phase(&mut self, id: JobId, wanted: impl Fn(&Phase) -> bool) -> Phase {
        loop {
            if let Event::Phase(event_id, phase) = self.next().await
                && event_id == id
                && wanted(&phase)
            {
                return phase;
            }
        }
    }

    async fn finished(&mut self, id: JobId) -> Phase {
        self.phase(id, |phase| {
            matches!(phase, Phase::Done(_) | Phase::Failed { .. } | Phase::Uncertain { .. } | Phase::Cancelled)
        })
        .await
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const MB: usize = 1024 * 1024;

#[tokio::test]
async fn streams_the_whole_file_and_reports_the_link() {
    let mut harness = Harness::new(FakeHost::default(), 2);
    let size = 3 * MB + 123; // kilka kawałków i niepełny ostatni
    let id = harness.enqueue(size);

    let started = harness.phase(id, |phase| matches!(phase, Phase::Uploading { .. })).await;
    assert!(matches!(started, Phase::Uploading { attempt: 1, total } if total == size as u64));

    let Phase::Done(Uploaded { url, .. }) = harness.finished(id).await else { panic!("upload powinien się udać") };
    assert_eq!(url, format!("https://example.test/plik-1.bin?bytes={size}"));
    assert_eq!(harness.host.received.load(Ordering::SeqCst), size as u64);
}

#[tokio::test]
async fn reports_progress_while_uploading() {
    let host = FakeHost { chunk_delay: Duration::from_millis(120), ..FakeHost::default() };
    let mut harness = Harness::new(host, 1);
    let size = 8 * CHUNK;
    let id = harness.enqueue(size);

    let mut last_sent = 0;
    loop {
        match harness.next().await {
            Event::Progress(samples) => {
                let sample = samples.iter().find(|sample| sample.id == id).expect("postęp naszego zadania");
                assert!(sample.sent >= last_sent, "postęp nie może się cofać");
                assert!(sample.sent <= size as u64);
                last_sent = sample.sent;
            }
            Event::Phase(_, Phase::Done(_)) => break,
            Event::Phase(..) => {}
        }
    }
    assert!(last_sent > 0, "w trakcie uploadu powinien przyjść choć jeden pomiar");
}

#[tokio::test]
async fn retries_explicit_rejections_and_then_succeeds() {
    let quick = |message: &'static str| UploadError {
        message: message.into(),
        retry: Retry::Safe,
        retry_after: Some(Duration::from_millis(20)),
    };
    let host = FakeHost { script: Mutex::new([quick("429"), quick("429")].into()), ..FakeHost::default() };
    let mut harness = Harness::new(host, 1);
    let id = harness.enqueue(1000);

    let waiting = harness.phase(id, |phase| matches!(phase, Phase::Waiting { .. })).await;
    assert!(matches!(waiting, Phase::Waiting { next_attempt: 2, .. }));
    let third = harness.phase(id, |phase| matches!(phase, Phase::Uploading { attempt: 3, .. })).await;
    assert!(matches!(third, Phase::Uploading { attempt: 3, total: 1000 }));
    assert!(matches!(harness.finished(id).await, Phase::Done(_)));
    // Każda próba czyta plik od początku.
    assert_eq!(harness.host.received.load(Ordering::SeqCst), 3000);
}

#[tokio::test]
async fn gives_up_after_the_last_attempt() {
    let quick = || UploadError {
        message: "Serwer jest zajęty".into(),
        retry: Retry::Safe,
        retry_after: Some(Duration::from_millis(5)),
    };
    let script: VecDeque<UploadError> = (0..MAX_ATTEMPTS).map(|_| quick()).collect();
    let mut harness = Harness::new(FakeHost { script: Mutex::new(script), ..FakeHost::default() }, 1);
    let id = harness.enqueue(100);

    let Phase::Failed { message } = harness.finished(id).await else { panic!("po ostatniej próbie ma być błąd") };
    assert_eq!(message.polish(), "Serwer jest zajęty");
    assert_eq!(harness.host.received.load(Ordering::SeqCst), 100 * MAX_ATTEMPTS as u64);
}

#[tokio::test]
async fn permanent_errors_are_not_retried() {
    let host =
        FakeHost { script: Mutex::new([UploadError::fatal("Zablokowany typ pliku")].into()), ..FakeHost::default() };
    let mut harness = Harness::new(host, 1);
    let id = harness.enqueue(100);

    let Phase::Failed { message } = harness.finished(id).await else { panic!("błąd trwały kończy zadanie") };
    assert_eq!(message.polish(), "Zablokowany typ pliku");
    assert_eq!(harness.host.received.load(Ordering::SeqCst), 100, "tylko jedna próba");
}

#[tokio::test]
async fn early_link_is_not_a_completed_upload() {
    let mut harness = Harness::new(FakeHost { answer_after_one_chunk: true, ..Default::default() }, 1);
    let id = harness.enqueue(CHUNK + 7);
    let Phase::Failed { message } = harness.finished(id).await else { panic!("serwer nie dostał końca pliku") };
    assert!(message.polish().contains("przed wysłaniem"));
    assert_eq!(harness.host.received.load(Ordering::SeqCst), CHUNK as u64);
}

#[tokio::test]
async fn lost_acknowledgement_does_not_repeat_a_complete_upload() {
    let error = UploadError::temporary("Serwer zerwał połączenie");
    let host = FakeHost { script: Mutex::new([error].into()), ..Default::default() };
    let mut harness = Harness::new(host, 1);
    let id = harness.enqueue(CHUNK + 1);
    assert!(matches!(harness.finished(id).await, Phase::Uncertain { .. }));
    assert_eq!(harness.host.received.load(Ordering::SeqCst), CHUNK as u64 + 1);
    harness.engine.send(Command::Retry(id, Arc::default()));
    assert!(matches!(harness.finished(id).await, Phase::Done(_)));
}

#[tokio::test]
async fn cancelling_after_the_last_byte_does_not_claim_the_server_cancelled() {
    let host = FakeHost { chunk_delay: Duration::from_secs(5), ..Default::default() };
    let mut harness = Harness::new(host, 1);
    let id = harness.enqueue(42);
    loop {
        if let Event::Progress(samples) = harness.next().await
            && samples.iter().any(|sample| sample.id == id && sample.sent == 42)
        {
            break;
        }
    }
    harness.engine.send(Command::Cancel(id));
    assert!(matches!(harness.finished(id).await, Phase::Uncertain { .. }));
}

#[tokio::test]
async fn retry_does_not_upload_a_different_version_of_the_same_size() {
    let host = FakeHost { script: Mutex::new([UploadError::fatal("odmowa")].into()), ..Default::default() };
    let mut harness = Harness::new(host, 1);
    let id = harness.enqueue(4);
    assert!(matches!(harness.finished(id).await, Phase::Failed { .. }));
    let path = harness.dir.join("plik-1.bin");
    std::fs::write(&path, b"inne").unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    harness.engine.send(Command::Retry(id, Arc::default()));
    let Phase::Failed { message } = harness.finished(id).await else { panic!("źródło uległo zmianie") };
    assert!(message.polish().contains("zmienił"));
    assert_eq!(harness.host.received.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn in_place_overwrite_is_blocked_or_detected_before_the_last_chunk() {
    let mut harness = Harness::new(FakeHost { chunk_delay: Duration::from_millis(100), ..Default::default() }, 1);
    let id = harness.enqueue(6 * CHUNK);
    harness.phase(id, |phase| matches!(phase, Phase::Uploading { .. })).await;
    let write = std::fs::OpenOptions::new().write(true).open(harness.dir.join("plik-1.bin"));
    #[cfg(windows)]
    {
        assert_eq!(write.unwrap_err().raw_os_error(), Some(32));
        assert!(matches!(harness.finished(id).await, Phase::Done(_)));
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        let mut writer = write.unwrap();
        writer.write_all(&vec![1; 6 * CHUNK]).unwrap();
        writer.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)).unwrap();
        assert!(matches!(harness.finished(id).await, Phase::Failed { .. }));
        assert!(harness.host.received.load(Ordering::SeqCst) < (6 * CHUNK) as u64);
    }
}

#[tokio::test]
async fn blocked_file_type_fails_without_touching_the_host() {
    // Pliki testowe mają rozszerzenie .bin.
    let host = FakeHost { blocked: BlockedTypes { extensions: &["bin"], complete: true }, ..FakeHost::default() };
    let mut harness = Harness::new(host, 1);
    let id = harness.enqueue(100);

    let Phase::Failed { message } = harness.finished(id).await else { panic!("zablokowany typ kończy zadanie") };
    assert_eq!(message.polish(), "Fake nie przyjmuje plików BIN");
    assert_eq!(message.render(crate::i18n::Language::English), "Fake does not accept BIN files");
    assert_eq!(harness.host.peak.load(Ordering::SeqCst), 0, "nic nie zostało wysłane");
}

#[tokio::test]
async fn missing_file_fails_without_touching_the_host() {
    let mut harness = Harness::new(FakeHost::default(), 1);
    let id = 77;
    harness.engine.send(Command::Enqueue(vec![NewJob {
        id,
        path: harness.dir.join("nie-ma-takiego-pliku.bin"),
        version: FileVersion::default(),
        file_name: "nie-ma-takiego-pliku.bin".into(),
        host: harness.host.clone(),
        config: Arc::default(),
    }]));

    assert!(matches!(harness.finished(id).await, Phase::Failed { .. }));
    assert_eq!(harness.host.peak.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancel_stops_a_running_upload_and_retry_starts_it_again() {
    let host = FakeHost { chunk_delay: Duration::from_millis(150), ..FakeHost::default() };
    let mut harness = Harness::new(host, 1);
    let id = harness.enqueue(6 * CHUNK);

    harness.phase(id, |phase| matches!(phase, Phase::Uploading { .. })).await;
    harness.engine.send(Command::Cancel(id));
    assert!(matches!(harness.finished(id).await, Phase::Cancelled));

    // Przerwany upload zwalnia hosting i slot.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(harness.host.active.load(Ordering::SeqCst), 0);

    harness.engine.send(Command::Retry(id, Arc::default()));
    assert!(matches!(harness.phase(id, |_| true).await, Phase::Queued));
    assert!(matches!(harness.finished(id).await, Phase::Done(_)));
}

#[tokio::test]
async fn never_runs_more_uploads_than_the_limit() {
    let host = FakeHost { chunk_delay: Duration::from_millis(40), ..FakeHost::default() };
    let mut harness = Harness::new(host, 2);
    let ids: Vec<JobId> = (0..6).map(|_| harness.enqueue(2 * CHUNK)).collect();

    let mut done = 0;
    while done < ids.len() {
        if let Event::Phase(_, Phase::Done(_)) = harness.next().await {
            done += 1;
        }
    }
    assert_eq!(harness.host.peak.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn raising_the_limit_starts_waiting_uploads() {
    let host = FakeHost { chunk_delay: Duration::from_millis(60), ..FakeHost::default() };
    let mut harness = Harness::new(host, 1);
    let ids: Vec<JobId> = (0..4).map(|_| harness.enqueue(4 * CHUNK)).collect();

    harness.phase(ids[0], |phase| matches!(phase, Phase::Uploading { .. })).await;
    harness.engine.send(Command::SetParallel(4));
    // Równoległe uploady kończą się w dowolnej kolejności, więc liczymy zakończenia.
    let mut done = 0;
    while done < ids.len() {
        if let Event::Phase(_, Phase::Done(_)) = harness.next().await {
            done += 1;
        }
    }
    assert!(harness.host.peak.load(Ordering::SeqCst) > 1, "po podniesieniu limitu uploady idą równolegle");
}

#[tokio::test]
async fn cancel_all_stops_queued_and_running_uploads() {
    let host = FakeHost { chunk_delay: Duration::from_millis(150), ..FakeHost::default() };
    let mut harness = Harness::new(host, 1);
    let ids: Vec<JobId> = (0..3).map(|_| harness.enqueue(4 * CHUNK)).collect();

    harness.phase(ids[0], |phase| matches!(phase, Phase::Uploading { .. })).await;
    harness.engine.send(Command::CancelAll);

    let mut cancelled = 0;
    while cancelled < ids.len() {
        match harness.next().await {
            Event::Phase(_, Phase::Cancelled) => cancelled += 1,
            Event::Phase(_, Phase::Done(_)) => panic!("anulowane zadanie nie może się zakończyć sukcesem"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn pacer_spaces_out_requests() {
    let host = FakeHost { interval: Duration::from_millis(80), ..Default::default() };
    let mut harness = Harness::new(host, 4);
    let start = Instant::now();
    let ids = (0..4).map(|_| harness.enqueue(10)).collect::<Vec<_>>();
    assert!(matches!(harness.finished(ids[3]).await, Phase::Done(_)));
    // Pierwsze żądanie idzie od razu, trzy kolejne czekają po 80 ms.
    assert!(start.elapsed() >= Duration::from_millis(240), "{:?}", start.elapsed());
}

#[tokio::test]
async fn rate_limit_releases_the_only_slot_but_blocks_this_host_even_after_cancel() {
    let limit = UploadError::http(reqwest::StatusCode::TOO_MANY_REQUESTS, "429", Some(Duration::from_secs(300)));
    let mut harness = Harness::new(FakeHost { script: Mutex::new([limit].into()), ..Default::default() }, 1);
    let first = harness.enqueue(100);
    let second = harness.enqueue(200);
    let wait = harness.phase(first, |p| matches!(p, Phase::Waiting { .. })).await;
    assert!(matches!(wait, Phase::Waiting { seconds: 300, next_attempt: 2, .. }));
    let other = harness.enqueue_on(300, Arc::new(FakeHost { name: Some("Other"), ..Default::default() }));
    assert!(matches!(harness.finished(other).await, Phase::Done(_)));
    harness.engine.send(Command::Cancel(first));
    assert!(matches!(harness.finished(first).await, Phase::Cancelled));
    let next = harness.enqueue_on(400, Arc::new(FakeHost { name: Some("Other"), ..Default::default() }));
    assert!(matches!(harness.finished(next).await, Phase::Done(_)));
    harness.engine.send(Command::CancelAll);
    assert!(matches!(harness.finished(second).await, Phase::Cancelled));
    assert_eq!(harness.host.received.load(Ordering::SeqCst), 100);
}

#[tokio::test]
async fn rate_limit_expires_and_resumes_without_an_extra_command() {
    let pause = Duration::from_millis(150);
    let limit = UploadError::http(reqwest::StatusCode::TOO_MANY_REQUESTS, "429", Some(pause));
    let mut harness = Harness::new(FakeHost { script: Mutex::new([limit].into()), ..Default::default() }, 1);
    let start = Instant::now();
    let first = harness.enqueue(100);
    let second = harness.enqueue(200);
    harness.phase(first, |p| matches!(p, Phase::Waiting { .. })).await;
    let mut completed = Vec::new();
    while completed.len() < 2 {
        match harness.next().await {
            Event::Phase(_, Phase::Uploading { .. }) => assert!(start.elapsed() >= pause),
            Event::Phase(id, Phase::Done(_)) => completed.push(id),
            _ => {}
        }
    }
    assert_eq!(completed, [first, second]);
    assert_eq!(harness.host.received.load(Ordering::SeqCst), 400);
}

#[tokio::test]
async fn a_manual_recheck_uses_the_original_hash_and_never_uploads_again() {
    let (url, server) = serve(vec![("200 OK", "ABd".into()), ("200 OK", "ABC".into())]).await;
    let mut harness = Harness::new(FakeHost { readback_url: Some(url.clone()), ..Default::default() }, 1);
    let path = harness.dir.join("original.bin");
    std::fs::write(&path, b"ABC").unwrap();
    harness.engine.send(Command::Enqueue(vec![NewJob {
        id: 1,
        path: path.clone(),
        version: FileVersion::from(&path.metadata().unwrap()),
        file_name: "original.bin".into(),
        host: harness.host.clone(),
        config: Arc::default(),
    }]));
    assert!(matches!(harness.finished(1).await, Phase::Done(Uploaded { verification: Verification::Unverified, .. })));
    std::fs::write(path, b"ABd").unwrap();
    for expected in [Verification::Mismatch, Verification::Sha256] {
        harness.engine.send(Command::Recheck(1));
        let Phase::Done(result) = harness.finished(1).await else { panic!("brak wyniku kontroli") };
        assert_eq!(result.verification, expected);
        assert_eq!(result.url, url);
        assert_eq!(result.recheck.is_some(), !expected.confirmed());
    }
    assert_eq!(harness.host.received.load(Ordering::SeqCst), 3);
    assert!(server.await.unwrap().iter().all(|request| request.request_line.starts_with("get ")));
}

#[tokio::test]
async fn unrelated_retry_delay_allows_the_next_file_on_the_same_host() {
    let error = UploadError::http(reqwest::StatusCode::REQUEST_TIMEOUT, "408", Some(Duration::from_secs(10)));
    let mut harness = Harness::new(FakeHost { script: Mutex::new([error].into()), ..Default::default() }, 1);
    let first = harness.enqueue(100);
    let second = harness.enqueue(200);
    harness.phase(first, |p| matches!(p, Phase::Waiting { .. })).await;
    assert!(matches!(harness.finished(second).await, Phase::Done(_)));
    harness.engine.send(Command::CancelAll);
    assert!(matches!(harness.finished(first).await, Phase::Cancelled));
}

#[test]
fn meter_smooths_speed_and_recovers_after_restart() {
    let mut meter = Meter::default();
    let start = Instant::now();
    let mut speed = 0.0;
    for tick in 0..=20u64 {
        // 1 MB/s, próbka co 200 ms
        speed = meter.update(start + Duration::from_millis(tick * 200), tick * 200_000);
    }
    assert!((speed - 1_000_000.0).abs() < 50_000.0, "{speed}");

    // Nowa próba zaczyna liczyć od zera — stare próbki nie mogą dać ujemnej prędkości.
    let restarted = meter.update(start + Duration::from_secs(5), 0);
    assert_eq!(restarted, 0.0);
}

#[tokio::test]
async fn speed_limit_caps_the_total_rate_of_all_uploads() {
    let mut harness = Harness::new(FakeHost::default(), 4);
    harness.engine.send(Command::SetSpeedLimit(4 * MB as u64));
    let start = Instant::now();
    // 2 × 2 MB przy limicie 4 MB/s: razem około sekundy, mimo że idą równolegle.
    let ids = [harness.enqueue(2 * MB), harness.enqueue(2 * MB)];
    let mut done = 0;
    while done < ids.len() {
        if let Event::Phase(_, Phase::Done(_)) = harness.next().await {
            done += 1;
        }
    }
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(700), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");

    // Zdjęcie limitu działa od razu.
    harness.engine.send(Command::SetSpeedLimit(0));
    let start = Instant::now();
    let id = harness.enqueue(8 * MB);
    assert!(matches!(harness.finished(id).await, Phase::Done(_)));
    assert!(start.elapsed() < Duration::from_millis(700), "{:?}", start.elapsed());
}

/// Hosting, który zapamiętuje klucz, z którym przyszło żądanie.
#[derive(Default)]
struct KeyHost {
    seen: Mutex<Vec<Option<String>>>,
}

#[async_trait]
impl Host for KeyHost {
    fn name(&self) -> &'static str {
        "Key"
    }

    fn limits(&self) -> Limits {
        Limits { max_file_size: None, max_parallel: None, min_request_interval: Duration::ZERO }
    }

    async fn upload(
        &self,
        _: &reqwest::Client,
        config: &Config,
        mut source: UploadSource,
    ) -> Result<Uploaded, UploadError> {
        self.seen.lock().unwrap().push(config.token().map(str::to_owned));
        match config.token() {
            Some("dobry") => {
                while source.stream.try_next().await.unwrap().is_some() {}
                Ok(Uploaded { receipt: Some("r1".into()), ..Uploaded::link("https://example.test/x") })
            }
            _ => Err(UploadError::fatal("zły klucz")),
        }
    }
}

#[tokio::test]
async fn retry_uses_the_settings_given_with_it() {
    let mut harness = Harness::new(FakeHost::default(), 1);
    let host = Arc::new(KeyHost::default());
    let path = harness.dir.join("a.bin");
    std::fs::write(&path, b"abc").unwrap();
    let wrong = Arc::new(Config { token: Some("zly".into()), ..Config::default() });
    harness.engine.send(Command::Enqueue(vec![NewJob {
        id: 5,
        version: FileVersion::from(&path.metadata().unwrap()),
        path,
        file_name: "a.bin".into(),
        host: host.clone(),
        config: wrong,
    }]));
    assert!(matches!(harness.finished(5).await, Phase::Failed { .. }));

    let fixed = Arc::new(Config { token: Some("dobry".into()), ..Config::default() });
    harness.engine.send(Command::Retry(5, fixed));
    let Phase::Done(uploaded) = harness.finished(5).await else { panic!("ponowienie z dobrym kluczem") };
    assert_eq!(uploaded.receipt.as_deref(), Some("r1"));
    assert_eq!(*host.seen.lock().unwrap(), [Some("zly".to_owned()), Some("dobry".to_owned())]);
}
