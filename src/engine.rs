//! Silnik kolejki uploadów.
//!
//! Jeden aktor na tokio trzyma cały stan kolejki. Interfejs wysyła mu polecenia
//! ([`Command`]), a dostaje paczki zdarzeń ([`Event`]) — najwyżej kilka na sekundę,
//! niezależnie od liczby plików. Każdy upload to osobne zadanie, które czyta plik
//! strumieniowo z dysku, więc zużycie pamięci nie zależy od rozmiaru pliku.

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt, stream};
use tokio::{
    io::AsyncReadExt,
    sync::mpsc,
    time::{Instant, MissedTickBehavior},
};
use tokio_util::sync::CancellationToken;

use crate::{
    hosts::{self, Config, Host, Retry, UploadError, UploadSource, Uploaded},
    i18n::Message,
    integrity::{TransferProgress, Verification},
    scan::FileVersion,
};

pub type JobId = u64;

/// Ile razy łącznie próbujemy wysłać plik, zanim uznamy błąd za ostateczny.
pub const MAX_ATTEMPTS: u32 = 4;
/// Przerwy przed kolejnymi próbami (sekundy), jeśli serwer nie poda własnej.
const BACKOFF: [u64; (MAX_ATTEMPTS - 1) as usize] = [2, 5, 15];

/// Jak często interfejs dostaje postęp.
const TICK: Duration = Duration::from_millis(200);
/// Rozmiar kawałka czytanego z dysku. To jedyny bufor pliku w pamięci.
const CHUNK: usize = 256 * 1024;
/// Brak postępu przez ten czas przerywa próbę (zostanie ponowiona).
const STALL_SENDING: Duration = Duration::from_secs(60);
/// Po wysłaniu całości serwer może jeszcze długo przetwarzać duży plik.
const STALL_FINISHING: Duration = Duration::from_secs(15 * 60);

pub struct NewJob {
    pub id: JobId,
    pub path: PathBuf,
    pub version: FileVersion,
    pub file_name: String,
    pub host: Arc<dyn Host>,
    /// Konto i opcje hostingu z chwili dodania pliku.
    pub config: Arc<Config>,
}

pub enum Command {
    Enqueue(Vec<NewJob>),
    Cancel(JobId),
    CancelAll,
    /// Ponownie kolejkuje zadanie zakończone błędem lub anulowane — z aktualnymi
    /// ustawieniami hostingu (np. poprawionym kluczem).
    Retry(JobId, Arc<Config>),
    Recheck(JobId),
    /// Usuwa zadania z silnika; trwające są przy tym przerywane.
    Forget(Vec<JobId>),
    SetParallel(usize),
    /// Łączny limit prędkości wszystkich uploadów w bajtach na sekundę; 0 = bez limitu.
    SetSpeedLimit(u64),
}

#[derive(Clone, Debug)]
pub enum Phase {
    Queued,
    Uploading { attempt: u32, total: u64 },
    Waiting { next_attempt: u32, seconds: u64, reason: Message },
    Done(Uploaded),
    Uncertain { message: Message },
    Failed { message: Message },
    Cancelled,
}

/// Postęp jednego trwającego uploadu.
pub struct Sample {
    pub id: JobId,
    pub sent: u64,
    pub read_back: u64,
    /// Bajty na sekundę, wygładzone.
    pub speed: f64,
    /// Szacowany czas do końca w sekundach.
    pub eta: Option<u64>,
}

pub enum Event {
    Phase(JobId, Phase),
    Progress(Vec<Sample>),
}

/// Uchwyt do silnika. Wysyłanie poleceń nigdy nie blokuje.
#[derive(Clone)]
pub struct Handle(mpsc::UnboundedSender<Msg>);

impl Handle {
    pub fn send(&self, command: Command) {
        let _ = self.0.send(Msg::Command(command));
    }
}

/// Uruchamia silnik. `sink` jest wołany z wątku tokio z paczką zdarzeń.
pub fn spawn<F>(rt: &tokio::runtime::Handle, http: reqwest::Client, parallel: usize, sink: F) -> Handle
where
    F: Fn(Vec<Event>) + Send + 'static,
{
    let (tx, rx) = mpsc::unbounded_channel();
    let engine = Engine {
        http,
        tx: tx.clone(),
        sink,
        jobs: HashMap::new(),
        pending: VecDeque::new(),
        running: Vec::new(),
        slots: 0,
        per_host: HashMap::new(),
        host_delays: HashMap::new(),
        waiting: HashMap::new(),
        throttle: Arc::new(Throttle::default()),
        parallel: parallel.max(1),
        next_run: 0,
        out: Vec::new(),
    };
    rt.spawn(engine.run(rx));
    Handle(tx)
}

