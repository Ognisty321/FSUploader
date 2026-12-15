//! Spina interfejs z silnikiem kolejki.
//!
//! Wszystko tutaj działa na wątku interfejsu i nie robi żadnego I/O: dysk, sieć
//! i schowek są zawsze po stronie tokio, a wyniki wracają przez [`on_ui`]. Dzięki temu
//! okno nie ma jak się zawiesić, niezależnie od tego, co dzieje się z uploadami.

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use slint::{
    ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel,
    winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent},
};

use crate::{
    AppWindow, HistoryItem, HostCard, HostField, HostOption, ItemState, QueueItem, clip,
    engine::{self, Command, Event, JobId, NewJob, Phase},
    format,
    history::{Entry, History},
    hosts::{self, Access, Config, FieldKind, Host},
    i18n::{Language, Message},
    integrity::Verification,
    scan::{self, FileVersion, FoundFile},
    secret,
    settings::{self, LinkFormat, SPEED_STEPS, Settings},
};

/// Neutralny identyfikator klienta HTTP. Zmień, jeśli hosting wymaga własnego.
const USER_AGENT: &str = concat!("uploader/", env!("CARGO_PKG_VERSION"));
/// Górna granica liczby równoczesnych wysyłek w całej kolejce.
const PARALLEL_CAP: usize = 16;

#[cfg(debug_assertions)]
mod dev;
mod uploads;

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Dostęp do aplikacji z wątku interfejsu (obsługa kliknięć, zegary).
fn with_app(f: impl FnOnce(&App)) {
    let app = APP.with(|slot| slot.borrow().clone());
    if let Some(app) = app {
        f(&app);
    }
}

/// Jedyna droga z wątków tokio do interfejsu.
pub fn on_ui(f: impl FnOnce(&App) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_app(f));
}

/// Wiersz kolejki: dane, z których powstaje to, co widać w oknie.
struct Row {
    id: JobId,
    path: PathBuf,
    name: String,
    host: Arc<dyn Host>,
    version: FileVersion,
    sent: u64,
    read_back: u64,
    speed: f64,
    eta: Option<u64>,
    phase: Phase,
    history_id: Option<i32>,
    /// Czy silnik zna to zadanie (pliki odrzucone przed startem do niego nie trafiają).
    in_engine: bool,
    /// Odrzucony, bo hosting wymaga klucza, którego jeszcze nie ma — „Ponów” po jego dodaniu.
    needs_key: bool,
}

impl Row {
    fn is_pending(&self) -> bool {
        matches!(self.phase, Phase::Queued | Phase::Uploading { .. } | Phase::Waiting { .. })
    }

    /// Plik odrzucony już przy dodawaniu (za duży albo typu, którego hosting nie przyjmuje).
    fn is_skipped(&self) -> bool {
        matches!(self.phase, Phase::Failed { .. }) && !self.in_engine && !self.needs_key
    }

    fn link(&self) -> Option<&str> {
        match &self.phase {
            Phase::Done(uploaded) => Some(&uploaded.url),
            _ => None,
        }
    }

    fn mismatch(&self) -> bool {
        matches!(&self.phase, Phase::Done(uploaded) if uploaded.verification == Verification::Mismatch)
    }

    fn item(&self, lang: Language) -> QueueItem {
        // Liczby idą do osobnych pól: okno ustawia je w kolumnach, wyrównane do prawej.
        let total_size = SharedString::from(lang.bytes(self.version.size));
        let mut size = total_size.clone();
        let (mut speed, mut eta) = (String::new(), String::new());
        let mut url = "";
        let (state, detail, trailing, progress) = match &self.phase {
            Phase::Queued if self.history_id.is_some() => {
                (ItemState::Queued, lang.tr("Weryfikacja w kolejce").into(), String::new(), 0.0)
            }
            Phase::Queued => (ItemState::Queued, lang.tr("W kolejce").to_owned(), String::new(), 0.0),
            Phase::Uploading { total, .. } if self.read_back > 0 => {
                let percent = self.read_back.saturating_mul(100) / (*total).max(1);
                (ItemState::Finishing, lang.tr("Sprawdzam SHA-256").into(), format!("{percent}%"), 1.0)
            }
            Phase::Uploading { .. } if self.history_id.is_some() => {
                (ItemState::Finishing, lang.tr("Sprawdzam…").into(), String::new(), 1.0)
            }
            Phase::Uploading { total, .. } if self.sent >= *total => {
                (ItemState::Finishing, lang.tr("Czekam na potwierdzenie…").to_owned(), "100%".into(), 1.0)
            }
            Phase::Uploading { attempt, .. } => {
                size = lang.format("{} z {}", &[&lang.bytes(self.sent), &size]).into();
                if self.speed > 1.0 {
                    speed = lang.speed(self.speed);
                }
                if let Some(seconds) = self.eta {
                    eta = format::duration(seconds);
                }
                let detail = if *attempt > 1 {
                    lang.format("Wysyłanie · próba {} z {}", &[attempt, &engine::MAX_ATTEMPTS])
                } else {
                    lang.tr("Wysyłanie").to_owned()
                };
                let progress = self.sent as f32 / self.version.size.max(1) as f32;
                (ItemState::Uploading, detail, format!("{}%", (progress * 100.0) as u32), progress)
            }
            Phase::Waiting { next_attempt, seconds, reason } => {
                let wait = format::duration(*seconds);
                let retry = lang.format("Ponawiam za {} ({}/{})", &[&wait, next_attempt, &engine::MAX_ATTEMPTS]);
                let detail = format!("{retry} · {}", reason.render(lang));
                (ItemState::Waiting, detail, String::new(), 0.0)
            }
            Phase::Done(uploaded) => {
                url = &uploaded.url;
                let state = match uploaded.verification {
                    Verification::Mismatch => ItemState::Mismatch,
                    Verification::Unverified => ItemState::Unverified,
                    _ => ItemState::Done,
                };
                (state, format!("{} · {url}", lang.tr(uploaded.verification.label())), String::new(), 1.0)
            }
            Phase::Uncertain { message } => (ItemState::Uncertain, message.render(lang), String::new(), 0.0),
            Phase::Failed { message } => (ItemState::Failed, message.render(lang), String::new(), 0.0),
            Phase::Cancelled => (ItemState::Cancelled, lang.tr("Anulowano").to_owned(), String::new(), 0.0),
        };
        QueueItem {
            id: self.id as i32,
            name: self.name.as_str().into(),
            host: if detail.starts_with(self.host.name()) { "".into() } else { self.host.name().into() },
            detail: detail.into(),
            url: url.into(),
            size,
            total_size,
            speed: speed.into(),
            eta: eta.into(),
            trailing: trailing.into(),
            progress,
            state,
            can_retry: self.in_engine || self.needs_key,
            can_recheck: matches!(&self.phase, Phase::Done(uploaded) if uploaded.recheck.is_some()),
        }
    }
}

