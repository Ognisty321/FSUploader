//! Pomoc przy pracy nad wyglądem — tylko w buildzie debug, nie trafia do wydania.
//!
//! `FSUPLOADER_DEMO=queue|finished|history|settings|menu|…`  wypełnia okno przykładowymi danymi
//!                                  (nic nie wysyła i nie zapisuje),
//! `FSUPLOADER_THEME=dark|light`    wymusza motyw,
//! `FSUPLOADER_SIZE=940x1600`       ustawia rozmiar okna (np. żeby zrzut objął całe ustawienia),
//! `FSUPLOADER_SNAPSHOT=plik.bmp`   zapisuje zrzut okna po chwili i kończy program,
//! `FSUPLOADER_INPUT=900:key:Tab;1200:click:860,26`
//!                                  udaje klawisze i kliknięcia po podanym czasie (ms), żeby dało się
//!                                  sprawdzić fokus i działanie kontrolek bez ruszania myszy użytkownika.
//!                                  Klawisze: Tab, BackTab, Return, Space, Escape, Left, Right, Up, Down,
//!                                  albo dowolny tekst; `click:x,y` i `move:x,y` w pikselach logicznych.
//! `FSUPLOADER_PROFILE=katalog`     (czytane w `app::start`) trzyma ustawienia i historię w piaskownicy.

use std::{env, time::Duration};

use slint::{
    ComponentHandle, SharedString, Timer,
    platform::{Key, PointerEventButton, WindowEvent},
};

use super::{App, Row};
use crate::{AppWindow, engine::Phase, history::Entry, hosts::Uploaded, integrity::Verification};

pub fn install(app: &App, ui: &AppWindow) {
    match env::var("FSUPLOADER_THEME").as_deref() {
        Ok("dark") => ui.invoke_apply_theme(true),
        Ok("light") => ui.invoke_apply_theme(false),
        _ => {}
    }

    if let Ok(size) = env::var("FSUPLOADER_SIZE")
        && let Some((width, height)) = size.split_once('x')
        && let (Ok(width), Ok(height)) = (width.parse::<f32>(), height.parse::<f32>())
    {
        ui.window().set_size(slint::LogicalSize::new(width, height));
    }

    match env::var("FSUPLOADER_DEMO").as_deref() {
        Ok("queue") => demo_queue(app, false),
        // Kolejka, w której nic się już nie wysyła: nagłówki prędkości i czasu mają zniknąć.
        Ok("finished") => demo_queue(app, true),
        Ok("settings") => ui.set_page(2),
        Ok("accounts") => {
            // Tylko w pamięci: tryb pokazowy niczego nie zapisuje.
            {
                let mut settings = app.settings.borrow_mut();
                settings.host_mut("Gofile").use_account = true;
                settings.host_mut("Gofile").token = "demo-token-1234567890".into();
                settings.host_mut("Pixeldrain").token = "zly-klucz".into();
                settings.host_mut("Catbox").use_account = true;
                settings.host_mut("Catbox").token = "demo-userhash-1234567890".into();
            }
            for (index, host) in app.hosts.iter().enumerate() {
                match host.name() {
                    "Gofile" => app.set_check(
                        index,
                        super::Message::with("Działa: {}", ["jan@example.com · Premium".into()]),
                        super::CheckState::Ok,
                    ),
                    "Pixeldrain" => app.set_check(index, "Pixeldrain odrzucił klucz API", super::CheckState::Failed),
                    _ => app.refresh_card(index),
                }
            }
            app.show_host();
            ui.set_page(2);
        }
        Ok("menu") => {
            demo_queue(app, false);
            let weak = ui.as_weak();
            Timer::single_shot(Duration::from_millis(300), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.invoke_open_host_menu();
                }
            });
        }
        Ok("history") => {
            demo_history(app);
            ui.set_page(1);
        }
        Ok("drag") => {
            demo_queue(app, false);
            ui.set_drag_active(true);
        }
        Ok("toast") => {
            demo_queue(app, false);
            app.toast("Skopiowano 3 linki", true);
        }
        // Po chwili, gdy okno już istnieje — tak jak przy prawdziwym kliknięciu.
        Ok("pick") => Timer::single_shot(Duration::from_millis(600), || super::with_app(App::pick_files)),
        Ok("upload") => {
            // Prawdziwy upload ścieżek z FSUPLOADER_FILES (rozdzielonych średnikiem) na hosting
            // wskazany wprost w FSUPLOADER_HOST — nigdy na domyślny, żeby nic nie poszło w świat przypadkiem.
            let wanted = env::var("FSUPLOADER_HOST").unwrap_or_default();
            let Some(index) = app.hosts.iter().position(|host| host.name() == wanted) else {
                eprintln!("FSUPLOADER_DEMO=upload wymaga FSUPLOADER_HOST z nazwą hostingu");
                return;
            };
            app.settings.borrow_mut().select_host(app.hosts[index].name(), true);
            app.show_host();
            let paths = env::var("FSUPLOADER_FILES").unwrap_or_default().split(';').map(Into::into).collect();
            app.add_files(crate::scan::collect(paths), app.targets());
        }
        Ok("toggle") => {
            demo_queue(app, false);
            let weak = ui.as_weak();
            Timer::single_shot(Duration::from_millis(500), move || {
                if let Some(ui) = weak.upgrade() {
                    let dark = ui.global::<crate::Theme>().get_dark();
                    ui.invoke_apply_theme(!dark);
                }
            });
        }
        _ => {}
    }

    if let Ok(script) = env::var("FSUPLOADER_INPUT") {
        for step in script.split(';') {
            let mut parts = step.trim().splitn(3, ':');
            let (Some(delay), Some(kind), Some(arg)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let Ok(delay) = delay.parse::<u64>() else { continue };
            let (kind, arg) = (kind.to_owned(), arg.to_owned());
            let weak = ui.as_weak();
            Timer::single_shot(Duration::from_millis(delay), move || {
                if let Some(ui) = weak.upgrade() {
                    input(&ui, &kind, &arg);
                }
            });
        }
    }

    // FSUPLOADER_SNAPSHOT_MS może zawierać kilka czasów po przecinku: powstaje seria zrzutów.
    if let Ok(path) = env::var("FSUPLOADER_SNAPSHOT") {
        let delays: Vec<u64> = env::var("FSUPLOADER_SNAPSHOT_MS")
            .unwrap_or_else(|_| "900".into())
            .split(',')
            .filter_map(|ms| ms.trim().parse().ok())
            .collect();
        let last = delays.len().saturating_sub(1);
        for (index, delay) in delays.into_iter().enumerate() {
            let weak = ui.as_weak();
            let path = if last == 0 { path.clone() } else { path.replace(".bmp", &format!("-{}.bmp", index + 1)) };
            Timer::single_shot(Duration::from_millis(delay), move || {
                if let Some(ui) = weak.upgrade() {
                    match ui.window().take_snapshot() {
                        Ok(pixels) => {
                            let _ = std::fs::write(&path, bmp(pixels.width(), pixels.height(), pixels.as_bytes()));
                        }
                        Err(error) => eprintln!("zrzut: {error}"),
                    }
                }
                if index == last {
                    let _ = slint::quit_event_loop();
                }
            });
        }
    }
}

