# Local browser files

**Uploads.** Click a file input (or focus and activate it with Enter or Space)
in the embedded local browser. The system chooser says **Upload from this
computer**. Only the files explicitly selected in that chooser are returned to
that one page request. Single-file and multiple-file inputs are supported;
folder selection and external file drops are not. The system chooser does not
apply the page's optional `accept` filter; the page still validates its files.

**Downloads.** Activate a download link in a local browser page and select a
new destination in **Save File**. The suggested name is only a hint, not a path.
See progress and **Cancel download** in the source tab's Herdr UI. A tab switch
does not stop a download that was already approved; return to the source tab to
see its state. A partial download is staged privately beside the destination.
Herdr publishes completed files without replacing existing files (even if the
system dialog offers to replace one). Save to a local directory that supports
hard links. Herdr never opens the downloaded file automatically.

Dismissing the chooser does nothing. Switching away from or closing the source
tab abandons any open chooser; leaving the source document also invalidates its
upload chooser. If the system dialog remains visible after abandonment, dismiss
it: a late result has no effect. Closing the source tab, pane or app cancels
unfinished downloads and cleans up their partial files on normal teardown;
an abrupt process kill can leave a hidden `.herdr-download-*` directory behind.
Interrupted downloads are not resumable. Already saved files are not removed.

The native Wayland app needs an available desktop FileChooser portal. A new
prompt needs a recent human mouse or keyboard activation in the visible source
tab. Delayed or background requests may be denied. Website-driven Save file
pickers and the browser's default unattended saving path are not enabled. This
is separate from the existing approved agent upload API. Neither a paired
worker nor an opted-in SSH worker can open these choosers or transfer files to
the GUI machine.

## Reproduce in an isolated desktop

Build the browser-enabled app, copy its build artifact to a private location,
and launch it in an ADM session with a scratch app home and core, using the
normal sandboxed CEF runtime. Start `python3 tests/fixtures/browser_files.py`
from the app repo; it prints its loopback URL. Use only temporary source and
destination directories. Start the FileChooser portal and a compatible backend
on the ADM session's private D-Bus if it has no portal.

- Open the fixture, pick a temporary file in the first input and multiple files
  in the second. Verify the fixture's `uploaded` records contain exactly the
  selected filenames and base64 bytes. Cancel another selection and check for
  no new upload. Open `/?unsolicited` to exercise a scripted picker without
  human activation. Close a tab via scratch app IPC with its chooser open;
  accepting the late native dialog must not upload or affect another tab.
- Click **Download fixture**, choose a new path, and compare the saved bytes
  with `PAYLOAD` in the fixture. Cancel the Save File dialog, and try saving to
  an existing file; verify no new file and no overwritten bytes, respectively.
- **Slow download (cancel me)** holds the connection after its first chunk.
  Once Herdr shows progress, cancel from Herdr (or close the tab via scratch
  IPC). Request `/release` from the loopback fixture when done; verify no final
  file or hidden staging directory remains. **Interrupted download** closes the
  response short of its advertised size: verify the interruption and cleanup.
