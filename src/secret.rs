//! Ochrona kluczy kont zapisanych w pliku ustawień.
//!
//! Na Windows klucz jest szyfrowany przez DPAPI (`CryptProtectData`): odszyfrować go
//! może tylko to samo konto użytkownika na tym samym komputerze, więc skopiowany
//! plik ustawień nie zdradza kluczy. Na Linuksie plik ustawień ma prawa 0600
//! (patrz `settings.rs`), a klucz jest w nim zapisany wprost.

/// Znacznik zaszyfrowanej wartości w pliku ustawień.
const PREFIX: &str = "dpapi:";

/// Zamienia klucz na postać do zapisania w pliku.
pub fn seal(plain: &str) -> String {
    if plain.is_empty() {
        return String::new();
    }
    #[cfg(windows)]
    if let Some(sealed) = dpapi::protect(plain.as_bytes()) {
        return format!("{PREFIX}{}", hex(&sealed));
    }
    plain.to_owned()
}

/// Odczytuje klucz zapisany przez [`seal`]. Klucza nie do odszyfrowania (np. z innego
/// komputera) nie da się użyć, więc wraca pusty — użytkownik po prostu wpisze go ponownie.
pub fn open(stored: &str) -> String {
    let Some(_encoded) = stored.strip_prefix(PREFIX) else { return stored.to_owned() };
    #[cfg(windows)]
    if let Some(plain) = unhex(_encoded).and_then(|sealed| dpapi::unprotect(&sealed)) {
        return String::from_utf8(plain).unwrap_or_default();
    }
    String::new()
}

/// Opis do okna ustawień: gdzie i jak leżą klucze.
pub fn storage_note() -> &'static str {
    if cfg!(windows) {
        "Klucze są zapisane tylko na tym komputerze, zaszyfrowane Twoim kontem Windows."
    } else {
        "Klucze są zapisane tylko na tym komputerze, w pliku dostępnym wyłącznie dla Twojego konta."
    }
}

#[cfg(any(windows, test))]
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(any(windows, test))]
fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|index| u8::from_str_radix(text.get(index..index + 2)?, 16).ok()).collect()
}

#[cfg(windows)]
mod dpapi {
    use std::ptr;

    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData},
    };

    /// Dodatkowa „sól” DPAPI: inny program nie odszyfruje kluczy samym wywołaniem DPAPI.
    const ENTROPY: &[u8] = b"FSUploader/keys/v1";

    pub fn protect(data: &[u8]) -> Option<Vec<u8>> {
        crypt(data, true)
    }

    pub fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
        crypt(data, false)
    }

    fn crypt(data: &[u8], protect: bool) -> Option<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB { cbData: u32::try_from(data.len()).ok()?, pbData: data.as_ptr().cast_mut() };
        let entropy = CRYPT_INTEGER_BLOB { cbData: ENTROPY.len() as u32, pbData: ENTROPY.as_ptr().cast_mut() };
        let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: ptr::null_mut() };
        // SAFETY: wszystkie wskaźniki są ważne przez czas wywołania; bufor wyniku
        // przydziela system i zwalniamy go niżej przez LocalFree.
        let ok = unsafe {
            if protect {
                CryptProtectData(
                    &input,
                    ptr::null(),
                    &entropy,
                    ptr::null(),
                    ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    ptr::null_mut(),
                    &entropy,
                    ptr::null(),
                    ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            }
        };
        if ok == 0 || output.pbData.is_null() {
            return None;
        }
        // SAFETY: system zwrócił bufor `cbData` bajtów pod `pbData`.
        let bytes = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
        unsafe { LocalFree(output.pbData.cast()) };
        Some(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        assert_eq!(unhex(&hex(&[0, 1, 0xab, 0xff])), Some(vec![0, 1, 0xab, 0xff]));
        assert_eq!(unhex("abc"), None);
        assert_eq!(unhex("zz"), None);
    }

    #[test]
    fn sealed_value_opens_back_and_hides_the_key() {
        let sealed = seal("tajny-klucz-123");
        assert_eq!(open(&sealed), "tajny-klucz-123");
        if cfg!(windows) {
            assert!(sealed.starts_with(PREFIX) && !sealed.contains("tajny"), "{sealed}");
        }
        assert_eq!(seal(""), "");
        assert_eq!(open("zwykly-tekst"), "zwykly-tekst", "stare, niezaszyfrowane wpisy dalej działają");
        assert_eq!(open("dpapi:zzzz"), "", "uszkodzony wpis nie wysypuje programu");
    }
}
