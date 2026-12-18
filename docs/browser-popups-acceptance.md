# Local browser popups: private acceptance

Use the browser-enabled Linux app inside a newly created ADM workspace, with
private HOME, `HERDR_APP_HOME`, XDG paths and a dedicated core socket. Keep
Chromium's sandbox enabled. Serve `tests/fixtures/browser-popups/` only on a
loopback address, for example with `python3 -m http.server --bind 127.0.0.1
8765 --directory tests/fixtures/browser-popups`. Use that server in the private
settings and open `/index.html` in a local browser pane. Do not grant browser
agent access or use third-party services for this test.

Observe `herdr-app ls` against the private app socket: the same pane must keep
its original tab ID and native browser ID, and `browser_state.selected_tab`,
`tabs[].title`, and `tabs[].browser_id` expose selection and document results.

1. Wait for **Owned opener: ready**. The load-time unsolicited popup must not
   appear and the fixture server must not receive `?unsolicited`.
2. Middle-click and Ctrl-click the first link. Each must load a new background
   page without changing the selected tab or its native browser ID. Select a
   child and check `opener=false`. Switch back to the opener.
3. Click the `target="_blank"` link normally. It must load in the foreground in
   the same pane and say `opener=false` (Chromium's implicit `noopener`). Use
   the strip to close it and return to the opener.
4. Click **Open scripted popup**. It must load in the foreground, report
   `opener=true`, and accept typing into its input. Click **Send result and
   close**. The popup must disappear; the original page must display
   `owned-result`. **Check Script WindowProxy.closed** must report `closed=true`.
5. Click **Try external protocol**. No browser tab or external app should open.
6. Close the containing pane/workspace with a live popup. All native pages must
   close without being recreated elsewhere. Paired and SSH views are out of
   scope: never reroute their in-page requests to this machine.

The fixture sends only web `postMessage` data between pages, not commands to
Herdr. On another origin, Chromium's same-origin, `noopener`, and opener
isolation rules still apply. A restored tab can restore its URL, not a live
opener or renderer. The native gate is deliberately fail-closed if the source
becomes invalid or changes while a request is pending.

## Recorded checks

The private ADM run used a copied browser-enabled binary (SHA-256
`777fcb071ddc311ed022b6642f35f1b76cf07eaecb52f7b727efb01136244467`). Real
pointer input opened two loaded background tabs (middle and Ctrl-click) without
changing the source selection or browser ID. The `_blank` link opened in front
with no opener. The scripted popup opened in front, accepted typing, posted
`owned-result`, and closed back to the same native opener; its WindowProxy then
reported `closed=true`. Neither the unsolicited page nor an external protocol
opened. Closing a pane with a live popup produced two CEF close callbacks;
app shutdown completed before the private core and ADM session were removed.

The browser-enabled Cargo `popup` filter passed seven tests, including the URL,
disposition, and stale-source checks. Pending-source races were covered by the
owner checks, not forced through real desktop input. Remote workers were not
exercised by this local run.
