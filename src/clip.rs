//! Wklejanie ze schowka (Ctrl+V): pliki skopiowane w menedżerze plików,
//! ścieżki skopiowane jako tekst albo obraz (np. zrzut ekranu), zapisywany jako PNG.
//!
//! Wszystko tutaj blokuje, więc wywołuje się to z wątku w tle.

use std::{
    fs,
    io::BufWriter,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use crate::i18n::Message;

/// Zrzuty ze schowka starsze niż tyle są sprzątane przy starcie.
const KEEP_PASTED: Duration = Duration::from_secs(3 * 24 * 3600);

/// Ścieżki do dodania do kolejki. Pusty wynik = w schowku nie ma nic do wysłania.
pub fn read(paste_dir: &Path) -> Result<Vec<PathBuf>, Message> {
    let mut clipboard = arboard::Clipboard::new().map_err(|_| "Schowek jest niedostępny")?;

    if let Ok(paths) = clipboard.get().file_list()
        && !paths.is_empty()
    {
        return Ok(paths);
    }
    if let Ok(image) = clipboard.get_image() {
        return save_png(paste_dir, image.width, image.height, &image.bytes).map(|path| vec![path]);
    }
    if let Ok(text) = clipboard.get_text() {
        let paths: Vec<PathBuf> = text
            .lines()
            .map(|line| line.trim().trim_matches('"'))
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && path.exists())
            .collect();
        return Ok(paths);
    }
    Ok(Vec::new())
}

/// Zapisuje obraz RGBA jako PNG o nazwie z datą, np. `zrzut-2026-11-25-153012.png`.
fn save_png(dir: &Path, width: usize, height: usize, rgba: &[u8]) -> Result<PathBuf, Message> {
    let failed = |error: &dyn std::fmt::Display| {
        Message::with("Nie udało się zapisać obrazu ze schowka: {}", [error.to_string().into()])
    };
    fs::create_dir_all(dir).map_err(|error| failed(&error))?;

    let stamp = chrono::Local::now().format("%Y-%m-%d-%H%M%S");
    let mut path = dir.join(format!("zrzut-{stamp}.png"));
    let mut counter = 2;
    while path.exists() {
        path = dir.join(format!("zrzut-{stamp}-{counter}.png"));
        counter += 1;
    }

    let file = fs::File::create(&path).map_err(|error| failed(&error))?;
    let mut encoder = png::Encoder::new(BufWriter::new(file), width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let result = encoder.write_header().and_then(|mut writer| writer.write_image_data(rgba));
    if let Err(error) = result {
        let _ = fs::remove_file(&path);
        return Err(failed(&error));
    }
    Ok(path)
}

/// Usuwa stare zrzuty wklejone w poprzednich sesjach.
pub fn clean(paste_dir: &Path) {
    let Ok(entries) = fs::read_dir(paste_dir) else { return };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .is_ok_and(|modified| now.duration_since(modified).unwrap_or_default() > KEEP_PASTED);
        if old {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_a_valid_png() {
        let dir = std::env::temp_dir().join(format!("fsuploader-clip-{}", std::process::id()));
        let pixels: Vec<u8> = (0..4 * 3 * 2).map(|i| i as u8).collect();
        let path = save_png(&dir, 3, 2, &pixels).unwrap();
        let second = save_png(&dir, 3, 2, &pixels).unwrap();
        assert_ne!(path, second, "dwa wklejenia w tej samej sekundzie nie nadpisują się");

        let decoder = png::Decoder::new(std::io::BufReader::new(fs::File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buffer).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        assert_eq!(&buffer[..pixels.len()], &pixels[..]);
        let _ = fs::remove_dir_all(dir);
    }
}
