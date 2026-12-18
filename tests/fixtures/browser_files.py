#!/usr/bin/env python3
"""Loopback-only fixture for the local browser upload/download UI."""

import base64
import json
import threading
from email.parser import BytesParser
from email.policy import default
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PAYLOAD = b"Herdr owned download fixture\n\x00\xff"
PAGE = b"""<!doctype html><title>Owned file fixture</title>
<style>body{font:24px sans-serif} p{margin:16px}</style>
<p><input aria-label="Single file" id="single" type="file"></p>
<p><input aria-label="Multiple files" id="multiple" type="file" multiple></p>
<p><a href="/download">Download fixture</a></p>
<p><a href="/stream">Slow download (cancel me)</a></p>
<p><a href="/interrupted">Interrupted download</a></p>
<p><output role="status"></output></p>
<script>
for (const input of document.querySelectorAll('input')) {
  input.addEventListener('cancel', () => document.querySelector('output').value = 'Canceled');
  input.addEventListener('change', async () => {
    const form = new FormData();
    for (const file of input.files) form.append('fixture', file);
    const reply = await fetch('/upload', {method: 'POST', body: form});
    document.querySelector('output').value = await reply.text();
  });
}
if (location.search === '?unsolicited') document.querySelector('input').click();
</script>
"""


class Fixture(BaseHTTPRequestHandler):
    def reply(self, body, content_type="text/plain"):
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/release":
            self.server.release.set()
            self.reply(b"released")
        elif self.path in ("/download", "/stream", "/interrupted"):
            more = self.path == "/stream"
            complete = self.path == "/download"
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Disposition", 'attachment; filename="fixture.txt"')
            self.send_header("Content-Length", str(len(PAYLOAD) * (1 if complete else 2)))
            self.end_headers()
            self.wfile.write(PAYLOAD)
            self.wfile.flush()
            print(json.dumps({"event": "sent", "path": self.path}), flush=True)
            if more:
                self.server.release.wait()
                try:
                    self.wfile.write(PAYLOAD)
                except (BrokenPipeError, ConnectionResetError):
                    pass  # Expected when the user cancels.
        else:
            self.reply(PAGE, "text/html; charset=utf-8")

    def do_POST(self):
        size = int(self.headers.get("Content-Length", 0))
        if self.path != "/upload" or not 0 < size <= 1024 * 1024:
            self.send_error(400)
            return
        kind = self.headers["Content-Type"]
        message = BytesParser(policy=default).parsebytes(
            f"Content-Type: {kind}\r\n\r\n".encode() + self.rfile.read(size)
        )
        files = [
            {
                "name": part.get_filename(),
                "base64": base64.b64encode(part.get_payload(decode=True)).decode(),
            }
            for part in message.iter_parts()
        ]
        print(json.dumps({"event": "uploaded", "files": files}), flush=True)
        self.reply(f"Uploaded {len(files)} file(s)".encode())


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.release = threading.Event()
        print(f"http://127.0.0.1:{server.server_port}", flush=True)
        server.serve_forever()
