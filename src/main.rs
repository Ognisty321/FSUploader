//! FSUploader — lekki uploader plików na hostingi.
//!
//! Podział: `app` (interfejs), `engine` (kolejka na tokio), `hosts` (moduły hostingów).
//!
//! Pliki i foldery podane jako argumenty trafiają do kolejki; jeśli okno już działa,
//! dostaje je ono, a ten proces od razu się kończy (patrz `instance.rs`).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod clip;
mod engine;
mod format;
mod history;
mod hosts;
mod i18n;
mod instance;
mod integrity;
mod scan;
mod secret;
mod settings;

use std::{path::PathBuf, time::Duration};

slint::include_modules!();

fn main() {
    if let Err(error) = run() {
        // W wydaniu na Windows nie ma konsoli, więc błąd startu pokazujemy w oknie.
        eprintln!("FSUploader: {error}");
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("FSUploader")
            .set_description(format!("{}\n\n{error}", i18n::Language::Auto.tr("Nie udało się uruchomić aplikacji.")))
            .show();
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    prefer_x11();

    // reqwest jest zbudowany bez wbudowanej kryptografii; wybieramy `ring` (czysty build, bez cmake/NASM).
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Dwa wątki robocze wystarczają: uploady to prawie wyłącznie czekanie na sieć i dysk.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(16)
        .thread_name("fsuploader-io")
        .enable_all()
        .build()?;

    // Renderer programowy nie ładuje sterownika GPU, co daje najniższe zużycie RAM.
    // Zmienna SLINT_BACKEND (np. `winit-femtovg`) pozwala wybrać akcelerację sprzętową.
    if std::env::var_os("SLINT_BACKEND").is_none() {
        slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select()?;
    }

    let files: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let server = match single_instance(runtime.handle(), &files) {
        Some(instance::Claim::Forwarded) => return Ok(()),
        Some(instance::Claim::Primary(server)) => Some(server),
        None => None,
    };

    let ui = AppWindow::new()?;
    let app = app::start(&ui, runtime.handle().clone(), files)?;
    if let Some(server) = server {
        server.serve(runtime.handle(), |paths| {
            app::on_ui(move |app| {
                app.bring_to_front();
                app.add_paths(paths);
            })
        });
    }
    slint::ComponentHandle::run(&ui)?;

    app.shutdown();
    runtime.shutdown_timeout(Duration::from_secs(2));
    Ok(())
}

/// W buildzie debug tryby pokazowe (`FSUPLOADER_DEMO`, zrzuty) działają obok zwykłego okna.
fn single_instance(rt: &tokio::runtime::Handle, files: &[PathBuf]) -> Option<instance::Claim> {
    if cfg!(debug_assertions)
        && (std::env::var_os("FSUPLOADER_DEMO").is_some() || std::env::var_os("FSUPLOADER_SNAPSHOT").is_some())
    {
        return None;
    }
    instance::claim(rt, files)
}

/// Na Linuksie winit 0.30 dostarcza upuszczane pliki tylko przez X11, nie przez Wayland.
/// Przeciąganie to główny sposób dodawania plików, więc gdy dostępny jest XWayland,
/// uruchamiamy się przez niego. `FSUPLOADER_WAYLAND=1` wyłącza to zachowanie.
fn prefer_x11() {
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_some_and(|display| !display.is_empty())
        && std::env::var_os("FSUPLOADER_WAYLAND").is_none()
    {
        // Bezpieczne: jesteśmy na samym początku `main`, przed uruchomieniem jakichkolwiek wątków.
        unsafe {
            std::env::remove_var("WAYLAND_DISPLAY");
            std::env::remove_var("WAYLAND_SOCKET");
        }
    }
}
