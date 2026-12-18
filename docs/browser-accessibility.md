# Browser accessibility on Linux Wayland

In the optional Linux browser build, assistive technology can read the built-in
browser controls and the **visible, selected local page** through AT-SPI, in the
same app accessibility tree. The address editor, toolbar buttons, tabs and close
buttons have names. Tabs report selection and include “loading” in their names
while loading; the toolbar also exposes a loading status. Tab/Shift+Tab traverse
chrome controls; use Enter/Space to activate a focused button or tab. The
existing Ctrl+L and Ctrl+Tab/Ctrl+Shift+Tab shortcuts remain available by default.

The page portion uses Chromium's computed accessibility tree (not agent
snapshots). It exposes main-document hierarchy, common roles, names, values,
selected/disabled/checked/expanded/required state and page focus. Page nodes
with supported actions can take focus, and buttons, links, checkboxes, radio
buttons and switches can be activated when enabled. Actions are scoped to the
current browser and document and cannot invoke Herdr commands or cross the
trusted browser chrome boundary. The page subtree is removed when the tab or
pane is hidden, closed, or loading a replacement document. Sites still receive
normal browser policy and sandboxing; an AT action is not an agent grant.

## Limits

- Local page content only. Paired and opt-in SSH browser routes are unchanged;
  their trusted chrome is accessible but their streamed pages are not.
- Main document only; no iframe contents, per-node hit testing or text geometry.
  Text fields expose readable text, but not caret/selection tracking or AT
  editing of page fields and sliders. Keyboard input remains available. Custom
  controls that require pointer sequences or browser user activation may not
  respond to semantic activation.
- The bridge refreshes on demand while a platform accessibility client is active.
  Updates may lag briefly; very deep/large trees are clipped or omitted. Values
  are Chromium's accessibility values, not a sanitized transcript. Treat AT-SPI
  clients as trusted local software. Custom chrome mods must label and wire their
  own controls; returning a `BrowserPage` includes the native page boundary.
- This is not a screen-reader compatibility or accessibility certification.

## Isolated fixture

Serve `tests/fixtures/browser-accessibility.html` from a loopback-only HTTP
server. In a new ADM session, launch a private browser-enabled binary with a
scratch `HERDR_APP_HOME` and core. Enable `org.a11y.Status.IsEnabled` on that
workspace's private session bus, then query its AT-SPI bus with a client using
`Accessible.GetRole`. The ADM 0.1 snapshot helper can omit AccessKit applications
because it calls the optional `GetRoleName` method. Open the fixture in a local pane:

1. Find the browser toolbar, address editor, tab list and selection in the app
   tree. Look for **Planet registration** as a heading, **Nickname** with the
   value `Aster`, an unchecked **Send updates**, and the disabled **Unavailable
   action**.
2. Activate **Register planet** using the accessibility action (not a coordinate
   click) and query the tree again for **Planet registered**. Focus **Nickname**
   using the platform API, or navigate there with Tab; check the focused object.
3. Activate **Next document** and look for **Registration complete**. Verify
   the original control objects are gone. Switch inner tabs, or hide/close the
   pane, and verify the old page disappears and its old action object cannot act.
4. With ADM keyboard input (or keyboard and an isolated screen reader), visit
   the tab strip, toolbar and page; check where focus goes when leaving the last
   page control. Test Enter/Space on the built-in chrome and its focus styling.

Deterministic Rust tests exercise projection, action eligibility, replacement
identity and stale/oversized replies without launching Chromium. Run with
`cargo test --locked --features browser browser::accessibility`
inside the workspace Nix shell.