// ───────────────────────────── aktor ─────────────────────────────

enum Msg {
    Command(Command),
    Task { id: JobId, run: u64, host: &'static str, report: Report },
}

enum Report {
    Started { attempt: u32, progress: Arc<TransferProgress> },
    Finished { outcome: Outcome, cooldown: Option<Duration> },
}

enum Outcome {
    Done(Uploaded),
    Retry { next_attempt: u32, delay: Duration, reason: Message },
    Uncertain(Message),
    Failed(Message),
    Cancelled,
}

struct Job {
    path: PathBuf,
    version: FileVersion,
    file_name: String,
    host: Arc<dyn Host>,
    config: Arc<Config>,
    recheck: Option<Uploaded>,
    state: State,
}

enum State {
    Queued {
        attempt: u32,
    },
    Active(Active),
    /// Zakończone, anulowane albo z błędem — czeka na `Retry` lub `Forget`.
    Idle,
}

impl Job {
    fn cancel(&mut self) -> Option<Phase> {
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Idle => return None,
            State::Queued { .. } => {}
            State::Active(active) => {
                active.cancel.cancel();
                if self.recheck.is_none()
                    && let Some(progress) = active.progress
                    && progress.sent.load(Ordering::Acquire) == active.total
                {
                    return Some(Phase::Uncertain {
                        message: "Przerwano oczekiwanie na potwierdzenie. Plik może już być na serwerze.".into(),
                    });
                }
            }
        }
        Some(self.recheck.clone().map_or(Phase::Cancelled, Phase::Done))
    }
}

struct Active {
    /// Numer uruchomienia: odróżnia raporty starego zadania od nowego po `Retry`.
    run: u64,
    cancel: CancellationToken,
    progress: Option<Arc<TransferProgress>>,
    total: u64,
    meter: Meter,
}

// Nie dodajemy dowolnej wartości Retry-After do Instant: nagłówek może przekroczyć jego zakres.
struct Delay {
    since: Instant,
    duration: Duration,
}

impl Delay {
    fn remaining(&self, now: Instant) -> Duration {
        self.duration.saturating_sub(now.duration_since(self.since))
    }
}

struct Waiting {
    delay: Delay,
    reason: Message,
    seconds: u64,
}

struct Engine<F> {
    http: reqwest::Client,
    tx: mpsc::UnboundedSender<Msg>,
    sink: F,
    jobs: HashMap<JobId, Job>,
    pending: VecDeque<JobId>,
    /// Zadania w stanie `Active`.
    running: Vec<JobId>,
    /// Zajęte sloty: zadania tokio, które jeszcze nie zgłosiły końca.
    slots: usize,
    per_host: HashMap<&'static str, usize>,
    host_delays: HashMap<&'static str, Delay>,
    waiting: HashMap<JobId, Waiting>,
    throttle: Arc<Throttle>,
    parallel: usize,
    next_run: u64,
    out: Vec<Event>,
}