/// Wynik sprawdzania konta pokazywany pod polem klucza.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckState {
    None = 0,
    Ok = 1,
    Failed = 2,
    Checking = 3,
}

#[derive(Default)]
struct HistoryFilter {
    query: String,
    host: Option<&'static str>,
}

impl HistoryFilter {
    fn matches(&self, entry: &Entry) -> bool {
        self.host.is_none_or(|host| host == entry.host)
            && (self.query.is_empty()
                || [&entry.name, &entry.url, &entry.host].iter().any(|text| text.to_lowercase().contains(&self.query)))
    }
}

fn copyable_history(items: &VecModel<HistoryItem>) -> impl Iterator<Item = HistoryItem> + '_ {
    let selected = items.iter().any(|item| item.selected);
    items.iter().filter(move |item| !item.mismatch && (!selected || item.selected))
}

/// Kopiujemy widoczne wpisy w kolejności listy, a nie w kolejności zaznaczania.
fn history_links(items: &VecModel<HistoryItem>) -> Vec<(String, String)> {
    copyable_history(items).map(|item| (item.name.to_string(), item.url.to_string())).collect()
}

pub struct App {
    ui: slint::Weak<AppWindow>,
    rt: tokio::runtime::Handle,
    http: reqwest::Client,
    engine: engine::Handle,
    hosts: Vec<Arc<dyn Host>>,
    /// Wiersze w kolejności dodania; identyfikatory rosną, więc szukamy binarnie.
    rows: RefCell<Vec<Row>>,
    queue: Rc<VecModel<QueueItem>>,
    next_id: Cell<JobId>,
    history: RefCell<History>,
    history_model: Rc<VecModel<HistoryItem>>,
    history_filter: RefCell<HistoryFilter>,
    /// Wpisy historii, dla których trwa usuwanie z serwera.
    deleting: RefCell<HashSet<i32>>,
    host_options: Rc<VecModel<HostOption>>,
    host_cards: Rc<VecModel<HostCard>>,
    /// Wynik sprawdzenia konta dla każdego hostingu.
    checks: RefCell<Vec<(Message, CheckState)>>,
    settings: RefCell<Settings>,
    settings_path: PathBuf,
    paste_dir: PathBuf,
    clipboard: RefCell<Option<arboard::Clipboard>>,
    picking: Cell<bool>,
    pasting: Cell<bool>,
    dropped: RefCell<Vec<PathBuf>>,
    /// Pliki ukończone od ostatniego opróżnienia kolejki (do automatycznego kopiowania).
    batch: RefCell<Vec<JobId>>,
    drop_timer: Timer,
    toast_timer: Timer,
    toast_message: RefCell<Option<Message>>,
    save_timer: Timer,
}

pub fn start(
    ui: &AppWindow,
    rt: tokio::runtime::Handle,
    files: Vec<PathBuf>,
) -> Result<Rc<App>, Box<dyn std::error::Error>> {
    let dirs = directories::ProjectDirs::from("", "", "FSUploader")
        .ok_or(Language::Auto.tr("Nie można ustalić katalogu danych użytkownika."))?;
    // W buildzie debug `FSUPLOADER_PROFILE=katalog` przenosi ustawienia, historię i schowek do piaskownicy,
    // żeby klikanie po oknie w trybie pokazowym nie ruszało prawdziwych danych użytkownika.
    let sandbox = if cfg!(debug_assertions) { std::env::var_os("FSUPLOADER_PROFILE").map(PathBuf::from) } else { None };
    let (config_dir, data_dir, cache_dir) = match &sandbox {
        Some(dir) => (dir.join("config"), dir.join("data"), dir.join("cache")),
        None => (dirs.config_dir().to_owned(), dirs.data_dir().to_owned(), dirs.cache_dir().to_owned()),
    };
    let settings_path = config_dir.join("settings.json");
    let mut settings = Settings::load(&settings_path);
    let history = History::open(data_dir.join("history.jsonl"), &rt);
    let paste_dir = cache_dir.join("schowek");
    {
        let paste_dir = paste_dir.clone();
        rt.spawn_blocking(move || clip::clean(&paste_dir));
    }

    let hosts = hosts::all();
    if hosts.is_empty() {
        return Err(settings.language.tr("Brak modułów hostingów w src/hosts.").into());
    }
    settings.restore_selection(&hosts);

    // Bez limitu czasu całego żądania: upload dużego pliku trwa, ile trwa.
    // Zawieszone połączenia wykrywa silnik po braku postępu.
    let http = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(20))
        .pool_idle_timeout(Duration::from_secs(30))
        .build()?;
    let engine = engine::spawn(&rt, http.clone(), settings.parallel, |events| on_ui(move |app| app.apply(events)));
    engine.send(Command::SetSpeedLimit(settings.speed_limit));

    let checks = vec![(Message::Text(""), CheckState::None); hosts.len()];
    let app = Rc::new(App {
        ui: ui.as_weak(),
        rt,
        http,
        engine,
        hosts,
        rows: RefCell::default(),
        queue: Rc::default(),
        next_id: Cell::new(1),
        history: RefCell::new(history),
        history_model: Rc::default(),
        history_filter: RefCell::default(),
        deleting: RefCell::default(),
        host_options: Rc::default(),
        host_cards: Rc::default(),
        checks: RefCell::new(checks),
        settings: RefCell::new(settings),
        settings_path,
        paste_dir,
        clipboard: RefCell::new(None),
        picking: Cell::new(false),
        pasting: Cell::new(false),
        dropped: RefCell::default(),
        batch: RefCell::default(),
        drop_timer: Timer::default(),
        toast_timer: Timer::default(),
        toast_message: RefCell::default(),
        save_timer: Timer::default(),
    });
    APP.with(|slot| *slot.borrow_mut() = Some(app.clone()));
    app.connect(ui);
    if !files.is_empty() {
        app.add_paths(files);
    }
    #[cfg(debug_assertions)]
    dev::install(&app, ui);
    Ok(app)
}

impl App {
    fn language(&self) -> Language {
        self.settings.borrow().language.resolved()
    }

