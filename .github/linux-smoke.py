"""Run with xvfb-run on an isolated display. Only debug builds accept local host URLs."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from email.parser import BytesParser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread


def wait_for(check, process):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"FSUploader exited early: {process.returncode}")
        if result := check():
            return result
        time.sleep(0.1)
    raise TimeoutError(check.__name__)


def check_window(exe, env, settings):
    def visible_window():
        return subprocess.run(
            ["xdotool", "search", "--onlyvisible", "--name", "^FSUploader$"],
            capture_output=True, text=True, check=False,
        ).stdout.strip()

    def saved_theme():
        return json.loads(settings.read_text())["dark"]

    with subprocess.Popen([exe], env=env) as app:
        try:
            window = wait_for(visible_window, app)
            subprocess.run([exe], env=env, timeout=10, check=True)
            assert visible_window() == window
            subprocess.run(["xdotool", "mousemove", "--window", window, "932", "26", "click", "1"], check=True)
            wait_for(saved_theme, app)
            assert settings.stat().st_mode & 0o777 == 0o600
            print("Window visible, second launch forwarded, theme saved with mode 0600")
        finally:
            app.terminate()


def check_upload(exe, env, home):
    hosts = {"Catbox", "Litterbox"}
    payload = bytes(range(256)) * 24576 + b"end"
    sample = home / "two hosts.bin"
    sample.write_bytes(payload)
    received = []

    class Host(BaseHTTPRequestHandler):
        def do_POST(self):
            header = f"Content-Type: {self.headers['Content-Type']}\r\n\r\n".encode()
            body = self.rfile.read(int(self.headers["Content-Length"]))
            parts = BytesParser().parsebytes(header + body).get_payload()
            files = [part.get_payload(decode=True) for part in parts if part.get_filename() == sample.name]
            received.append((self.path[1:], files))
            self.send_response(200)
            self.end_headers()
            self.wfile.write(f"https://example.test{self.path}/sample.bin".encode())

    def both_links_saved():
        history = home / "data/fsuploader/history.jsonl"
        if history.exists():
            lines = history.read_text().splitlines()
            if len(lines) >= 2:
                return [json.loads(line) for line in lines]

    with ThreadingHTTPServer(("127.0.0.1", 0), Host) as server:
        for host in hosts:
            env[f"FSUPLOADER_{host.upper()}_URL"] = f"http://127.0.0.1:{server.server_port}/{host}"
        Thread(target=server.serve_forever, daemon=True).start()
        with subprocess.Popen([exe, sample], env=env) as app:
            try:
                rows = wait_for(both_links_saved, app)
            finally:
                app.terminate()
                server.shutdown()
    assert len(received) == len(rows) == 2
    assert {host for host, _ in received} == {row["host"] for row in rows} == hosts
    assert all(files == [payload] for _, files in received)
    assert all(row["size"] == len(payload) and row["name"] == sample.name for row in rows)
    print(f"Two local uploads, two history entries, {len(payload)} bytes each, SHA-256: {hashlib.sha256(payload).hexdigest()}")


if __name__ == "__main__":
    exe = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory() as directory:
        home = Path(directory)
        env = dict(os.environ, HOME=directory, XDG_CONFIG_HOME=f"{home}/config", XDG_DATA_HOME=f"{home}/data",
                   XDG_CACHE_HOME=f"{home}/cache", XDG_RUNTIME_DIR=directory, SLINT_SCALE_FACTOR="1",
                   HTTPS_PROXY="http://127.0.0.1:1", NO_PROXY="127.0.0.1")
        settings = home / "config/fsuploader/settings.json"
        settings.parent.mkdir(parents=True)
        settings.write_text(json.dumps({"dark": False, "language": "en", "selected_hosts": ["Catbox", "Litterbox"]}))
        if sys.argv[2:] == ["--mock-upload"]:
            assert b"FSUPLOADER_CATBOX_URL" in exe.read_bytes(), "Local uploads require a debug build"
            check_upload(exe, env, home)
        else:
            check_window(exe, env, settings)
