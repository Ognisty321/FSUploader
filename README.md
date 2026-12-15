<div align="center">

<img src="docs/icon.png" width="64" alt="FSUploader icon">

# FSUploader

Drop a file once, upload it to several hosts, and copy all the links in one click.

[**Windows x64**](https://github.com/Ognisty321/FSUploader/releases/latest/download/FSUploader-Windows-x64.exe) · **Linux x64:** [**.deb**](https://github.com/Ognisty321/FSUploader/releases/latest/download/FSUploader-Linux-amd64.deb) / [**.tar.gz**](https://github.com/Ognisty321/FSUploader/releases/latest/download/FSUploader-Linux-x86_64.tar.gz)

[Releases & checksums](https://github.com/Ognisty321/FSUploader/releases) · [Polski](README.pl.md)

</div>

![Dark theme: three files queued for Catbox and Litterbox, with separate progress and speed for each upload](docs/queue-en.png)

- **Windows:** Run the `.exe` directly.
- **Ubuntu / Debian:** From your downloads folder, run `sudo apt install ./FSUploader-Linux-amd64.deb`.
- **Other Linux desktops** (x86-64, glibc 2.35+): Extract the archive and run `./fsuploader`. X11 and XWayland require `libxkbcommon-x11`.

Choose one or more hosts under **Upload to**, then drop files or folders into the window. To paste a screenshot, press <kbd>Ctrl</kbd> + <kbd>V</kbd>.

## Supported hosts

| Host | Account | Details |
| :--- | :--- | :--- |
| [BuzzHeavier](https://buzzheavier.com/) | Optional | Storage region, folders and notes |
| [Catbox](https://catbox.moe/) | Optional | Up to 200 MB per file |
| [Gofile](https://gofile.io/) | Optional | Guest uploads or a folder in your account |
| [Litterbox](https://litterbox.catbox.moe/) | None | Links expire after 1, 12, 24 or 72 hours |
| [Pixeldrain](https://pixeldrain.com/) | API key required | File size limit depends on your plan |

## Manage uploads and links

- **Queue:** Set speed and parallel upload limits. If one host asks you to wait, other hosts can keep uploading.
- **Verification:** Check file sizes or checksums. On Catbox and Litterbox, you can verify a link again without re-uploading. Full SHA-256 verification downloads the file again.
- **History:** Search by name, link or host. Copy selected links as plain text, Markdown, BBCode or HTML.

![Light theme: two links for Night train.mp4 selected in the local upload history](docs/history-en.png)

Switch between English and Polish in [Settings](docs/settings-en.png). Both light and dark themes are available.

**Build from source:** Run `cargo build --release --locked` with Rust 1.95+ on Windows or Linux. [Prerequisites (PL)](README.pl.md#budowanie)

<a href="https://slint.dev/"><img src="docs/made-with-slint.png" width="106" alt="Made with Slint"></a>