    fn refresh_language(&self, ui: &AppWindow) {
        let choice = self.settings.borrow().language;
        let lang = choice.resolved();
        slint::select_bundled_translation(lang.bundle()).expect("bundled app translation");
        ui.set_language_index(Language::ALL.iter().position(|&item| item == choice).unwrap() as i32);
        let languages: Vec<SharedString> = Language::ALL.iter().map(|item| item.option(lang).into()).collect();
        ui.set_language_options(ModelRc::new(VecModel::from(languages)));
        ui.set_system_language(Language::Auto.resolved().name(lang).into());
        ui.set_secrets_note(lang.tr(secret::storage_note()).into());
        let mut names = vec![SharedString::from(lang.tr("Wszystkie hostingi"))];
        names.extend(self.hosts.iter().map(|host| SharedString::from(host.name())));
        ui.set_history_hosts(ModelRc::new(VecModel::from(names)));
        let speed: Vec<SharedString> =
            SPEED_STEPS.iter().map(|&step| lang.tr(&settings::speed_label(step)).into()).collect();
        ui.set_speed_options(ModelRc::new(VecModel::from(speed)));
        let formats: Vec<SharedString> = LinkFormat::ALL.iter().map(|format| lang.tr(format.label()).into()).collect();
        ui.set_format_options(ModelRc::new(VecModel::from(formats)));
        self.show_link_format();
        self.host_cards.set_vec((0..self.hosts.len()).map(|index| self.host_card(index)).collect::<Vec<_>>());
        self.refresh_host_options();
        self.queue.set_vec(self.rows.borrow().iter().map(|row| row.item(lang)).collect::<Vec<_>>());
        self.refresh_summary();
        let selected = self.history_model.iter().filter(|item| item.selected).map(|item| item.id).collect();
        self.rebuild_history(&selected);
        if let Some(text) = self.toast_message.borrow().as_ref() {
            ui.set_toast_text(text.render(lang).into());
        }
    }

    fn connect(&self, ui: &AppWindow) {
        ui.set_queue(ModelRc::from(self.queue.clone()));
        ui.set_history(ModelRc::from(self.history_model.clone()));
        ui.set_host_options(ModelRc::from(self.host_options.clone()));
        ui.set_host_cards(ModelRc::from(self.host_cards.clone()));
        {
            let settings = self.settings.borrow();
            if let Some(dark) = settings.dark {
                ui.invoke_apply_theme(dark);
            }
            ui.set_speed_index(settings.speed_index() as i32);
            ui.set_auto_copy(settings.auto_copy);
        }
        self.refresh_language(ui);
        self.show_host();

        ui.on_language_changed(|index| {
            with_app(|app| {
                let Some(&choice) = Language::ALL.get(index as usize) else { return };
                let Some(ui) = app.ui() else { return };
                app.settings.borrow_mut().language = choice;
                app.refresh_language(&ui);
                app.save_settings();
            })
        });
        ui.on_pick_files(|| with_app(App::pick_files));
        ui.on_paste(|| with_app(App::paste));
        ui.on_select_host(|index, only| with_app(|app| app.select_host(index as usize, only)));
        ui.on_cancel(|id| with_app(|app| app.engine.send(Command::Cancel(id as JobId))));
        ui.on_retry(|id| with_app(|app| app.retry(id as JobId)));
        ui.on_recheck(|id| with_app(|app| app.engine.send(Command::Recheck(id as JobId))));
        ui.on_remove(|id| with_app(|app| app.remove(id as JobId)));
        ui.on_cancel_all(|| with_app(|app| app.engine.send(Command::CancelAll)));
        ui.on_clear_finished(|| with_app(App::clear_finished));
        ui.on_copy(|id| with_app(|app| app.copy_row(id as JobId)));
        ui.on_copy_all(|| with_app(App::copy_all));
        ui.on_open_url(|url| with_app(|app| app.open_url(url.to_string())));

        ui.on_parallel_changed(|value| with_app(|app| app.set_parallel(value.max(1) as usize)));
        ui.on_speed_changed(|index| with_app(|app| app.set_speed(index as usize)));
        ui.on_format_changed(|index| with_app(|app| app.set_link_format(index as usize)));
        ui.on_auto_copy_changed(|on| {
            with_app(|app| {
                app.settings.borrow_mut().auto_copy = on;
                // Okno pokazuje stan z tej właściwości, więc trzeba ją odesłać.
                if let Some(ui) = app.ui() {
                    ui.set_auto_copy(on);
                }
                app.save_settings();
            })
        });
        ui.on_theme_changed(|dark| {
            with_app(|app| {
                app.settings.borrow_mut().dark = Some(dark);
                app.save_settings();
            })
        });

        ui.on_host_account_changed(|index, on| with_app(|app| app.set_use_account(index as usize, on)));
        ui.on_host_token_changed(|index, token| with_app(|app| app.set_token(index as usize, token.as_str())));
        ui.on_host_check(|index| with_app(|app| app.check_account(index as usize)));
        ui.on_host_text_changed(|index, key, value| {
            with_app(|app| app.set_host_value(index as usize, key.as_str(), value.as_str(), false))
        });
        ui.on_host_choice_changed(|index, key, choice| {
            with_app(|app| app.set_host_choice(index as usize, &key, choice))
        });

        ui.on_history_remove(|id| with_app(|app| app.history_remove(id)));
        ui.on_history_clear(|| with_app(App::history_clear));
        ui.on_history_copy(|id| with_app(|app| app.history_copy(id)));
        ui.on_history_copy_all(|| with_app(|app| app.copy(&history_links(&app.history_model))));
        ui.on_history_delete(|id| with_app(|app| app.history_delete(id)));
        ui.on_history_toggle(|id| with_app(|app| app.history_toggle(id)));
        ui.on_history_select_all(|checked| with_app(|app| app.history_select_all(checked)));
        ui.on_history_filter_changed(|text, index| {
            with_app(|app| {
                let host = (index as usize).checked_sub(1).and_then(|i| app.hosts.get(i)).map(|host| host.name());
                *app.history_filter.borrow_mut() = HistoryFilter { query: text.trim().to_lowercase(), host };
                app.show_history();
            })
        });

        // Slint nie ma jeszcze własnego API do plików upuszczanych z systemu,
        // więc bierzemy te zdarzenia prosto z winit.
        ui.window().on_winit_window_event(|_, event| {
            match event {
                WindowEvent::HoveredFile(_) => with_app(|app| app.set_drag(true)),
                WindowEvent::HoveredFileCancelled => with_app(|app| app.set_drag(false)),
                WindowEvent::DroppedFile(path) => with_app(|app| app.file_dropped(path.clone())),
                _ => {}
            }
            EventResult::Propagate
        });
    }

    /// Wywoływane po zamknięciu okna: dopisuje to, co jeszcze czeka na zapis.
    pub fn shutdown(&self) {
        self.history.borrow().flush(&self.rt);
        if self.save_timer.running() {
            let _ = self.settings.borrow().save(&self.settings_path);
        }
        APP.with(|slot| slot.borrow_mut().take());
    }

    fn ui(&self) -> Option<AppWindow> {
        self.ui.upgrade()
    }

    fn targets(&self) -> Vec<uploads::Target> {
        uploads::targets(&self.hosts, &self.settings.borrow())
    }

    // ───────────────────────── dodawanie plików ─────────────────────────