/// Jeden krok `FSUPLOADER_INPUT`: klawisz albo ruch/kliknięcie myszy wysłane prosto do okna.
fn input(ui: &AppWindow, kind: &str, arg: &str) {
    let window = ui.window();
    let point = || {
        let (x, y) = arg.split_once(',')?;
        Some(slint::LogicalPosition::new(x.trim().parse().ok()?, y.trim().parse().ok()?))
    };
    match kind {
        "key" => {
            let text: SharedString = match arg {
                "Tab" => Key::Tab.into(),
                "BackTab" => Key::Backtab.into(),
                "Return" => Key::Return.into(),
                "Space" => " ".into(),
                "Escape" => Key::Escape.into(),
                "Left" => Key::LeftArrow.into(),
                "Right" => Key::RightArrow.into(),
                "Up" => Key::UpArrow.into(),
                "Down" => Key::DownArrow.into(),
                other => other.into(),
            };
            window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            window.dispatch_event(WindowEvent::KeyReleased { text });
        }
        "move" => {
            if let Some(position) = point() {
                window.dispatch_event(WindowEvent::PointerMoved { position });
            }
        }
        "click" => {
            if let Some(position) = point() {
                window.dispatch_event(WindowEvent::PointerMoved { position });
                window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
                window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
            }
        }
        _ => eprintln!("FSUPLOADER_INPUT: nieznany krok „{kind}”"),
    }
}

