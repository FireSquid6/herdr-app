# DevTools for local browser tabs

Click **‹/›** in the browser toolbar, or choose **browser.devtools** in the
command palette. The docked panel identifies the workspace, selected browser
tab, and URL. DevTools has three read-only panels:

- **Elements** lists main-document elements. Click a row or use **↑/↓** to
  see a fixed set of computed CSS properties. **Refresh** or **R** takes a new
  DOM snapshot after changes. The snapshot is limited to eight levels and 200
  elements; oversized replies are rejected. The panel does not traverse iframe
  documents or shadow trees and cannot edit or highlight page content.
- **Console** shows bounded, redacted console messages and exceptions. It is
  not a JavaScript prompt.
- **Network** shows requests captured while attached, with method, path and
  status/failure when available. It omits query strings, headers and bodies.

**1–3** switches panels. **Close** or **Esc** dismisses DevTools and returns
focus to the page when the panel owned focus. Opening focuses DevTools but does
not switch panes or workspaces. Clicking the page lets you interact with it
while DevTools stays open. Selecting another browser tab, hiding the pane
(including changing workspaces), replacing its document, or closing the
page/pane dismisses DevTools. Reopen explicitly; it never follows a tab.
Nothing is persisted.

Trusted chrome can invoke `browser.devtools {pane?, tab?}`. The pane must
already be focused and shown, and `tab`, when passed, must still be selected.
The command returns no page data and does not create a browser or connect to a
worker. Browser-free builds and paired and opted-in SSH targets cannot use it.

This is not the Chromium frontend: this CEF release does not support windowless
`ShowDevTools`. The native panel issues fixed read-only DOM/style queries and
observes diagnostics through the selected browser's in-process CEF protocol.
No port or other debug listener is opened. Websites cannot invoke the command,
protocol messages are not exposed to mods, and the inspector does not extend
agent grants. Diagnostics subscriptions coexist with approved agent sessions;
closing one observer does not disable the other's console/network capture.

## Isolated acceptance recipe

In a private ADM session with private app home and core, serve
`tests/fixtures/browser-devtools` on owned HTTP loopback:

1. Open `one.html` and click **‹/›**. Select `<h1 id="first-heading">` in
   Elements and check its computed color `rgb(10, 80, 40)`. Click **Add a live
   DOM marker** in the page; refresh Elements and look for
   `data-inspection="fixture-one-live"`. Verify Console shows the fixture
   message and Network shows GET `two.html` without the query string.
2. Open `two.html` in a second browser tab. Open DevTools and verify Elements
   shows `data-inspection="fixture-two-only"`, not the first fixture. Switch
   tabs, reopen the first inspector, navigate using its fixture link and verify
   the inspector closes rather than showing stale data. Closing the selected
   tab with DevTools open should also remove the panel.
3. Open a browser pane in another local workspace and keep it in the background.
   `herdr-app do browser.devtools '{"pane":"BACKGROUND_PANE"}'` must fail; an
   explicit stale inner tab ID must also fail. Switching workspaces dismisses
   an open panel. Quit the isolated app and check for orderly CEF shutdown.