    fn pick_files(&self) {
        if self.picking.replace(true) {
            return;
        }
        let mut dialog = rfd::FileDialog::new().set_title(self.language().tr("Wybierz pliki do wysłania"));
        if let Some(ui) = self.ui() {
            dialog = dialog.set_parent(&ui.window().window_handle());
        }
        // Okno wyboru blokuje wątek, więc otwieramy je poza wątkiem interfejsu.
        let targets = self.targets();
        self.rt.spawn_blocking(move || {
            let files = dialog.pick_files().map(scan::collect).unwrap_or_default();
            on_ui(move |app| {
                app.picking.set(false);
                app.add_files(files, targets);
            });
        });
    }

    /// Ctrl+V: pliki, ścieżki albo obraz ze schowka.
    fn paste(&self) {
        if self.pasting.replace(true) {
            return;
        }
        let paste_dir = self.paste_dir.clone();
        let targets = self.targets();
        self.rt.spawn_blocking(move || {
            let result = clip::read(&paste_dir).map(scan::collect);
            on_ui(move |app| {
                app.pasting.set(false);
                match result {
                    Ok(files) if files.is_empty() => app.toast("W schowku nie ma plików ani obrazu", false),
                    Ok(files) => app.add_files(files, targets),
                    Err(message) => app.toast(message, false),
                }
            });
        });
    }

    /// Ścieżki z zewnątrz (argumenty programu, druga instancja): przeglądamy je w tle.
    pub fn add_paths(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let targets = self.targets();
        self.rt.spawn_blocking(move || {
            let files = scan::collect(paths);
            on_ui(move |app| app.add_files(files, targets));
        });
    }

    /// Wyciąga okno na wierzch (gdy druga instancja przekazała pliki).
    pub fn bring_to_front(&self) {
        let Some(ui) = self.ui() else { return };
        ui.window().set_minimized(false);
        ui.window().with_winit_window(|window| window.focus_window());
    }

    fn set_drag(&self, active: bool) {
        if let Some(ui) = self.ui() {
            ui.set_drag_active(active);
        }
    }

    fn file_dropped(&self, path: PathBuf) {
        self.set_drag(false);
        self.dropped.borrow_mut().push(path);
        // System zgłasza każdy upuszczony plik osobno; zbieramy je w jedną paczkę.
        self.drop_timer.start(TimerMode::SingleShot, Duration::from_millis(40), || {
            with_app(|app| {
                let paths = std::mem::take(&mut *app.dropped.borrow_mut());
                let targets = app.targets();
                // Foldery mogą mieć tysiące plików — przeglądamy je w tle.
                app.rt.spawn_blocking(move || {
                    let files = scan::collect(paths);
                    on_ui(move |app| {
                        if files.is_empty() {
                            app.toast("W upuszczonych elementach nie ma plików", false);
                        }
                        app.add_files(files, targets);
                    });
                });
            })
        });
    }

    /// Czy na ten hosting brakuje klucza, bez którego nie da się wysyłać.
    fn missing_key(&self, host: &dyn Host) -> bool {
        matches!(host.access(), Access::Required(_)) && self.settings.borrow().config(host).token().is_none()
    }

    fn add_files(&self, files: Vec<FoundFile>, targets: Vec<uploads::Target>) {
        if files.is_empty() {
            return;
        }
        let (rows, jobs) = uploads::plan(&files, &targets, &self.rows.borrow(), self.next_id.get());
        if rows.is_empty() {
            self.toast("Te pliki są już w kolejce na wybrane hostingi.", false);
            return;
        }
        self.next_id.set(self.next_id.get() + rows.len() as JobId);
        let blocked = rows.len() - jobs.len();
        if blocked == 1 {
            if let Some(message) = rows.iter().find_map(|row| match &row.phase {
                Phase::Failed { message } => Some(message),
                _ => None,
            }) {
                self.toast(message.clone(), false);
            }
        } else if blocked > 1 {
            self.toast(
                Message::with("Nie rozpoczęto {} wysyłek. Powody znajdziesz w kolejce.", [blocked.to_string().into()]),
                false,
            );
        }

        let lang = self.language();
        self.queue.extend(rows.iter().map(|row| row.item(lang)));
        self.rows.borrow_mut().extend(rows);
        if !jobs.is_empty() {
            self.engine.send(Command::Enqueue(jobs));
        }
        if let Some(ui) = self.ui() {
            ui.set_page(0);
        }
        self.refresh_summary();
    }

    // ───────────────────────── zdarzenia z silnika ─────────────────────────

    fn apply(&self, events: Vec<Event>) {
        for event in events {
            match event {
                Event::Phase(id, phase) => self.set_phase(id, phase),
                Event::Progress(samples) => {
                    let mut rows = self.rows.borrow_mut();
                    for sample in samples {
                        let Ok(index) = rows.binary_search_by_key(&sample.id, |row| row.id) else { continue };
                        let row = &mut rows[index];
                        if matches!(row.phase, Phase::Uploading { .. }) {
                            row.sent = sample.sent;
                            row.read_back = sample.read_back;
                            row.speed = sample.speed;
                            row.eta = sample.eta;
                            self.queue.set_row_data(index, row.item(self.language()));
                        }
                    }
                }
            }
        }
        self.refresh_summary();
        self.finish_batch();
    }

    fn set_phase(&self, id: JobId, phase: Phase) {
        let mut rows = self.rows.borrow_mut();
        let Ok(index) = rows.binary_search_by_key(&id, |row| row.id) else { return };
        let row = &mut rows[index];

        row.sent = 0;
        row.read_back = 0;
        row.speed = 0.0;
        row.eta = None;
        match (&phase, row.history_id) {
            (Phase::Uploading { total, .. }, _) => debug_assert_eq!(*total, row.version.size),
            (Phase::Done(uploaded), Some(entry_id)) => {
                row.sent = row.version.size;
                let result = uploaded.verification;
                let changed = self.history.borrow_mut().set_verification(entry_id, result);
                if changed {
                    self.update_history_row(entry_id, |item| {
                        item.verification = self.language().tr(result.label()).into();
                        item.unverified = !result.confirmed();
                        item.mismatch = result == Verification::Mismatch;
                    });
                    self.refresh_history_summary();
                }
            }
            (Phase::Done(uploaded), None) => {
                row.sent = row.version.size;
                let mut history = self.history.borrow_mut();
                let entry = history.push(row.name.clone(), row.version.size, uploaded, row.host.name());
                row.history_id = Some(entry.id);
                if self.history_filter.borrow().matches(entry) {
                    self.history_model.insert(0, self.history_item(entry));
                }
                drop(history);
                self.refresh_history_summary();
                if uploaded.verification.confirmed() {
                    self.batch.borrow_mut().push(id);
                }
            }
            _ => {}
        }
        row.phase = phase;
        self.queue.set_row_data(index, row.item(self.language()));
    }

