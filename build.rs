//! Skrypt budowania:
//! 1. generuje rejestr hostingów ze wszystkich plików w `src/hosts/`,
//! 2. kompiluje interfejs Slint i osadza jego zasoby w pliku wykonywalnym.

use std::{env, fs, path::PathBuf};

use rspolib::TranslatedEntry;

fn main() {
    generate_host_registry();
    generate_translations();
    embed_windows_icon();

    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_edition((1, 19))
        .with_bundled_translations("i18n")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None)
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/app.slint", config).expect("kompilacja interfejsu Slint");
}

/// Slint kompiluje `@tr` z tego samego katalogu, z którego korzystają komunikaty silnika.
fn generate_translations() {
    println!("cargo:rerun-if-changed=i18n");
    let mut code =
        String::from("fn translation(locale: &str, key: &str) -> Option<&'static str> { match (locale, key) {\n");
    for dir in fs::read_dir("i18n").unwrap() {
        let dir = dir.unwrap();
        let path = dir.path().join("LC_MESSAGES/fsuploader.po");
        if !path.is_file() {
            continue;
        }
        let locale = dir.file_name().into_string().unwrap();
        let catalog = rspolib::pofile(path.as_path()).expect("katalog tłumaczeń");
        for entry in catalog.entries {
            if !entry.translated() {
                continue;
            }
            let key = &entry.msgid;
            let value = entry.msgstr.as_deref().unwrap();
            assert_eq!(key.matches("{}").count(), value.matches("{}").count(), "{locale}: {key}");
            code.push_str(&format!("({locale:?}, {key:?}) => Some({value:?}),\n"));
        }
    }
    code.push_str("_ => None, } }\n");
    fs::write(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("translations.rs"), code).unwrap();
}

/// Ikona i opis pliku .exe widoczne w Eksploratorze. Poza Windows nic nie robi.
fn embed_windows_icon() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("assets/icon.ico").set("ProductName", "FSUploader").set("FileDescription", "FSUploader");
    if let Err(error) = resource.compile() {
        // Brak kompilatora zasobów nie powinien blokować budowania — aplikacja działa i bez ikony pliku.
        println!("cargo:warning=Nie udało się osadzić ikony w pliku .exe: {error}");
    }
}

/// Każdy plik `src/hosts/<nazwa>.rs` (poza `mod.rs`) staje się modułem,
/// a jego funkcja `host()` trafia do `hosts::all()`. Dzięki temu nowy hosting
/// to jeden nowy plik — nie trzeba nigdzie dopisywać `mod` ani rejestracji.
fn generate_host_registry() {
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("src").join("hosts");
    println!("cargo:rerun-if-changed={}", dir.display());

    let mut modules: Vec<(String, PathBuf)> = fs::read_dir(&dir)
        .expect("katalog src/hosts")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .filter_map(|path| {
            let name = path.file_stem()?.to_str()?.to_owned();
            (name != "mod").then_some((name, path))
        })
        .collect();
    modules.sort();

    let mut code = String::new();
    for (name, path) in &modules {
        let valid = name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit());
        assert!(valid, "src/hosts/{name}.rs: nazwa pliku musi być poprawnym identyfikatorem (a-z, 0-9, _)");
        code.push_str(&format!("#[path = {:?}]\npub mod {name};\n", path.display().to_string()));
    }
    code.push_str("\n/// Wszystkie hostingi znalezione w `src/hosts/`, alfabetycznie.\n");
    code.push_str("pub fn all() -> Vec<std::sync::Arc<dyn Host>> {\n    vec![\n");
    for (name, _) in &modules {
        code.push_str(&format!("        {name}::host(),\n"));
    }
    code.push_str("    ]\n}\n");

    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("hosts.rs");
    fs::write(out, code).expect("zapis rejestru hostingów");
}