fn demo_queue(app: &App, finished_only: bool) {
    const MB: u64 = 1024 * 1024;
    // nazwa, rozmiar, wysłano, prędkość, ETA, faza
    type Sample = (&'static str, u64, u64, f64, Option<u64>, Phase);
    let samples: Vec<Sample> = vec![
        (
            "Wakacje 2026, montaż końcowy.mp4",
            1840 * MB,
            772 * MB,
            11.4e6,
            Some(98),
            Phase::Uploading { attempt: 1, total: 1840 * MB },
        ),
        (
            "projekt-budowlany-rev7.zip",
            312 * MB,
            251 * MB,
            6.2e6,
            Some(10),
            Phase::Uploading { attempt: 2, total: 312 * MB },
        ),
        ("backup-bazy.sql.gz", 96 * MB, 96 * MB, 0.0, None, Phase::Uploading { attempt: 1, total: 96 * MB }),
        (
            "prezentacja Q4.pptx",
            48 * MB,
            0,
            0.0,
            None,
            Phase::Waiting { next_attempt: 2, seconds: 5, reason: "Serwer jest zajęty (HTTP 503)".into() },
        ),
        ("zdjęcia/IMG_2041.jpg", 7 * MB, 0, 0.0, None, Phase::Queued),
        (
            "umowa-podpisana.pdf",
            2 * MB,
            2 * MB,
            0.0,
            None,
            Phase::Done(Uploaded {
                verification: Verification::Sha256,
                ..Uploaded::link("https://buzzheavier.com/h7m2w9q4k3r8")
            }),
        ),
        (
            "raport roczny 2025.pdf",
            14 * MB,
            14 * MB,
            0.0,
            None,
            Phase::Done(Uploaded {
                verification: Verification::Size,
                ..Uploaded::link("https://buzzheavier.com/a3f9c1b2d4e5")
            }),
        ),
        ("instalator.exe", 61 * MB, 0, 0.0, None, Phase::Failed { message: "Serwer odrzucił plik (HTTP 403)".into() }),
        ("notatki.txt", 12_400, 0, 0.0, None, Phase::Cancelled),
    ];

    let host = app.hosts.iter().find(|host| app.settings.borrow().selected(host.name())).unwrap();
    let mut rows = app.rows.borrow_mut();
    let mut items = Vec::new();
    for (name, size, sent, speed, eta, phase) in samples {
        if finished_only && matches!(phase, Phase::Queued | Phase::Waiting { .. } | Phase::Uploading { .. }) {
            continue;
        }
        let id = app.next_id.get();
        app.next_id.set(id + 1);
        let row = Row {
            id,
            path: name.into(),
            name: name.into(),
            host: host.clone(),
            version: crate::scan::FileVersion { size, ..Default::default() },
            sent,
            read_back: 0,
            speed,
            eta,
            phase,
            in_engine: true,
            history_id: None,
            needs_key: false,
        };
        items.push(row.item(app.language()));
        rows.push(row);
    }
    drop(rows);
    app.queue.extend(items);
    app.refresh_summary();
}

fn demo_history(app: &App) {
    let now = chrono::Utc::now().timestamp();
    let samples = [
        ("umowa-podpisana.pdf", 2_100_000u64, 600i64, "Gofile", "https://gofile.io/d/x7k2p9Qm"),
        ("raport roczny 2025.pdf", 14_800_000, 5400, "Pixeldrain", "https://pixeldrain.com/u/Kd83jQpa"),
        (
            "Wakacje 2026, montaż końcowy.mp4",
            1_929_000_000,
            90_000,
            "BuzzHeavier",
            "https://buzzheavier.com/q8w3kz0x1m2n",
        ),
        ("projekt-budowlany-rev7.zip", 327_000_000, 172_800, "Litterbox", "https://litter.catbox.moe/k2wm8z.zip"),
        ("faktura 11-2026.pdf", 184_000, 900_000, "Gofile", "https://gofile.io/d/Qp9w8eR7"),
    ];
    let items: Vec<_> = samples
        .iter()
        .enumerate()
        .rev()
        .map(|(index, (name, size, ago, host, url))| Entry {
            id: index as i32,
            name: (*name).into(),
            size: *size,
            url: (*url).into(),
            host: (*host).into(),
            verification: Some(match *host {
                "Pixeldrain" | "BuzzHeavier" => Verification::Sha256,
                _ => Verification::Size,
            }),
            time: now - ago,
            receipt: matches!(*host, "Gofile" | "Pixeldrain").then(|| "demo".into()),
        })
        .collect();
    *app.history.borrow_mut() = crate::history::History::preview(items);
    app.show_history();
}

/// Minimalny zapis BMP (32 bity, od góry do dołu) — bez dodatkowych zależności.
fn bmp(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let data_len = (width * height * 4) as usize;
    let mut out = Vec::with_capacity(54 + data_len);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(54 + data_len as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(-(height as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]);
    for pixel in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
    }
    out
}