    /// Automatyczne kopiowanie pomija linki, dla których serwer nie potwierdził nawet rozmiaru.
    fn finish_batch(&self) {
        if self.rows.borrow().iter().any(Row::is_pending) {
            return;
        }
        let batch = std::mem::take(&mut *self.batch.borrow_mut());
        if batch.is_empty() || !self.settings.borrow().auto_copy {
            return;
        }
        let rows = self.rows.borrow();
        let links: Vec<(String, String)> = batch
            .iter()
            .filter_map(|id| rows.binary_search_by_key(id, |row| row.id).ok())
            .filter_map(|index| Some((rows[index].name.clone(), rows[index].link()?.to_owned())))
            .collect();
        drop(rows);
        self.copy(&links);
    }

    // ───────────────────────── akcje na kolejce ─────────────────────────

    fn retry(&self, id: JobId) {
        let mut rows = self.rows.borrow_mut();
        let Ok(index) = rows.binary_search_by_key(&id, |row| row.id) else { return };
        let host = rows[index].host.clone();
        if rows
            .iter()
            .any(|other| other.is_pending() && other.host.name() == host.name() && other.path == rows[index].path)
        {
            self.toast(Message::with("Ten plik jest już w kolejce na {}", [host.name().into()]), false);
            return;
        }
        if self.missing_key(&*host) {
            drop(rows);
            self.toast(Message::with("Najpierw dodaj klucz konta {} w Ustawieniach", [host.name().into()]), false);
            if let Some(ui) = self.ui()
                && let Some(index) = self.hosts.iter().position(|other| other.name() == host.name())
            {
                ui.invoke_edit_host(index as i32);
            }
            return;
        }
        let config = Arc::new(self.settings.borrow().config(&*host));
        let row = &mut rows[index];
        if row.in_engine {
            row.phase = Phase::Queued;
            self.queue.set_row_data(index, row.item(self.language()));
            self.engine.send(Command::Retry(id, config));
        } else if row.needs_key {
            // Plik nie trafił wcześniej do silnika, bo brakowało klucza — teraz dopiero go dodajemy.
            row.needs_key = false;
            row.in_engine = true;
            row.phase = Phase::Queued;
            self.queue.set_row_data(index, row.item(self.language()));
            let job =
                NewJob { id, path: row.path.clone(), file_name: row.name.clone(), version: row.version, host, config };
            self.engine.send(Command::Enqueue(vec![job]));
        }
        drop(rows);
        self.refresh_summary();
    }

    fn remove(&self, id: JobId) {
        let mut rows = self.rows.borrow_mut();
        let Ok(index) = rows.binary_search_by_key(&id, |row| row.id) else { return };
        rows.remove(index);
        drop(rows);
        self.queue.remove(index);
        self.engine.send(Command::Forget(vec![id]));
        self.refresh_summary();
    }

    fn clear_finished(&self) {
        let mut rows = self.rows.borrow_mut();
        let finished: Vec<JobId> = rows.iter().filter(|row| !row.is_pending()).map(|row| row.id).collect();
        rows.retain(Row::is_pending);
        let lang = self.language();
        self.queue.set_vec(rows.iter().map(|row| row.item(lang)).collect::<Vec<_>>());
        drop(rows);
        self.engine.send(Command::Forget(finished));
        self.refresh_summary();
    }

    fn copy_row(&self, id: JobId) {
        let rows = self.rows.borrow();
        let Ok(index) = rows.binary_search_by_key(&id, |row| row.id) else { return };
        let Some(link) = rows[index].link() else { return };
        let item = vec![(rows[index].name.clone(), link.to_owned())];
        drop(rows);
        self.copy(&item);
    }

    fn copy_all(&self) {
        let rows = self.rows.borrow();
        let links: Vec<(String, String)> = rows
            .iter()
            .filter(|row| !row.mismatch())
            .filter_map(|row| Some((row.name.clone(), row.link()?.to_owned())))
            .collect();
        drop(rows);
        self.copy(&links);
    }

    /// Kopiuje linki (nazwa, adres) w formacie wybranym w ustawieniach.
    fn copy(&self, links: &[(String, String)]) {
        if links.is_empty() {
            return;
        }
        let format = self.settings.borrow().link_format;
        let text = links.iter().map(|(name, url)| format.render(name, url)).collect::<Vec<_>>().join("\n");

        let mut clipboard = self.clipboard.borrow_mut();
        if clipboard.is_none() {
            *clipboard = arboard::Clipboard::new().ok();
        }
        let copied = clipboard.as_mut().is_some_and(|clipboard| clipboard.set_text(text).is_ok());
        drop(clipboard);

        if !copied {
            self.toast("Nie udało się skopiować do schowka", false);
        } else if links.len() == 1 {
            self.toast("Skopiowano link", true);
        } else {
            let noun = format::plural(links.len(), "link", "linki", "linków");
            self.toast(Message::with("Skopiowano {} {}", [links.len().to_string().into(), noun.into()]), true);
        }
    }

    fn open_url(&self, url: String) {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        // Uruchomienie przeglądarki potrafi chwilę trwać — nie na wątku interfejsu.
        self.rt.spawn_blocking(move || {
            if open::that_detached(&url).is_err() {
                on_ui(|app| app.toast("Nie udało się otworzyć przeglądarki", false));
            }
        });
    }

    fn toast(&self, text: impl Into<Message>, ok: bool) {
        let Some(ui) = self.ui() else { return };
        let text = text.into();
        ui.set_toast_text(text.render(self.language()).into());
        *self.toast_message.borrow_mut() = Some(text);
        ui.set_toast_ok(ok);
        ui.set_toast_visible(true);
        let duration = Duration::from_millis(if ok { 1900 } else { 3200 });
        self.toast_timer.start(TimerMode::SingleShot, duration, || {
            with_app(|app| {
                if let Some(ui) = app.ui() {
                    ui.set_toast_visible(false);
                    app.toast_message.borrow_mut().take();
                }
            })
        });
    }