impl<F: Fn(Vec<Event>) + Send + 'static> Engine<F> {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Msg>) {
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut wake = None;
        loop {
            tokio::select! {
                msg = rx.recv() => {
                    let Some(msg) = msg else { break };
                    self.handle(msg);
                    // Zbierz to, co już czeka, żeby interfejs dostał jedną paczkę.
                    for _ in 0..512 {
                        match rx.try_recv() {
                            Ok(msg) => self.handle(msg),
                            Err(_) => break,
                        }
                    }
                }
                // Bez aktywnych uploadów zegar stoi: bezczynna aplikacja nie budzi procesora.
                _ = ticker.tick(), if !self.running.is_empty() => self.sample(),
                _ = async { tokio::time::sleep_until(wake.unwrap()).await }, if wake.is_some() => {}
            }
            wake = self.pump();
            if !self.out.is_empty() {
                (self.sink)(std::mem::take(&mut self.out));
            }
        }
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Command(Command::Enqueue(jobs)) => {
                for job in jobs {
                    self.pending.push_back(job.id);
                    let NewJob { id, path, version, file_name, host, config } = job;
                    let state = State::Queued { attempt: 1 };
                    self.jobs.insert(id, Job { path, version, file_name, host, config, recheck: None, state });
                }
            }
            Msg::Command(Command::Cancel(id)) => {
                if let Some(phase) = self.stop(id) {
                    self.out.push(Event::Phase(id, phase));
                }
            }
            Msg::Command(Command::CancelAll) => {
                let ids =
                    self.pending.drain(..).chain(self.running.drain(..)).chain(self.waiting.drain().map(|(id, _)| id));
                for id in ids {
                    if let Some(job) = self.jobs.get_mut(&id)
                        && let Some(phase) = job.cancel()
                    {
                        self.out.push(Event::Phase(id, phase));
                    }
                }
            }
            Msg::Command(Command::Retry(id, config)) => {
                if let Some(job) = self.jobs.get_mut(&id)
                    && matches!(job.state, State::Idle)
                    && job.recheck.is_none()
                {
                    job.state = State::Queued { attempt: 1 };
                    job.config = config;
                    self.pending.push_back(id);
                    self.out.push(Event::Phase(id, Phase::Queued));
                }
            }
            Msg::Command(Command::Recheck(id)) => {
                if let Some(job) = self.jobs.get_mut(&id)
                    && matches!(job.state, State::Idle)
                    && job.recheck.is_some()
                {
                    job.state = State::Queued { attempt: 1 };
                    self.pending.push_back(id);
                    self.out.push(Event::Phase(id, Phase::Queued));
                }
            }
            Msg::Command(Command::Forget(ids)) => {
                for id in ids {
                    self.stop(id);
                    self.jobs.remove(&id);
                }
            }
            Msg::Command(Command::SetParallel(parallel)) => self.parallel = parallel.max(1),
            Msg::Command(Command::SetSpeedLimit(rate)) => self.throttle.set_rate(rate),
            Msg::Task { id, run, host, report } => self.task_report(id, run, host, report),
        }
    }

    fn stop(&mut self, id: JobId) -> Option<Phase> {
        let job = self.jobs.get_mut(&id)?;
        match &job.state {
            State::Queued { .. } => {
                self.waiting.remove(&id);
                self.pending.retain(|&other| other != id);
            }
            State::Active(_) => self.running.retain(|&other| other != id),
            State::Idle => return None,
        }
        job.cancel()
    }

    fn task_report(&mut self, id: JobId, run: u64, host: &'static str, report: Report) {
        // Slot zwalnia się zawsze, gdy zadanie tokio faktycznie się skończyło —
        // także wtedy, gdy samo zadanie zostało już anulowane albo usunięte.
        if let Report::Finished { cooldown, .. } = &report {
            self.slots = self.slots.saturating_sub(1);
            if let Some(count) = self.per_host.get_mut(host) {
                *count = count.saturating_sub(1);
            }
            let now = Instant::now();
            if let Some(duration) = *cooldown
                && self.host_delays.get(host).is_none_or(|delay| delay.remaining(now) < duration)
            {
                self.host_delays.insert(host, Delay { since: now, duration });
            }
        }

        let Some(job) = self.jobs.get_mut(&id) else { return };
        let State::Active(active) = &mut job.state else { return };
        if active.run != run {
            return;
        }

        let phase = match report {
            Report::Started { attempt, progress } => {
                active.progress = Some(progress);
                active.meter.reset();
                Phase::Uploading { attempt, total: active.total }
            }
            Report::Finished { outcome, .. } => {
                job.state = State::Idle;
                self.running.retain(|&other| other != id);
                match outcome {
                    Outcome::Retry { next_attempt, delay, reason } => {
                        job.state = State::Queued { attempt: next_attempt };
                        let delay = Delay { since: Instant::now(), duration: delay };
                        self.waiting.insert(id, Waiting { delay, reason, seconds: 0 });
                        return;
                    }
                    Outcome::Done(uploaded) => {
                        job.recheck = uploaded.recheck.as_ref().map(|_| uploaded.clone());
                        Phase::Done(uploaded)
                    }
                    Outcome::Uncertain(message) => Phase::Uncertain { message },
                    Outcome::Failed(message) => Phase::Failed { message },
                    Outcome::Cancelled => Phase::Cancelled,
                }
            }
        };
        self.out.push(Event::Phase(id, phase));
    }

    /// Uruchamia zadania z kolejki, dopóki pozwala limit użytkownika i limit hostingu.
    fn pump(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let mut wake = None;
        let mut schedule = |delay: Duration| {
            let at = now + delay.min(Duration::from_secs(1));
            wake = Some(wake.map_or(at, |previous: Instant| previous.min(at)));
        };
        self.waiting.retain(|&id, wait| {
            let Some(Job { host, state: State::Queued { attempt }, .. }) = self.jobs.get(&id) else {
                return false;
            };
            let pause = self.host_delays.get(host.name()).map_or(Duration::ZERO, |d| d.remaining(now));
            let remaining = wait.delay.remaining(now).max(pause);
            if remaining.is_zero() {
                self.pending.push_front(id);
                self.out.push(Event::Phase(id, Phase::Queued));
                return false;
            }
            schedule(remaining);
            let seconds = remaining.as_secs().saturating_add(u64::from(remaining.subsec_nanos() > 0));
            if wait.seconds != seconds {
                wait.seconds = seconds;
                let phase = Phase::Waiting { next_attempt: *attempt, seconds, reason: wait.reason.clone() };
                self.out.push(Event::Phase(id, phase));
            }
            true
        });
        let mut index = 0;
        while self.slots < self.parallel && index < self.pending.len() {
            let id = self.pending[index];
            let Some(job) = self.jobs.get(&id) else {
                self.pending.remove(index);
                continue;
            };
            let host_limit = job.host.limits().max_parallel.unwrap_or(usize::MAX);
            if self.per_host.get(job.host.name()).copied().unwrap_or(0) >= host_limit {
                index += 1; // ten hosting jest zajęty, ale kolejny plik może iść gdzie indziej
                continue;
            }
            if let Some(delay) = self.host_delays.get(job.host.name()) {
                let remaining = delay.remaining(now);
                if !remaining.is_zero() {
                    schedule(remaining);
                    index += 1;
                    continue;
                }
            }
            self.pending.remove(index);
            self.start(id);
        }
        wake
    }

    fn start(&mut self, id: JobId) {
        let Some(job) = self.jobs.get_mut(&id) else { return };
        let State::Queued { attempt } = job.state else { return };
        let host = job.host.clone();
        let name = host.name();
        let duration = host.limits().min_request_interval;
        if !duration.is_zero() {
            self.host_delays.insert(name, Delay { since: Instant::now(), duration });
        }

        let run = self.next_run;
        self.next_run += 1;
        let cancel = CancellationToken::new();
        job.state = State::Active(Active {
            run,
            cancel: cancel.clone(),
            progress: None,
            total: job.version.size,
            meter: Meter::default(),
        });
        self.running.push(id);
        self.slots += 1;
        *self.per_host.entry(name).or_default() += 1;

        let task = Task {
            id,
            run,
            path: job.path.clone(),
            version: job.version,
            file_name: job.file_name.clone(),
            host,
            config: job.config.clone(),
            recheck: job.recheck.clone(),
            http: self.http.clone(),
            throttle: self.throttle.clone(),
            cancel,
            tx: self.tx.clone(),
        };
        tokio::spawn(task.run(attempt));
    }

    fn sample(&mut self) {
        let now = Instant::now();
        let mut samples = Vec::with_capacity(self.running.len());
        for &id in &self.running {
            let Some(Job { state: State::Active(active), .. }) = self.jobs.get_mut(&id) else { continue };
            let Some(progress) = &active.progress else { continue };
            let sent = progress.sent.load(Ordering::Relaxed).min(active.total);
            let read_back = progress.read_back.load(Ordering::Relaxed);
            let speed = if sent < active.total { active.meter.update(now, sent) } else { 0.0 };
            let eta =
                (speed > 1.0 && sent < active.total).then(|| ((active.total - sent) as f64 / speed).ceil() as u64);
            samples.push(Sample { id, sent, read_back, speed, eta });
        }
        if !samples.is_empty() {
            self.out.push(Event::Progress(samples));
        }
    }
}

