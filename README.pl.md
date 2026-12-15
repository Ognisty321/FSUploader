# FSUploader

[English overview](README.md) · [Windows x64](https://github.com/Ognisty321/FSUploader/releases/latest/download/FSUploader-Windows-x64.exe) · [Linux x64 (.deb)](https://github.com/Ognisty321/FSUploader/releases/latest/download/FSUploader-Linux-amd64.deb) · [Linux x64 (.tar.gz)](https://github.com/Ognisty321/FSUploader/releases/latest/download/FSUploader-Linux-x86_64.tar.gz)

Lekki, natywny uploader plików na hostingi. Rust + tokio + reqwest, interfejs w [Slint](https://slint.dev) —
bez Electrona i bez webview. Jeden plik wykonywalny, Windows i Linux.

![Kolejka, ciemny motyw](docs/kolejka-ciemny.png)

## Funkcje

- przeciąganie plików i całych folderów na okno, przycisk wyboru plików (**Ctrl+O**)
- wklejanie ze schowka (**Ctrl+V** albo przycisk „Wklej”): pliki skopiowane w menedżerze plików,
  ścieżki skopiowane jako tekst, a także obraz — np. zrzut ekranu trafia do kolejki jako PNG
- kolejka z równoległym uploadem, wysyłanie strumieniowe prosto z dysku — zużycie pamięci nie zależy
  od rozmiaru pliku
- wspólny limit prędkości dla wszystkich uploadów, zmieniany w trakcie wysyłania
- hosting i stan przy każdym pliku, paski postępu, prędkość i szacowany czas do końca
- sprawdzanie rozmiaru i sum kontrolnych, z wynikiem przy linku w kolejce i historii
- anulowanie, automatyczne ponawianie przerwanych wysyłek i ostrzeżenie przed możliwym duplikatem
- pliki, których wybrany hosting nie przyjmie (za duże albo zablokowanego typu), zostają w kolejce
  z powodem przy nazwie, ale nie są wysyłane
- wysyłanie każdego pliku na jeden lub kilka hostingów naraz, z osobnym linkiem dla każdego serwisu
- dla każdego hostingu osobno: upload **anonimowy albo z kontem**
  (token / klucz API), sprawdzenie klucza jednym przyciskiem i dodatkowe opcje (serwer, folder, notatka)
- otwieranie i kopiowanie linków pojedynczo lub razem, opcjonalne automatyczne kopiowanie
  po zakończeniu kolejki
- format kopiowanych linków: sam link, Markdown, BBCode albo HTML
- lokalna historia wysyłek z wyszukiwarką, filtrem hostingu i kopiowaniem zaznaczonych linków
- jedna instancja: pliki podane w wierszu poleceń (albo przez „Wyślij do”) trafiają do już otwartego okna
- klucze kont zaszyfrowane na dysku (Windows DPAPI)
- interfejs po polsku i angielsku, z możliwością zmiany języka podczas wysyłania
- ciemny i jasny motyw (domyślnie zgodny z systemem)

## Wysyłanie na kilka hostingów

Rozwiń **Wysyłaj na**, zaznacz hostingi i kliknij **Gotowe**. Aby wrócić do jednego serwisu,
wybierz przy nim **Tylko ten**. Program pamięta zaznaczenie po ponownym uruchomieniu.
Obejmuje ono też pliki dodane ze schowka, z wiersza poleceń i przez „Wyślij do”.

![Wybór kilku hostingów](docs/wybor-hostingow.png)

Na przykład dwa pliki wysłane na trzy hostingi to sześć wierszy kolejki i do sześciu linków.
Każdą wysyłkę możesz osobno anulować lub ponowić. Jeśli jeden hosting odrzuci plik albo wymaga
brakującego klucza, pozostałe wysyłki trwają dalej. **Kopiuj linki** zbiera wszystkie gotowe linki.

## Hostingi

| Hosting | Bez konta | Z kontem | Limit pliku | Zablokowane typy | Usuwanie z historii |
| --- | --- | --- | --- | --- | --- |
| **BuzzHeavier** | tak | ID konta | brak | — | — |
| **Catbox** | tak | userhash | 200 MB | EXE, SCR, CPL, DOC\*, JAR | tylko pliki wysłane z kontem |
| **Gofile** | tak | token API | brak | — | tak, także bez konta |
| **Litterbox** | tak | — | 1 GB | jak Catbox | — (plik znika sam) |
| **Pixeldrain** | — | klucz API (wymagany) | zależy od planu | — | tak |

Każdy moduł został napisany na podstawie aktualnej dokumentacji API i kodu strony hostingu, a formaty
odpowiedzi sprawdzone na prawdziwych uploadach tam, gdzie dało się to zrobić bez konta.

- **BuzzHeavier** — wybór miejsca przechowywania i notatka pod linkiem; z kontem pliki trafiają do
  głównego katalogu konta albo do podanego folderu. Plik wysłany bez konta wygasa, jeśli nikt go nie pobiera.
- **Catbox** — bez konta plik znika po 2 latach bez odwiedzin i nie da się go usunąć; z kontem (userhash ze
  strony <https://catbox.moe/user/manage.php>) zostaje na stałe i można go skasować z historii. Userhash nie da
  się sprawdzić przed wysłaniem pliku, bo API nie ma do tego żądania. Catbox nie przyjmuje plików .exe, .scr,
  .cpl, .doc\* i .jar (pełna lista z FAQ) ani GIF-ów powyżej 20 MB; program odrzuca je sam, zanim cokolwiek
  wyśle. Ta sama treść dostaje ten sam link.
- **Gofile** — wybór serwera uploadu. Bez konta program zakłada jedno tymczasowe konto gościa na sesję,
  dzięki czemu plik można potem usunąć z historii. Z kontem można wskazać folder docelowy; puste pole oznacza
  osobny folder i link dla każdego pliku.
- **Litterbox** — pliki tymczasowe tego samego serwisu co Catbox: do wyboru 1 godzina, 12 godzin, 1 dzień albo
  3 dni (domyślnie 1 godzina, jak na stronie) i długość nazwy w linku. Te same zablokowane typy plików.
- **Pixeldrain** — wymaga darmowego konta z potwierdzonym e-mailem. Klucz API znajdziesz na
  <https://pixeldrain.com/user/api_keys>. Pliki dodane bez klucza nie są wysyłane — wiersz kolejki mówi,
  że trzeba go dodać; po wpisaniu klucza wystarczy „Ponów”.

Catbox i Litterbox stoją za zaporą, która po serii odrzuconych żądań blokuje adres IP (odpowiada wtedy 403 na
wszystko, także w przeglądarce). Program nie wysyła więc plików, które serwer i tak by odrzucił, nie ponawia
po trwałej odmowie i prowadzi najwyżej 3 uploady naraz na każdy z tych serwisów.

## Kontrola pliku

FSUploader zapamiętuje rozmiar i metadane pliku, gdy dodajesz go do kolejki. Wszystkie hostingi
i kolejne próby korzystają z tych samych danych. Na Windows program blokuje zapis i podmianę pliku
podczas odczytu. Na Linuksie sprawdza m.in. urządzenie, numer i-węzła oraz czasy modyfikacji i zmian.
Nie tworzy kopii zapasowej. Jeśli wykryje zmianę, zatrzyma wysyłkę. Poczekaj na zakończenie zapisu
i dodaj plik ponownie.

**100%** oznacza, że klient HTTP pobrał wszystkie bajty z pliku. Program nadal czeka na odpowiedź
hostingu. Jeśli serwer zgłosi sukces, zanim klient pobierze cały plik, lub zwróci niezgodny rozmiar
albo sumę kontrolną, program pokaże błąd i nie dopisze linku do historii.

- **BuzzHeavier i Gofile:** program porównuje rozmiar, SHA-256 i MD5, o ile serwer zwróci te pola.
- **Pixeldrain:** program sprawdza rozmiar i SHA-256. Jeśli w odpowiedzi na wysyłkę brakuje SHA-256,
  pyta dodatkowo o metadane pliku.
- **Catbox i Litterbox:** domyślnie program sprawdza rozmiar przez `HEAD`. Jeśli hosting nie obsługuje
  tej metody, program prosi o pierwszy bajt i odczytuje pełny rozmiar z `Content-Range`. W razie
  potrzeby sprawdza nagłówki zwykłego `GET`.
  Aby sprawdzić zawartość, wybierz **Ustawienia → Catbox lub Litterbox → Kontrola po wysłaniu →
  Pełna (SHA-256)**. Program pobierze cały plik strumieniowo i porówna SHA-256 bez zapisywania
  kopii na dysku. Włącz tę opcję osobno dla każdego hostingu. Dodatkowe pobieranie zużywa transfer.

Wynik w kolejce i historii wskazuje, co udało się sprawdzić. **Rozmiar zgodny** nie wyklucza
zmiany zawartości przy tej samej liczbie bajtów. **Nie zweryfikowano** oznacza, że hosting zwrócił
link, ale program nie uzyskał wyniku kontroli. Taki link możesz skopiować ręcznie. Starsze wpisy
w historii nie mają oznaczenia.

Przy niezweryfikowanym linku Catbox lub Litterbox wybierz w kolejce **Zweryfikuj ponownie**
(w wąskim oknie: ikona tarczy). Program sprawdzi ten sam link metodą z chwili wysyłki i zaktualizuje
istniejący wpis w historii. Nie wyśle pliku ponownie. Przy pełnej kontroli porówna pobrane dane
z pierwotną sumą SHA-256, nawet jeśli plik na dysku się zmienił. Ta opcja jest dostępna do usunięcia
wiersza z kolejki lub zamknięcia programu. Jeśli kontrola wykaże różnicę, **Kopiuj linki** pominie
ten adres. Nadal możesz skopiować go bezpośrednio z wiersza.

![Ustawienia](docs/ustawienia.png)

## Przerwane wysyłki

Publiczna dokumentacja używanych metod wysyłania nie opisuje wznawiania od ostatniego bajtu.
Po zerwaniu połączenia w trakcie przesyłania danych program ponawia wysyłkę **od początku**
(łącznie do 4 prób). Może też ponowić żądanie, jeśli serwer jednoznacznie odmówił z powodu
tymczasowego limitu. Po HTTP 429 program wstrzymuje **nowe** wysyłki tylko na ten hosting na czas
wskazany w `Retry-After`. Jeśli serwer nie poda czasu, program stosuje przerwę między próbami.
Czekający plik nie zajmuje miejsca wśród aktywnych wysyłek. Limity ustawione przez użytkownika
pozostają bez zmian.

Jeśli po przekazaniu całego pliku klientowi HTTP odpowiedź zaginie lub serwer zwróci niejednoznaczny
błąd, plik może już być na serwerze. Program nie wyśle wtedy automatycznie kolejnej kopii.
Sprawdź konto na hostingu, jeśli to możliwe. Aby mimo to ponowić wysyłkę, wybierz **Ponów →
Wyślij ponownie**. Anulowanie oczekiwania na potwierdzenie nie usuwa pliku z serwera.

Zablokowane typy program rozpoznaje po ostatnim rozszerzeniu nazwy (`archiwum.exe.zip` to ZIP). Pliki,
których hosting nie przyjmie, trafiają do kolejki z powodem przy nazwie („Catbox nie przyjmuje plików EXE”,
„Plik przekracza limit…”), ale nie są wysyłane; dymek mówi, ile ich pominięto. Listę zablokowanych typów
każdego hostingu widać też po rozwinięciu go w ustawieniach.

## Kolejka i historia

W kolejce kliknij uciętą nazwę, link albo komunikat błędu, aby zobaczyć pełną treść. W wąskim oknie
kolumna rozmiaru pokazuje całkowity rozmiar pliku, a czas do końca całej kolejki znajdziesz na dole.
Liczba na przycisku „Kopiuj linki” oznacza, ile linków jest już gotowych.

W **Historii** możesz jednocześnie wybrać hosting i wyszukać nazwę lub fragment linku (**Ctrl+F**).
Zaznacz wybrane wiersze lub wszystkie wyniki polem w nagłówku. Poza polem wyszukiwania działają też
**Ctrl+A** (zaznacz widoczne) i **Ctrl+C** (kopiuj zaznaczone). Zmiana filtra kasuje zaznaczenie.
Jeśli niczego nie zaznaczysz, przycisk kopiowania obejmie wszystkie wyniki wyszukiwania.

Kosz przy pliku otwiera wybór. **Usuń tylko z historii** zostawia plik na serwerze, ale usuwa lokalny
wpis wraz z danymi potrzebnymi do późniejszego usunięcia pliku. **Usuń z serwera** jest dostępne
tylko wtedy, gdy hosting na to pozwala. „Wyczyść historię” usuwa wyłącznie lokalne wpisy i jest
dostępne bez aktywnych filtrów i zaznaczenia.

## Ustawienia

Zakładka **Ustawienia**:

- **Ogólne → Język** ([Settings → General → Language](docs/settings-en.png)): wybierz **Polski**,
  **English** lub **Automatyczny**. Domyślnie FSUploader wybiera polski dla systemu z polskim językiem
  interfejsu, a w pozostałych przypadkach angielski. Program zapamiętuje wybór. Zmiana działa od razu,
  także dla plików już w kolejce, i nie przerywa wysyłek. Nazwy plików, linki i nierozpoznane odpowiedzi
  serwera pozostają w oryginale.
- **Jednoczesne wysyłki** — wspólny limit dla całej kolejki, domyślnie 3. Maksimum to suma limitów
  wybranych hostingów, nie więcej niż 16. Program pilnuje też limitu każdego serwisu osobno:
  Catbox i Litterbox po 3, BuzzHeavier i Pixeldrain po 5, Gofile 6.
- **Limit prędkości** — od 1 do 200 MB/s albo bez limitu. Dotyczy sumy wszystkich uploadów.
- **Format kopiowanych linków** — sam link, `[nazwa](link)`, `[url=link]nazwa[/url]` albo `<a href="link">nazwa</a>`.
- **Kopiuj linki po zakończeniu** — do schowka trafiają tylko nowe linki ze zgodnym rozmiarem lub sumą
  kontrolną. Ręczne **Kopiuj linki** obejmuje też linki z oznaczeniem „Nie zweryfikowano”.
- **Hostingi i konta** — pola wyboru wskazują, dokąd trafią nowe pliki. Obok każdego hostingu
  widać tryb i limit rozmiaru. Kliknięcie w wiersz rozwija ustawienia tego hostingu (jeden naraz): tryb
  „Anonimowo” / „Z kontem”, pole na klucz (z podglądem po kliknięciu oka), link „Gdzie znaleźć klucz?”,
  przycisk „Sprawdź konto” i opcje hostingu.

Zmiana wyboru hostingów dotyczy tylko nowych plików. „Ponów” używa aktualnych ustawień
pierwotnego hostingu. Limit prędkości i liczba jednoczesnych wysyłek działają od razu.

## Wiersz poleceń i „Wyślij do”

```
fsuploader plik1.zip "C:\Filmy\wakacje.mp4" folder\
```

Pliki i foldery podane jako argumenty trafiają do kolejki. Jeśli program już działa, dostaje je otwarte okno
(wysuwa się na wierzch), a nowy proces od razu się kończy.

Na Windows można dodać program do menu **Wyślij do**: `Win+R` → `shell:sendto` → skrót do `fsuploader.exe`.
Zaznaczone pliki trafią wtedy do kolejki jednym kliknięciem.

## Instalacja na Linuksie

Na Ubuntu i Debianie (x86-64, glibc 2.35 lub nowsza) pobierz pakiet `.deb` i w katalogu pobierania uruchom:

```sh
sudo apt install ./FSUploader-Linux-amd64.deb
```

APT pobierze brakujące biblioteki. Program znajdziesz w menu aplikacji pod nazwą **FSUploader**.
Możesz też pobrać archiwum i uruchomić program bez instalowania pakietu:

```sh
tar -xzf FSUploader-Linux-x86_64.tar.gz
./fsuploader
```

Do sprawdzenia pobranego pliku zapisz obok niego `SHA256SUMS-Linux.txt` z [tego samego wydania](https://github.com/Ognisty321/FSUploader/releases/latest)
i uruchom `sha256sum --ignore-missing -c SHA256SUMS-Linux.txt`.

## Budowanie

Wymagany Rust **1.95 lub nowszy** ([rustup.rs](https://rustup.rs)).

```
cargo build --release
```

Gotowy program to pojedynczy plik (około 14 MB):

- Windows: `target\release\fsuploader.exe`
- Linux: `target/release/fsuploader`

Pierwsze budowanie trwa kilka minut (kompiluje się cały toolkit interfejsu), kolejne są szybkie.

### Windows

Potrzebne są „Build Tools for Visual Studio” z pakietem **Programowanie aplikacji klasycznych w C++**
(instalator rustup sam o nie prosi). Plik `.exe` jest linkowany statycznie, więc działa na czystym
systemie bez dodatkowych bibliotek.

### Linux

Debian / Ubuntu:

```
sudo apt install build-essential pkg-config libfontconfig1-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-0
```

Fedora:

```
sudo dnf install gcc pkg-config fontconfig-devel wayland-devel libxkbcommon-devel libxkbcommon-x11
```

Program korzysta z X11 lub Waylanda, `libxkbcommon` i `fontconfig`. Do systemowego okna wyboru plików
potrzebny jest `xdg-desktop-portal` z modułem dla danego środowiska graficznego.
Przy uruchamianiu przez X11 lub XWayland wymagana jest także biblioteka `libxkbcommon-x11.so.0`
(na Ubuntu i Debianie pakiet `libxkbcommon-x11-0`).

Upuszczanie plików z menedżera plików działa na Linuksie przez X11, bo użyta wersja biblioteki okien (winit 0.30)
nie obsługuje go jeszcze na Waylandzie. Dlatego program, jeśli może, uruchamia się przez XWayland.
Na zwykłym pulpicie Wayland ustaw `FSUPLOADER_WAYLAND=1`, żeby pominąć preferencję X11
(wtedy pliki dodasz przyciskiem albo wkleisz). W WSL biblioteka Slint wymusza X11 niezależnie
od tej zmiennej. W WSLg pozostaw ustawione `DISPLAY`.

## Dane i ustawienia

| Co | Windows | Linux |
| --- | --- | --- |
| historia (`history.jsonl`) | `%APPDATA%\FSUploader\data\` | `~/.local/share/fsuploader/` |
| ustawienia (`settings.json`) | `%APPDATA%\FSUploader\config\` | `~/.config/fsuploader/` |
| obrazy wklejone ze schowka | `%LOCALAPPDATA%\FSUploader\cache\schowek\` | `~/.cache/fsuploader/schowek/` |

Historia to zwykły plik tekstowy, jeden wpis JSON na linię. Obrazy wklejone ze schowka są usuwane
po trzech dniach.

**Klucze kont.** Na Windows klucze w `settings.json` i dane do usuwania plików w historii są szyfrowane
przez DPAPI (`dpapi:…`) — odczyta je tylko to samo konto użytkownika Windows. Na Linuksie zapisywane są
jawnym tekstem w pliku z uprawnieniami `0600` (tylko właściciel). Program nie wysyła klucza nigdzie poza
API hostingu, do którego należy.

Domyślnie okno rysuje renderer programowy: nie ładuje sterownika karty graficznej, dzięki czemu
program zajmuje około 26 MB RAM. Akcelerację sprzętową (OpenGL, około 135 MB RAM) włącza zmienna
środowiskowa `SLINT_BACKEND=winit-femtovg`.

## Struktura projektu

```
build.rs                kompilacja interfejsu, rejestr hostingów, ikona pliku .exe
i18n/en/LC_MESSAGES/fsuploader.po  angielskie tłumaczenia dla Slint i Rust
ui/
  app.slint             okno: nagłówek z wyborem hostingu, kolejka, historia, ustawienia
  widgets.slint         własne kontrolki (przyciski, pole tekstowe, lista, przełącznik, licznik, pasek postępu)
  theme.slint           paleta obu motywów i ikony
src/
  main.rs               start programu, argumenty, jedna instancja
  app.rs                spięcie interfejsu z silnikiem (wątek interfejsu, zero I/O)
  app/uploads.rs        wybór celów, limity i osobne zadania dla każdej pary plik–hosting
  app/dev.rs            tryby pokazowe i zrzuty okna (tylko build debug)
  engine.rs             kolejka: równoległość, ponawianie, anulowanie, limit prędkości, ETA
  integrity.rs          liczenie i porównywanie sum kontrolnych oraz kontrola długości strumienia
  hosts/mod.rs          trait `Host` i typy wspólne
  hosts/buzzheavier.rs  moduł BuzzHeavier
  hosts/catbox.rs       moduł Catbox (i wspólne części dla Litterbox)
  hosts/gofile.rs       moduł Gofile
  hosts/litterbox.rs    moduł Litterbox
  hosts/pixeldrain.rs   moduł Pixeldrain
  history.rs            historia na dysku
  settings.rs           ustawienia na dysku
  i18n.rs               wybór języka i komunikaty tłumaczone przy wyświetlaniu
  secret.rs             szyfrowanie kluczy (DPAPI na Windows)
  instance.rs           jedna instancja: nazwany potok (Windows) / gniazdo Unix (Linux)
  clip.rs               wklejanie ze schowka
  scan.rs               rozwijanie upuszczonych folderów
  format.rs             formatowanie rozmiarów, prędkości i czasu
```

Interfejs nigdy nie czeka na dysk ani sieć: cała praca (także schowek, sprawdzanie kont i usuwanie plików)
odbywa się w tokio, a okno dostaje gotowe paczki zdarzeń najwyżej pięć razy na sekundę.

## Tłumaczenia

Polskie teksty źródłowe są kluczami `msgid`. W Slint używaj `@tr("…")`, a w Rust `lang.tr("…")`
lub `lang.format("…", &[…])`. Silnik przekazuje do interfejsu `Message`, dzięki czemu także błędy
z poprzednich prób można wyświetlić w nowym języku. W `Message::with` argumenty pochodzące z serwera
przekazuj jako `String` (tekst dosłowny), a tłumaczone frazy jako `&'static str`.

Aby dodać język, przygotuj `i18n/<kod>/LC_MESSAGES/fsuploader.po` na wzór angielskiego katalogu.
Przetłumacz `msgstr`, zachowując kolejność i liczbę pól `{}`. Dodaj język do `Language` w `src/i18n.rs`,
uwzględnij odmianę i format liczb w `src/format.rs`, a następnie uruchom `cargo test` i zbuduj program.
Tłumaczenia trafiają do pliku wykonywalnego, więc nie trzeba instalować osobnych pakietów językowych.

## Dodawanie hostingu

Nowy hosting to **jeden nowy plik** w `src/hosts/`. `build.rs` sam go znajduje i rejestruje —
nie trzeba dopisywać `mod` ani zmieniać żadnego innego pliku. Hosting od razu pojawia się w menu
„Wysyłaj na” i w ustawieniach, razem ze swoimi opcjami.

Plik musi udostępniać funkcję `host()` i typ implementujący trait `Host`. Obowiązkowe są tylko
`name`, `limits` i `upload`:

```rust
// src/hosts/przyklad.rs
use std::{sync::Arc, time::Duration};

use async_trait::async_trait;

use super::{Access, Account, Config, Field, FieldKind, Host, Limits, UploadError, UploadSource, Uploaded, retry_after};
use crate::integrity::Checks;

pub fn host() -> Arc<dyn Host> {
    Arc::new(Przyklad)
}

struct Przyklad;

#[async_trait]
impl Host for Przyklad {
    fn name(&self) -> &'static str {
        "Przykład"
    }

    fn limits(&self) -> Limits {
        Limits {
            max_file_size: Some(2 * 1024 * 1024 * 1024),
            max_parallel: Some(4),
            min_request_interval: Duration::ZERO,
        }
    }

    // Opcjonalne: jedno zdanie do ustawień.
    fn about(&self) -> &'static str {
        "Pliki są trzymane przez 30 dni."
    }

    // Opcjonalne: konto. `Optional` = do wyboru, `Required` = bez klucza nie wyśle.
    fn access(&self) -> Access {
        Access::Optional(Account { token_label: "Klucz API", token_url: "https://przyklad.example/konto" })
    }

    // Opcjonalne: dodatkowe pola w ustawieniach; wartości przychodzą w `config.get(klucz)`.
    fn fields(&self) -> &'static [Field] {
        &[Field {
            key: "expiry",
            label: "Ważność",
            hint: "Po tym czasie plik zniknie.",
            kind: FieldKind::Choice(&[("30d", "30 dni"), ("7d", "7 dni")]),
            account_only: false,
        }]
    }

    async fn upload(&self, http: &reqwest::Client, config: &Config, source: UploadSource) -> Result<Uploaded, UploadError> {
        let (source, check) = source.track(Checks::Size);
        // Formularz multipart ze strumieniem pliku; dla surowego body użyj `source.into_body()`.
        let form = reqwest::multipart::Form::new()
            .text("expiry", config.get("expiry").unwrap_or("30d").to_owned())
            .part("file", source.into_part());
        let mut request = http.post("https://przyklad.example/upload").multipart(form);
        if let Some(token) = config.token() {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(UploadError::network)?;
        let status = response.status();
        if !status.is_success() {
            return Err(UploadError::http(status, format!("HTTP {}", status.as_u16()), retry_after(&response)));
        }
        check.completed()?;
        let url = response.text().await.map_err(UploadError::network)?;
        if !super::is_file_url(url.trim()) {
            return Err(UploadError::temporary("Brak poprawnego linku"));
        }
        Ok(Uploaded::link(url.trim()))
    }
}
```

Moduł nie zajmuje się postępem, anulowaniem, ponawianiem, limitem prędkości ani liczbą równoległych
uploadów. Robi to kolejka. Zwróć `UploadError::fatal` dla trwałego błędu, `UploadError::temporary` dla
niepewnego wyniku, `UploadError::rejected` dla jednoznacznej przejściowej odmowy lub `UploadError::http`
dla błędu HTTP. Kod 5xx po przekazaniu całego pliku nie wystarcza do automatycznej ponownej próby.

`Uploaded::link` oznacza link bez potwierdzenia integralności. Jeśli API zwraca sumy, użyj
`Checks::Sha256` lub `Checks::Sha256AndMd5`. Zachowaj wynik `check.completed()` zaraz po odebraniu
nagłówków, przed czytaniem odpowiedzi. Dla poprawnej odpowiedzi ustaw `verification` na wynik
`completed?.verify(&data)?`, gdzie `data` to obiekt JSON z metadanymi pliku.

Te metody są opcjonalne:

- `blocked_types()` — typy plików, których hosting nie przyjmuje, np.
  `BlockedTypes { extensions: &["exe", "doc*"], complete: true }` (gwiazdka: każde rozszerzenie o tym
  początku; `complete: false`, gdy dokumentacja podaje tylko przykłady). Kolejka odrzuca takie pliki
  przy dodawaniu, a ustawienia pokazują listę.
- `check(http, config)` — sprawdza klucz i zwraca krótki opis konta; włącza przycisk „Sprawdź konto”.
  Gdy API nie ma takiego żądania, `can_check()` zwraca `false` i przycisku nie ma.
- `delete(http, config, receipt)` — usuwa plik z serwera. `receipt` to to, co `upload` zwrócił w
  `Uploaded { url, receipt: Some(…), verification }`; jest zapisywany (zaszyfrowany) w historii i włącza tam
  przycisk usuwania.

## Testy

```
cargo test
```

Testy nie łączą się z internetem: silnik kolejki działa na podstawionym hostingu i prawdziwych plikach
tymczasowych, a moduły hostingów na lokalnym serwerze HTTP, który odpowiada w formacie prawdziwego API.
Testy wysyłające plik na prawdziwy serwer są domyślnie wyłączone:

```
cargo test -- --ignored gofile::tests::live --nocapture
cargo test -- --ignored litterbox::tests::live --nocapture
cargo test -- --ignored catbox::tests::live --nocapture
```

Test Gofile wysyła mały plik tekstowy i od razu go usuwa. Pliku wysłanego anonimowo na Catbox nie da się
usunąć, a plik na Litterbox znika po godzinie. Catbox rozpoznaje pliki po treści, więc test z tą samą treścią
dostaje link do pliku, który już tam leży, i nie dowodzi, że nowy plik został zapisany.

### Tryby pokazowe i zrzuty okna

Build debug ma kilka zmiennych do pracy nad wyglądem (`src/app/dev.rs`). Tryby pokazowe niczego
nie wysyłają ani nie zapisują:

| Zmienna | Działanie |
| --- | --- |
| `FSUPLOADER_DEMO=queue` | kolejka z przykładowymi plikami w różnych stanach |
| `FSUPLOADER_DEMO=history` | historia z kilku hostingów |
| `FSUPLOADER_DEMO=settings` | zakładka ustawień |
| `FSUPLOADER_DEMO=accounts` | ustawienia z przykładowymi kontami (działający i odrzucony klucz) |
| `FSUPLOADER_DEMO=menu` | otwarte menu wyboru hostingu |
| `FSUPLOADER_DEMO=upload` | prawdziwy upload plików z `FSUPLOADER_FILES` (rozdzielonych `;`) na hosting z `FSUPLOADER_HOST` — bez tej drugiej zmiennej nic nie wyśle |
| `FSUPLOADER_THEME=dark\|light` | wymusza motyw |
| `FSUPLOADER_SIZE=960x1290` | rozmiar okna |
| `FSUPLOADER_SNAPSHOT=plik.bmp` | zapisuje zrzut okna i kończy program (`FSUPLOADER_SNAPSHOT_MS` — po ilu ms) |

![Historia](docs/historia.png)

Interfejs wykorzystuje [Slint](https://slint.dev/) na warunkach [Slint Royalty-free 2.0](https://github.com/slint-ui/slint/blob/v1.19.1/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md).
Licencja biblioteki nie obejmuje kodu samego FSUploadera, który nie ma osobnej licencji.