    fn refresh_summary(&self) {
        let Some(ui) = self.ui() else { return };
        let rows = self.rows.borrow();

        let (mut done, mut failed, mut skipped, mut pending) = (0usize, 0usize, 0usize, 0usize);
        let (mut bytes_total, mut bytes_sent, mut speed) = (0u64, 0u64, 0f64);
        for row in rows.iter() {
            if row.history_id.is_some() && row.is_pending() {
                pending += 1;
                bytes_total += row.version.size;
                bytes_sent += row.version.size;
                continue;
            }
            match &row.phase {
                Phase::Queued | Phase::Waiting { .. } => {
                    pending += 1;
                    bytes_total += row.version.size;
                }
                Phase::Uploading { .. } => {
                    pending += 1;
                    bytes_total += row.version.size;
                    bytes_sent += row.sent.min(row.version.size);
                    speed += row.speed;
                }
                Phase::Done(_) if row.mismatch() => failed += 1,
                Phase::Done(_) => {
                    done += 1;
                    bytes_total += row.version.size;
                    bytes_sent += row.version.size;
                }
                Phase::Failed { .. } if row.is_skipped() => skipped += 1,
                Phase::Failed { .. } | Phase::Uncertain { .. } => failed += 1,
                Phase::Cancelled => {}
            }
        }

        let remaining = bytes_total - bytes_sent;
        let active = pending > 0 && speed > 1.0;
        let lang = self.language();
        ui.set_transfer_speed(if active { lang.speed(speed).into() } else { SharedString::default() });
        ui.set_time_left(if active && remaining > 0 {
            format::duration((remaining as f64 / speed).ceil() as u64).into()
        } else {
            SharedString::default()
        });
        let limit = self.settings.borrow().speed_limit;
        ui.set_transfer_limit(if pending > 0 && limit > 0 { lang.speed(limit as f64).into() } else { "".into() });
        ui.set_failed_count(failed as i32);
        ui.set_skipped_count(skipped as i32);
        ui.set_cancelled_count((rows.len() - done - pending - failed - skipped) as i32);
        ui.set_total_progress(if bytes_total > 0 { bytes_sent as f32 / bytes_total as f32 } else { 0.0 });
        ui.set_pending_count(pending as i32);
        ui.set_finished_count((rows.len() - pending) as i32);
        ui.set_link_count(done as i32);
    }

    // ───────────────────────── hosting i ustawienia ─────────────────────────

    fn set_parallel(&self, value: usize) {
        let value = value.clamp(1, uploads::max_parallel(&self.hosts, &self.settings.borrow()));
        self.settings.borrow_mut().parallel = value;
        self.engine.send(Command::SetParallel(value));
        if let Some(ui) = self.ui() {
            ui.set_parallel(value as i32);
        }
        self.save_settings();
    }

    fn set_speed(&self, index: usize) {
        let step = SPEED_STEPS.get(index).copied().unwrap_or(0);
        let rate = settings::speed_bytes(step);
        self.settings.borrow_mut().speed_limit = rate;
        self.engine.send(Command::SetSpeedLimit(rate));
        if let Some(ui) = self.ui() {
            ui.set_speed_index(index as i32);
        }
        self.refresh_summary();
        self.save_settings();
    }

    fn set_link_format(&self, index: usize) {
        self.settings.borrow_mut().link_format = LinkFormat::ALL.get(index).copied().unwrap_or_default();
        self.show_link_format();
        self.save_settings();
    }

    fn show_link_format(&self) {
        let Some(ui) = self.ui() else { return };
        let format = self.settings.borrow().link_format;
        let index = LinkFormat::ALL.iter().position(|&other| other == format).unwrap_or(0);
        ui.set_format_index(index as i32);
        ui.set_format_example(format.render(self.language().tr("zdjecie.png"), "https://example.com/abc123").into());
    }

    fn select_host(&self, index: usize, only: bool) {
        let Some(host) = self.hosts.get(index) else { return };
        if !self.settings.borrow_mut().select_host(host.name(), only) {
            self.toast("Zaznacz inny hosting, zanim odznaczysz ostatni.", false);
            return;
        }
        self.show_host();
        self.save_settings();
        if self.settings.borrow().selected(host.name()) && self.missing_key(&**host) {
            self.toast(Message::with("{} wymaga klucza konta. Dodaj go w Ustawieniach.", [host.name().into()]), false);
        }
    }

    /// Krótki opis trybu hostingu: do nagłówka i listy wyboru.
    fn host_hint(&self, host: &dyn Host) -> (String, bool) {
        let lang = self.language();
        if self.missing_key(host) {
            return (lang.tr("dodaj klucz konta w Ustawieniach").to_owned(), true);
        }
        let settings = self.settings.borrow();
        let mut hint = lang.tr(if settings.uses_account(host) { "z kontem" } else { "anonimowo" }).to_owned();
        if let Some(max) = host.limits().max_file_size {
            hint.push_str(" · ");
            hint.push_str(&lang.format("do {} na plik", &[&lang.bytes(max)]));
        }
        (hint, false)
    }

    /// Odświeża nagłówek, listę hostingów i limit równoległości po zmianie hostingu lub konta.
    fn show_host(&self) {
        let Some(ui) = self.ui() else { return };
        self.refresh_host_options();
        // Po zmianie wyboru otwórz ustawienia serwisu wymagającego klucza.
        // Samo wpisywanie klucza nie może zmienić rozwiniętego wiersza.
        if let Some((index, _)) = self
            .host_options
            .iter()
            .enumerate()
            .filter(|(_, option)| option.selected)
            .min_by_key(|(_, option)| !option.warning)
        {
            ui.set_host_index(index as i32);
        }
        let settings = self.settings.borrow();
        let maximum = uploads::max_parallel(&self.hosts, &settings);
        let parallel = settings.parallel.clamp(1, maximum);
        ui.set_max_parallel(maximum as i32);
        self.engine.send(Command::SetParallel(parallel));
        ui.set_parallel(parallel as i32);
    }

    fn refresh_host_options(&self) {
        let Some(ui) = self.ui() else { return };
        let settings = self.settings.borrow();
        let options: Vec<HostOption> = self
            .hosts
            .iter()
            .map(|host| {
                let (info, warning) = self.host_hint(&**host);
                HostOption {
                    name: host.name().into(),
                    info: info.into(),
                    selected: settings.selected(host.name()),
                    warning,
                }
            })
            .collect();
        let selected: Vec<_> = options.iter().filter(|option| option.selected).collect();
        let count = selected.len();
        ui.set_host_count(count as i32);
        ui.set_host_warning(selected.iter().any(|option| option.warning));
        if let [first] = selected.as_slice() {
            ui.set_host_name(first.name.clone());
            ui.set_host_hint(first.info.clone());
        } else {
            let lang = self.language();
            let noun = lang.tr(format::plural(count, "hosting", "hostingi", "hostingów"));
            let names: Vec<_> = selected
                .iter()
                .map(|option| {
                    if option.warning {
                        lang.format("{} (brak klucza)", &[&option.name])
                    } else {
                        option.name.to_string()
                    }
                })
                .collect();
            ui.set_host_name(format!("{count} {noun}").into());
            ui.set_host_hint(names.join(", ").into());
        }
        // Nie przebudowujemy otwartego menu, żeby zaznaczanie nie gubiło fokusu.
        if self.host_options.row_count() != options.len() {
            self.host_options.set_vec(options);
        } else {
            for (index, option) in options.into_iter().enumerate() {
                if self.host_options.row_data(index).as_ref() != Some(&option) {
                    self.host_options.set_row_data(index, option);
                }
            }
        }
    }