// ─────────────────────── pojedynczy upload ───────────────────────

struct Task {
    id: JobId,
    run: u64,
    path: PathBuf,
    version: FileVersion,
    file_name: String,
    host: Arc<dyn Host>,
    config: Arc<Config>,
    recheck: Option<Uploaded>,
    http: reqwest::Client,
    throttle: Arc<Throttle>,
    cancel: CancellationToken,
    tx: mpsc::UnboundedSender<Msg>,
}

impl Task {
    fn report(&self, report: Report) {
        let _ = self.tx.send(Msg::Task { id: self.id, run: self.run, host: self.host.name(), report });
    }

    async fn run(mut self, attempt: u32) {
        let progress = Arc::new(TransferProgress::default());
        let cancel = self.cancel.clone();
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            result = self.attempt(attempt, &progress) => Some(result),
        };
        let mut cooldown = progress.cooldown.get().copied();
        let outcome = match result {
            None => Outcome::Cancelled,
            Some(Ok(uploaded)) => Outcome::Done(uploaded),
            Some(Err(error)) => {
                let fallback = BACKOFF[(attempt as usize - 1).min(BACKOFF.len() - 1)];
                let delay = error.retry_after.unwrap_or(Duration::from_secs(fallback));
                if error.retry == Retry::RateLimited {
                    cooldown = Some(delay);
                }
                if error.retry == Retry::IfIncomplete && progress.sent.load(Ordering::Acquire) == self.version.size {
                    Outcome::Uncertain(Message::with(
                        "Brak potwierdzenia. Sprawdź hosting przed ponowieniem, żeby nie utworzyć drugiej kopii. ({})",
                        [error.message],
                    ))
                } else if !error.retryable() || attempt >= MAX_ATTEMPTS {
                    Outcome::Failed(error.message)
                } else {
                    Outcome::Retry { next_attempt: attempt + 1, delay, reason: error.message }
                }
            }
        };
        self.report(Report::Finished { outcome, cooldown });
    }

    async fn attempt(&mut self, attempt: u32, progress: &Arc<TransferProgress>) -> Result<Uploaded, UploadError> {
        if let Some(mut uploaded) = self.recheck.take() {
            self.report(Report::Started { attempt, progress: progress.clone() });
            let check = uploaded.recheck.as_ref().expect("ponowna kontrola wymaga danych wysyłki");
            let result = check.repeat(&self.http, &uploaded.url, self.host.name(), progress).await;
            if result.confirmed() {
                uploaded.recheck = None;
            }
            if result != Verification::Unverified {
                uploaded.verification = result;
            }
            return Ok(uploaded);
        }
        // Kolejka odrzuca takie pliki już przy dodawaniu; to zabezpieczenie na wypadek,
        // gdyby plik trafił tu inną drogą. Serwer i tak by go odrzucił, a niektóre serwisy
        // po serii odmów blokują adres IP.
        if let Some(message) = hosts::refusal(&*self.host, &self.file_name) {
            return Err(UploadError::fatal(message));
        }

        let mut options = tokio::fs::OpenOptions::new();
        options.read(true);
        // FILE_SHARE_READ: równoległe odczyty tak, zapis i podmiana pliku w trakcie nie.
        #[cfg(windows)]
        options.share_mode(1);
        let file = options.open(&self.path).await.map_err(|error| unreadable(&error))?;
        check_version(&file, self.version).await?;
        let size = self.version.size;
        if self.host.limits().max_file_size.is_some_and(|max| size > max) {
            return Err(UploadError::fatal("Plik przekracza limit hostingu"));
        }

        self.report(Report::Started { attempt, progress: progress.clone() });

        // Nie oddajemy ostatniego bloku klientowi HTTP, dopóki źródło nie przejdzie kontroli.
        let version = self.version;
        let read_error = Arc::new(OnceLock::new());
        let failure = read_error.clone();
        let counter = progress.clone();
        let throttle = self.throttle.clone();
        let stream = stream::try_unfold((file, size), move |(mut file, left)| {
            let throttle = throttle.clone();
            let counter = counter.clone();
            async move {
                if left == 0 {
                    return Ok(None);
                }
                let len = left.min(CHUNK as u64) as usize;
                let mut bytes = vec![0; len];
                file.read_exact(&mut bytes).await.map_err(|error| unreadable(&error))?;
                throttle.take(len).await;
                let remaining = left - len as u64;
                if remaining == 0 || (size - remaining).is_multiple_of(8 * 1024 * 1024) {
                    check_version(&file, version).await?;
                }
                counter.sent.fetch_add(len as u64, Ordering::Release);
                Ok(Some((Bytes::from(bytes), (file, remaining))))
            }
        })
        .map_err(move |error: UploadError| {
            let _ = failure.set(error);
            std::io::Error::other("upload source read failed")
        })
        .boxed();
        let source = UploadSource { file_name: self.file_name.clone(), size, stream, progress: progress.clone() };

        let result = tokio::select! {
            result = self.host.upload(&self.http, &self.config, source) => result,
            _ = stalled(progress, size) => Err(UploadError::temporary("Połączenie przestało odpowiadać")),
        };
        if let Some(error) = read_error.get() {
            return Err(error.clone());
        }
        if result.is_ok() && progress.sent.load(Ordering::Acquire) != size {
            return Err(UploadError::fatal("Serwer zgłosił sukces przed wysłaniem całego pliku."));
        }
        result
    }
}

