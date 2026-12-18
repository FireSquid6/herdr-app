#!/usr/bin/env python3
"""Owned loopback-only HTTP fixture; no accounts, credentials, or browser IPC."""
import argparse
from functools import partial
from http.cookies import SimpleCookie
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


class Fixture(SimpleHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/auth/start':
            self.send_response(302)
            self.send_header('Location', '/auth/redirect')
            self.end_headers()
        elif self.path == '/auth/redirect':
            self.send_response(302)
            self.send_header('Location', '/auth-finish.html')
            self.send_header('Set-Cookie', 'herdr_fixture=complete; Path=/; HttpOnly; SameSite=Lax')
            self.end_headers()
        elif self.path == '/auth/cookie':
            cookie = SimpleCookie(self.headers.get('Cookie', '')).get('herdr_fixture')
            data = b'shared' if cookie and cookie.value == 'complete' else b'isolated'
            self.send_response(200)
            self.send_header('Cache-Control', 'no-store')
            self.send_header('Content-Type', 'text/plain')
            self.send_header('Content-Length', str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        else:
            super().do_GET()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--port', type=int, default=0)
    args = parser.parse_args()
    with ThreadingHTTPServer(('127.0.0.1', args.port), partial(Fixture, directory=Path(__file__).parent)) as server:
        print(f'http://127.0.0.1:{server.server_port}', flush=True)
        server.serve_forever()
