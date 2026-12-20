# Browser TLS error acceptance (#10)

Use the browser-enabled Linux app in an isolated ADM workspace, with a private
home, app home, XDG directories and core socket/session. Use the normal CEF
runtime and sandbox. Do not import certificates or change host trust.

1. Run `python3 tests/fixtures/browser-tls.py` inside that workspace and save its
   stdout. The first line gives the ready URLs on ephemeral ports. The fixture
   presents a new, self-signed certificate with matching names/IPs so the
   failure is lack of trust, not a hostname mismatch.
2. Open each HTTPS URL in a Herdr Browser pane. For `localhost`, `127.0.0.1`,
   and `[::1]`, wait for the trusted toolbar to say HTTPS was blocked and
   explain how to fix or explicitly trust your own development certificate.
   For `127.0.0.2` (an address outside the three exact hosts, still hosted on
   the local fixture), expect HTTPS to be blocked with ordinary site guidance.
   The page must not show the fixture document or offer a bypass. If Chromium
   displays an Advanced section, open it and verify there is no Proceed link.
   The fixture log must show rejected handshakes and no HTTPS `GET` for those URLs.
3. Navigate the same pane to the `http` URL. Expect the TLS error to clear and
   `Owned TLS fixture loaded` to appear, with a corresponding HTTP `GET`.
4. Save the logs/screenshots, then destroy only the test ADM workspace.

For paired and SSH routes, check that certificate errors name the destination
and identify local TLS validation. The remote Core forwards TCP bytes, not
trust settings. The tab must never retry over a direct connection.