async fn check_version(file: &tokio::fs::File, expected: FileVersion) -> Result<(), UploadError> {
    let meta = file.metadata().await.map_err(|error| unreadable(&error))?;
    if !meta.is_file() || FileVersion::from(&meta) != expected {
        return Err(UploadError::fatal(
            "Plik zmienił się od dodania do kolejki. Dodaj go ponownie po zakończeniu zapisu.",
        ));
    }
    Ok(())
}

fn unreadable(error: &std::io::Error) -> UploadError {
    #[cfg(windows)]
    if error.raw_os_error() == Some(32) {
        return UploadError::fatal("Inny program otworzył plik do zapisu. Zamknij go i ponów wysyłkę.");
    }
    if error.kind() == std::io::ErrorKind::UnexpectedEof {
        return UploadError::fatal("Plik został skrócony w trakcie odczytu. Dodaj go ponownie po zakończeniu zapisu.");
    }
    UploadError::fatal(Message::with("Nie można odczytać pliku: {}", [error.to_string().into()]))
}

async fn stalled(progress: &TransferProgress, total: u64) {
    let counters = || (progress.sent.load(Ordering::Relaxed), progress.read_back.load(Ordering::Relaxed));
    let mut last = counters();
    let mut since = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let now = counters();
        if now != last {
            last = now;
            since = Instant::now();
            continue;
        }
        let limit = if now.0 >= total { STALL_FINISHING } else { STALL_SENDING };
        if since.elapsed() >= limit {
            return;
        }
    }
}