    fn host_card(&self, index: usize) -> HostCard {
        let lang = self.language();
        let host = &self.hosts[index];
        let settings = self.settings.borrow();
        let saved = settings.host(host.name());
        let access = host.access();
        let account = access.account();
        let (status, state) = self.checks.borrow()[index].clone();
        let with_account = settings.uses_account(&**host);

        // Pola „tylko z kontem” pokazujemy, gdy konto jest włączone; karta odświeża się po przełączeniu.
        let fields: Vec<HostField> = host
            .fields()
            .iter()
            .filter(|field| with_account || !field.account_only)
            .map(|field| {
                let value = saved.values.get(field.key).cloned().unwrap_or_default();
                let (choice, choices, placeholder, selected) = match field.kind {
                    FieldKind::Text { placeholder } => (false, Vec::new(), placeholder, 0),
                    FieldKind::Choice(options) => {
                        let selected = options.iter().position(|(option, _)| *option == value).unwrap_or(0);
                        let labels = options.iter().map(|(_, label)| SharedString::from(lang.tr(label))).collect();
                        (true, labels, "", selected)
                    }
                };
                HostField {
                    key: field.key.into(),
                    label: lang.tr(field.label).into(),
                    hint: lang.tr(field.hint).into(),
                    placeholder: lang.tr(placeholder).into(),
                    choice,
                    choices: ModelRc::new(VecModel::from(choices)),
                    index: selected as i32,
                    value: value.into(),
                    account_only: field.account_only,
                }
            })
            .collect();

        let blocked = host.blocked_types();
        let blocked = match (blocked.extensions.is_empty(), blocked.complete) {
            (true, _) => String::new(),
            (false, true) => lang.format("Nie przyjmuje plików {}.", &[&blocked.list()]),
            (false, false) => lang.format("Nie przyjmuje między innymi plików {}.", &[&blocked.list()]),
        };

        HostCard {
            name: host.name().into(),
            about: lang.tr(host.about()).into(),
            blocked: blocked.into(),
            access: match access {
                Access::Anonymous => 0,
                Access::Optional(_) => 1,
                Access::Required(_) => 2,
            },
            use_account: with_account,
            token: saved.token.into(),
            token_label: account.map_or("", |account| lang.tr(account.token_label)).into(),
            token_placeholder: account
                .map_or(String::new(), |account| placeholder(lang, lang.tr(account.token_label)))
                .into(),
            token_url: account.map_or("", |account| account.token_url).into(),
            can_check: host.can_check(),
            status: status.render(lang).into(),
            status_kind: state as i32,
            fields: ModelRc::new(VecModel::from(fields)),
        }
    }

    fn refresh_card(&self, index: usize) {
        if index < self.hosts.len() {
            self.host_cards.set_row_data(index, self.host_card(index));
        }
    }

    fn set_check(&self, index: usize, text: impl Into<Message>, state: CheckState) {
        if let Some(check) = self.checks.borrow_mut().get_mut(index) {
            *check = (text.into(), state);
        }
        self.refresh_card(index);
    }

    fn set_use_account(&self, index: usize, on: bool) {
        let Some(host) = self.hosts.get(index) else { return };
        self.settings.borrow_mut().host_mut(host.name()).use_account = on;
        self.refresh_card(index);
        self.refresh_host_options();
        self.save_settings();
    }

    fn set_token(&self, index: usize, token: &str) {
        let Some(host) = self.hosts.get(index) else { return };
        self.settings.borrow_mut().host_mut(host.name()).token = token.trim().to_owned();
        // Wynik poprzedniego sprawdzenia dotyczył innego klucza.
        if self.checks.borrow().get(index).is_some_and(|(_, state)| *state != CheckState::None) {
            self.set_check(index, "", CheckState::None);
        }
        self.refresh_host_options();
        self.save_settings();
    }

    fn set_host_value(&self, index: usize, key: &str, value: &str, refresh: bool) {
        let Some(host) = self.hosts.get(index) else { return };
        if !host.fields().iter().any(|field| field.key == key) {
            return;
        }
        self.settings.borrow_mut().host_mut(host.name()).values.insert(key.to_owned(), value.to_owned());
        // Pole tekstowe nie jest odświeżane w trakcie pisania, żeby nie zgubić kursora.
        if refresh {
            self.refresh_card(index);
        }
        self.save_settings();
    }

    fn set_host_choice(&self, index: usize, key: &str, choice: i32) {
        let Some(host) = self.hosts.get(index) else { return };
        let options = host.fields().iter().find(|field| field.key == key).and_then(|field| match field.kind {
            FieldKind::Choice(options) => Some(options),
            FieldKind::Text { .. } => None,
        });
        let Some((value, _)) = options.and_then(|options| options.get(choice.max(0) as usize)) else { return };
        self.set_host_value(index, key, value, true);
    }

    fn check_account(&self, index: usize) {
        let Some(host) = self.hosts.get(index).cloned() else { return };
        let saved = self.settings.borrow().host(host.name());
        if saved.token.trim().is_empty() {
            self.set_check(index, "Najpierw wpisz klucz", CheckState::Failed);
            return;
        }
        self.set_check(index, "Sprawdzam…", CheckState::Checking);
        let config = Config { token: Some(saved.token), values: saved.values };
        let http = self.http.clone();
        self.rt.spawn(async move {
            let result = host.check(&http, &config).await;
            on_ui(move |app| match result {
                Ok(text) => app.set_check(index, Message::with("Działa: {}", [text]), CheckState::Ok),
                Err(error) => app.set_check(index, error.message, CheckState::Failed),
            });
        });
    }

    /// Zapis z krótkim opóźnieniem: seria kliknięć kończy się jednym zapisem na dysk.
    fn save_settings(&self) {
        self.save_timer.start(TimerMode::SingleShot, Duration::from_millis(400), || {
            with_app(|app| {
                let settings = app.settings.borrow().clone();
                let path = app.settings_path.clone();
                app.rt.spawn_blocking(move || {
                    if let Err(error) = settings.save(&path) {
                        eprintln!("Nie udało się zapisać ustawień: {error}");
                    }
                });
            })
        });
    }

    // ───────────────────────── historia ─────────────────────────

    fn history_item(&self, entry: &Entry) -> HistoryItem {
        let lang = self.language();
        let can_delete = entry.receipt.is_some() && self.hosts.iter().any(|host| host.name() == entry.host);
        HistoryItem {
            id: entry.id,
            selected: false,
            name: entry.name.as_str().into(),
            size: lang.bytes(entry.size).into(),
            host: entry.host.as_str().into(),
            when: lang.when(entry.time).into(),
            url: entry.url.as_str().into(),
            verification: lang.tr(entry.verification.map_or("", Verification::label)).into(),
            unverified: entry.verification.is_some_and(|result| !result.confirmed()),
            mismatch: entry.verification == Some(Verification::Mismatch),
            can_delete,
            deleting: self.deleting.borrow().contains(&entry.id),
        }
    }

    fn show_history(&self) {
        // Zmiana filtra czyści zaznaczenie: nie kopiujemy ukrytych pozycji.
        self.rebuild_history(&HashSet::new());
    }

