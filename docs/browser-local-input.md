# Local browser input (#16, #18)

On Linux Wayland the trusted address editor keeps its GPUI text input. A local CEF
viewport registers a different input handler with its own focus. Wayland applies
IME updates at `done`; preedit offsets are converted from UTF-8 bytes to UTF-16.
Blink replaces the actual live page selection when text is composed or committed.
Candidate placement uses CEF character rectangles when supplied during composition;
CEF does not expose a general caret rectangle or surrounding-text snapshot through
this adapter. Neither the page nor the address editor publishes surrounding text
to Wayland, and IME delete-surrounding/reconversion is not supported. Explicit
Herdr key bindings still run before ordinary page key handling.

Browser mouse buttons are captured in the app window until their release. Motion
and release over a neighboring pane still go to the original page, as long as
the page retains input ownership. Escape, focus/visibility loss, resize, closing
a page and navigation cancel local gestures. A CEF content drag can leave and
reenter its original viewport, but only that page can receive its drop. This
is not OS drag export, cross-tab/page transfer, a tab-strip drag, or agent drag.
Desktop/file drops do not create a CEF file payload; file drags stay denied.
Paired and SSH tabs forward input to an isolated local worker, not through
this Wayland composition or pointer-capture path.

## Isolated check

Serve `tests/fixtures/browser-input.html` on IPv4 loopback with a `/report`
endpoint that records JSON posted by the page. In a private ADM workspace with
a scratch app/core, open a terminal and split a browser to its right:

- Select the fixture textarea value. Send a native Wayland preedit, update it,
  cancel it and start again; commit non-ASCII text including a non-BMP character.
  Check the fixture's `composition*`/`input` reports and final value. Repeat in the
  address editor (use a screenshot or an owned navigation URL for the result).
  Switch focus during composition; the new target should not receive the old
  preedit. Check the address shortcut still focuses the address editor.
- Drag across the selectable paragraph and release over the terminal. The page
  should see the release and subsequent terminal clicks should still work. Drag
  **Drag me** over **Drop here** using separate press, motion and release events
  (wait for `dragstart` before ending the gesture); expect the owned payload and
  zero files. Repeat, but release outside the page or press Escape: no new drop.
- A generic Unicode paste or an ADM `type` command alone is not evidence of IME
  composition. Use a compositor with text-input-v3 and a private input method
  fixture; results there are not acceptance on other compositors, real keyboards,
  hardware, or remote browser routes.
