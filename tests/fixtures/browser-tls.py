#!/usr/bin/env python3
"""Loopback-only fixtures for docs/browser-tls-acceptance.md."""

import json
import socket
import ssl
import subprocess
import tempfile
from contextlib import ExitStack
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Event, Thread


class Page(BaseHTTPRequestHandler):
    def do_GET(self):
        print(f"GET {self.server.label} {self.path}", flush=True)
        body = b"<title>Owned TLS fixture</title><h1>Owned TLS fixture loaded</h1>"
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class Server(ThreadingHTTPServer):
    def get_request(self):
        connection, address = super().get_request()
        if self.tls is None:
            return connection, address
        try:
            connection = self.tls.wrap_socket(connection, server_side=True)
        except ssl.SSLError as error:
            connection.close()
            print(f"TLS rejected {self.label}: {error.reason}", flush=True)
            raise
        return connection, address


class ServerV6(Server):
    address_family = socket.AF_INET6


def main():
    with tempfile.TemporaryDirectory(prefix="herdr-tls-") as directory, ExitStack() as stack:
        cert = Path(directory) / "cert.pem"
        key = Path(directory) / "key.pem"
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
             "-subj", "/CN=localhost", "-addext",
             "subjectAltName=DNS:localhost,IP:127.0.0.1,IP:127.0.0.2,IP:::1",
             "-keyout", key, "-out", cert],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
        )
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(cert, key)
        urls = {}
        for label, bind, host, context in [
            ("localhost", "127.0.0.1", "localhost", tls),
            ("ipv4", "127.0.0.1", "127.0.0.1", tls),
            ("ipv6", "::1", "[::1]", tls),
            ("other", "127.0.0.2", "127.0.0.2", tls),
            ("http", "127.0.0.1", "127.0.0.1", None),
        ]:
            server_type = ServerV6 if bind == "::1" else Server
            server = stack.enter_context(server_type((bind, 0), Page))
            server.label = label
            server.tls = context
            Thread(target=server.serve_forever, daemon=True).start()
            stack.callback(server.shutdown)
            scheme = "https" if context else "http"
            urls[label] = f"{scheme}://{host}:{server.server_port}/{label}"
        print(json.dumps(urls), flush=True)
        Event().wait()


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