    fn rebuild_history(&self, selected: &HashSet<i32>) {
        let history = self.history.borrow();
        let filter = self.history_filter.borrow();
        let items: Vec<HistoryItem> = history
            .entries()
            .iter()
            .rev()
            .filter(|entry| filter.matches(entry))
            .map(|entry| HistoryItem { selected: selected.contains(&entry.id), ..self.history_item(entry) })
            .collect();
        drop(filter);
        drop(history);
        self.history_model.set_vec(items);
        self.refresh_history_summary();
    }

    fn update_history_row(&self, id: i32, update: impl FnOnce(&mut HistoryItem)) {
        if let Some((index, mut item)) = self.history_model.iter().enumerate().find(|(_, item)| item.id == id) {
            update(&mut item);
            self.history_model.set_row_data(index, item);
        }
    }

    fn history_toggle(&self, id: i32) {
        self.update_history_row(id, |item| item.selected = !item.selected);
        self.refresh_selected_count();
    }

    fn history_select_all(&self, selected: bool) {
        for (index, mut item) in self.history_model.iter().enumerate() {
            if item.selected != selected {
                item.selected = selected;
                self.history_model.set_row_data(index, item);
            }
        }
        self.refresh_selected_count();
    }

    fn refresh_selected_count(&self) {
        if let Some(ui) = self.ui() {
            ui.set_selected_count(self.history_model.iter().filter(|item| item.selected).count() as i32);
            ui.set_copyable_history_count(copyable_history(&self.history_model).count() as i32);
        }
    }

    fn refresh_history_summary(&self) {
        let Some(ui) = self.ui() else { return };
        let history = self.history.borrow();
        let count = history.entries().len();
        let filter = self.history_filter.borrow();
        let bytes: u64 = history.entries().iter().filter(|entry| filter.matches(entry)).map(|entry| entry.size).sum();
        let shown = self.history_model.row_count();
        self.refresh_selected_count();
        let lang = self.language();
        let summary = if shown != count {
            lang.format("{} z {}", &[&shown, &count])
        } else {
            format!("{count} {}", lang.tr(format::plural(count, "plik", "pliki", "plików")))
        };
        ui.set_history_summary(format!("{summary} · {}", lang.bytes(bytes)).into());
        ui.set_history_count(count as i32);
    }

    fn history_remove(&self, id: i32) {
        self.history.borrow_mut().remove(id);
        if let Some(index) = self.history_model.iter().position(|item| item.id == id) {
            self.history_model.remove(index);
        }
        self.refresh_history_summary();
    }

    fn history_clear(&self) {
        self.history.borrow_mut().clear();
        self.show_history();
    }

    fn history_copy(&self, id: i32) {
        let history = self.history.borrow();
        let Some(entry) = history.get(id) else { return };
        let link = vec![(entry.name.clone(), entry.url.clone())];
        drop(history);
        self.copy(&link);
    }

    /// Usuwa plik z serwera hostingu, a po sukcesie także wpis z historii.
    fn history_delete(&self, id: i32) {
        #[cfg(debug_assertions)]
        if std::env::var("FSUPLOADER_DEMO").as_deref() == Ok("history") {
            self.history_remove(id);
            self.toast("Usunięto przykładowy wpis", true);
            return;
        }
        let Some(entry) = self.history.borrow().get(id).cloned() else { return };
        let Some(receipt) = entry.receipt else { return };
        let Some(host) = self.hosts.iter().find(|host| host.name() == entry.host).cloned() else { return };
        if !self.deleting.borrow_mut().insert(id) {
            return;
        }
        self.update_history_row(id, |item| item.deleting = true);

        // Do usuwania bierzemy zapisany klucz niezależnie od tego, czy teraz wysyłamy z kontem.
        let saved = self.settings.borrow().host(host.name());
        let token = Some(saved.token).filter(|token| !token.trim().is_empty());
        let config = Config { token, values: saved.values };
        let http = self.http.clone();
        self.rt.spawn(async move {
            let result = host.delete(&http, &config, &receipt).await;
            let name = host.name();
            on_ui(move |app| {
                app.deleting.borrow_mut().remove(&id);
                match result {
                    Ok(()) => {
                        app.history_remove(id);
                        app.toast(Message::with("Usunięto plik z {}", [name.into()]), true);
                    }
                    Err(error) => {
                        app.update_history_row(id, |item| item.deleting = false);
                        app.toast(error.message, false);
                    }
                }
            });
        });
    }
}

/// „Klucz API” → „Wklej klucz API”; skróty na początku („ID konta”) zostają wielkimi literami.
fn placeholder(lang: Language, label: &str) -> String {
    let mut chars = label.chars();
    let first: String = match (chars.next(), chars.next()) {
        (Some(first), Some(second)) if second.is_lowercase() => first.to_lowercase().collect(),
        (Some(first), _) => first.to_string(),
        (None, _) => return String::new(),
    };
    let key = format!("{first}{}", &label[label.chars().next().map_or(0, char::len_utf8)..]);
    lang.format("Wklej {}", &[&key])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_search_requires_both_host_and_query() {
        let entry = Entry {
            name: "WAKACJE.zip".into(),
            host: "Gofile".into(),
            url: "https://gofile.io/d/ABC".into(),
            verification: None,
            id: 0,
            size: 1,
            time: 0,
            receipt: None,
        };
        let mut filter = HistoryFilter { host: Some("Gofile"), query: "wakacje".into() };
        assert!(filter.matches(&entry));
        filter.host = Some("Catbox");
        assert!(!filter.matches(&entry));
        filter.host = None;
        filter.query = "/abc".into();
        assert!(filter.matches(&entry));
        filter.query = ".pdf".into();
        assert!(!filter.matches(&entry));
    }

    #[test]
    fn bulk_copy_excludes_mismatches_even_after_select_all() {
        let bad = HistoryItem { selected: true, mismatch: true, url: "bad".into(), ..Default::default() };
        let good = HistoryItem { selected: true, url: "good".into(), ..Default::default() };
        let items = VecModel::from(vec![bad.clone(), good.clone()]);
        assert_eq!(history_links(&items), [(String::new(), "good".into())]);
        items.set_vec(vec![bad, HistoryItem { selected: false, ..good }]);
        assert!(history_links(&items).is_empty());
    }

    #[test]
    fn copying_history_respects_selection_and_list_order() {
        let row = |name: &str, selected| HistoryItem {
            name: name.into(),
            url: format!("https://example.test/{name}").into(),
            selected,
            ..Default::default()
        };
        let items = VecModel::from(vec![row("z", true), row("b", false), row("a", true)]);
        assert_eq!(
            history_links(&items),
            [("z".into(), "https://example.test/z".into()), ("a".into(), "https://example.test/a".into())]
        );
        items.set_vec(vec![row("b", false), row("a", false), HistoryItem { mismatch: true, ..row("x", false) }]);
        assert_eq!(history_links(&items).len(), 2);
    }
}