/// Wspólny limit prędkości wszystkich uploadów.
///
/// Każdy kawałek pliku rezerwuje swój czas na „taśmie” o zadanej przepustowości
/// i czeka na swoją kolej, więc suma prędkości nie przekracza limitu niezależnie
/// od liczby równoległych uploadów. Bez limitu kosztuje jeden odczyt atomowy.
#[derive(Default)]
struct Throttle {
    /// Bajty na sekundę; 0 = bez limitu.
    rate: AtomicU64,
    /// Chwila, od której taśma jest wolna.
    free_at: std::sync::Mutex<Option<Instant>>,
}

impl Throttle {
    /// Krótki zapas, żeby po przerwie upload ruszył od razu, ale bez długiego zrywu.
    const BURST: Duration = Duration::from_millis(250);

    fn set_rate(&self, rate: u64) {
        self.rate.store(rate, Ordering::Relaxed);
        *self.free_at.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
    }

    async fn take(&self, bytes: usize) {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }
        let cost = Duration::from_secs_f64(bytes as f64 / rate as f64);
        let start = {
            let mut free_at = self.free_at.lock().unwrap_or_else(|poison| poison.into_inner());
            let now = Instant::now();
            let floor = now.checked_sub(Self::BURST).unwrap_or(now);
            let start = free_at.map_or(now, |free| free.max(floor));
            *free_at = Some(start + cost);
            start
        };
        tokio::time::sleep_until(start).await;
    }
}

/// Prędkość liczona z okna ostatnich sekund i dodatkowo wygładzana,
/// żeby liczby i ETA nie skakały przy każdym odświeżeniu.
#[derive(Default)]
struct Meter {
    samples: VecDeque<(Instant, u64)>,
    speed: f64,
}

impl Meter {
    const WINDOW: Duration = Duration::from_secs(3);

    fn reset(&mut self) {
        self.samples.clear();
        self.speed = 0.0;
    }

    fn update(&mut self, now: Instant, sent: u64) -> f64 {
        if self.samples.back().is_some_and(|&(_, last)| sent < last) {
            self.reset();
        }
        self.samples.push_back((now, sent));
        while self.samples.len() > 2 && now.duration_since(self.samples[0].0) > Self::WINDOW {
            self.samples.pop_front();
        }

        let (start, start_sent) = self.samples[0];
        let elapsed = now.duration_since(start).as_secs_f64();
        if elapsed >= 0.4 {
            let raw = (sent - start_sent) as f64 / elapsed;
            self.speed = if self.speed <= 0.0 { raw } else { self.speed * 0.6 + raw * 0.4 };
        }
        self.speed
    }
}

#[cfg(test)]
mod tests;
