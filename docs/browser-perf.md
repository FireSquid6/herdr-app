# Browser performance baseline (#22) and prototype gate (#23)

**Historical results.** The remote runs below used the old H.264 path. The
current viewer runs CEF locally with a TCP tunnel; the codec, remote worker
launcher and video-specific counters are gone. Use the original revision for
comparisons. These measurements do not describe current tunnel performance.

## Reproduce the workload

Use a non-root Linux machine, an owned ADM session (native Wayland), and private
HOME, `HERDR_APP_HOME`, XDG config/state/data/cache/runtime directories and
`HC_SESSION`/`HC_SOCKET`. Never reuse the real app or Core. Build the browser
feature with the root Nix dev shell and the launcher profile (`--locked --features
browser`, `CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_OPT_LEVEL=1`). A clean
checkout needs its pinned Ghostty submodule. Use Cargo's JSON executable artifact
to copy a private executable while the build lock is held. Keep its FFmpeg codec
helper build output available. Use the staged CEF runtime and a nonempty
`CHROME_DEVEL_SANDBOX` pointing to the installed, root-owned setuid helper. Do
not stage a sibling `chrome-sandbox` or set bypass switches.

1. In the private viewer app home set `settings.json` to
   `{"telemetry":false,"updates":"off","browser_url":"about:blank","core":"/absolute/private-or-matching/herdr-core"}`
   and `shared.json` to `{"frame.welcomed":"skip"}`. Start an owned Core with
   `herdr-core serve` and start the app with `adm exec` using the matching
   socket. Set `HERDR_BROWSER_PERF=1` and capture ADM's `apps.log` while the app
   runs. Leave `DISPLAY` unset. For software Vulkan, point `VK_DRIVER_FILES`
   to the Nix Mesa lavapipe ICD; do not infer GPU acceleration from Vulkan alone.
   Wait for `adm wait-window` and a successful `herdr-app ls` before proceeding.
2. For loopback remote, start a second owned Core with a **short** writable
   temporary parent (this run used `/tmp`; Core creates its own random private
   `hc-browser-*` directories). Supply `HERDR_BROWSER_WORKER` pointing to a
   private `exec` wrapper around the feature binary with the CEF library and
   sandbox environment; set `HERDR_BROWSER_PERF=1` and append worker stderr to
   a private file (Core discards worker stderr by default). The wrapper must
   preserve Core's worker mode and TMPDIR; write nothing into protocol stdout.
   Pair the two scratch cores on a loopback test relay through `network new`,
   `invite --no-admin` and `join` over stdin; don't log the invitation or claim
   token. This run used the Core `tests/network/self_hosted.rs` helper and its
   pinned PQ TLS server (build recipe in the retained raw bundle). For SSH use
   independent scratch cores and a rootless loopback-only server, test-only keys
   and pinned host key, no forwarding, `HERDR_BROWSER_SSH=1` on the destination
   and normal `machine add --session` routing. Do not benchmark an SSH alias
   shadowing the same paired endpoint as if it were the paired route.
3. Create a scratch workspace using `herdr-app do space.new`; pass a connected
   scratch machine's name for the remote workspace. `ls` reports the qualified
   workspace ID. Review the fixture input coordinate in ADM before using
   `--input`; it was `(305,208)` at 1280×720 in the recorded layout. For optional
   terminal timing, start an owned scratch terminal running
   `awk '{print "ack:" $0; fflush()}'`; pass its Core CLI and ID. The script
   starts and stops its own HTTP fixture. Do not point it at a real session.

```sh
# From the app checkout, with private HERDR_APP_HOME, HC_SESSION and HC_SOCKET.
python3 scripts/browser_perf.py --app "$APP" --adm "$ADM" --space "$SPACE" \
  --root viewer="$APP_PID" --root viewer_core="$CORE_PID" \
  --log viewer="$ADM_DIR/apps.log" --screenshot "$EVIDENCE/page.png" \
  --input 305 208 --terminal "$CORE" "$ECHO_TERMINAL" --seconds 60 --tabs 7 \
  > "$EVIDENCE/samples.jsonl" 2> "$EVIDENCE/fixture.log"
# For remote, also pass --remote --root destination="$DEST_CORE_PID"
# and --log worker="$WORKER_LOG" (optional --root relay=PID or sshd=PID).
python3 scripts/browser_perf_summary.py "$EVIDENCE/samples.jsonl" \
  --log viewer="$ADM_DIR/apps.log" > "$EVIDENCE/summary.json"
# For remote, also pass the identical --log worker="$WORKER_LOG".
```

Preserve the logs **byte-for-byte** for replay (samples contain byte offsets).
Quit the app normally, wait for CEF close, save the ADM logs, destroy only this
ADM workspace, and stop only the two scratch cores and owned test transports.
Check recorded worker PIDs/profile paths and the scratch sockets after teardown.

## What the numbers mean

- **Local:** one full BGRA copy in `Mailbox::publish`; replacing an unread
  latest frame increments `replaced`. `local_ready` spans callback copy start
  to consuming the current-sized frame on the app tick. `install` transfers
  the `Vec` into `RenderImage`, replaces the previous atlas image and notifies
  the page. `gpui_paint` is the first successful `Window::paint_image` call per
  image: it includes atlas staging on a miss, not the later `queue.write_texture`
  flush, GPU completion, compositor presentation or monitor latency. For the
  unclipped fixture the visible screenshot corroborates real presentation, not
  one hardware upload per successful call. WGPU stages another CPU-side copy.
- **Remote:** worker `copy` and `encode`, app `exchange`, `decode`, then the
  same `install`/`gpui_paint` path. `encode` includes helper IPC and base64;
  `decode` includes base64, helper IPC and BGRA readback, excluding decoder
  creation. `exchange` is end-to-end Core RPC turnaround, not ping: a frame
  reply includes worker work and serialized payload. A no-frame reply is the
  closest measured control/transport RTT proxy; it still includes worker work.
  Do not subtract separately sampled percentiles or sum them as a latency budget.
- Per-process stage timestamps use independent monotonic epochs. Only compare
  deltas within a process. Single-pane paint gaps characterize submitted-frame
  cadence; with multiple panes the summarized gaps pool panes, not per-pane FPS.
  PSS is summed across each sampled `/proc` process tree (not GPU memory).
  CPU is the sum of matching PID/incarnation user+system tick deltas; short-lived
  or inaccessible processes may be missing. One CPU core is 1.0. Browser input
  timing is ADM click/type through title observation, not pixel latency.
  Terminal timing includes CLI input and polling for the owned program's reply.
- Frame logs are opt-in and synchronous; write overhead perturbs samples. A few
  concurrent worker stderr writes interleaved; the summarizer counts rejected
  lines. Direct viewer and destination tree samples are from **one shared host**,
  not two independently measured machines.

## Recorded results

One warm, browser-enabled dev build (117 s; no cold-build comparison), app
snapshot `25db26f` plus the timing probes, Core `f548a111`. The private app
executable SHA-256 was `e0c2f0d8b6812fc9f5e3b1fcc18162fb063119bf312a4861f0fb7d6926014ac6`.
Linux 6.18.64, i7-13700KF, RTX 5070 / 620.70.06, CEF 156.0.26 / Chromium
156.0.8078.88, ADM 0.1.0 headless Sway, 1280×720 at scale 1. GPUI used Nix
Mesa 26.3.1 lavapipe; remote FFmpeg reported `h264_nvenc (cuda)` on the
worker and `h264 (cuda)` on the viewer. That codec acceleration does not
accelerate local CEF-to-GPUI presentation. The viewer was reused across runs
(SSH, paired, then local, after a local pilot); retained caches make absolute
PSS across modes non-equivalent. This is one host, not a controlled clean
hardware-vs-software compositor comparison.

### Sustained single pane (60 s; 1002×530)

Each frame is 2,124,240 BGRA bytes. Local accepted 1,800 copies and submitted
1,800 unique images (~30/s, the CEF OSR cap), moving 3.82 GB through the
mailbox (~64 MB/s) before GPUI's separate atlas staging. No mailbox replacements
in this sampled window. Paired submitted 1,800 images; SSH submitted 1,792.
Paired and SSH carried 6.20 MB and 6.18 MB of base64 frame payload respectively
(~0.83 Mbit/s each); that excludes envelopes and transport overhead.

| Stage, p50 / p95 (ms) | Local | Paired loopback | SSH loopback |
| --- | ---: | ---: | ---: |
| CEF mailbox copy | 0.271 / 0.448 | 0.378 / 0.486 | 0.193 / 0.449 |
| Copy start to accepted app tick | 8.132 / 15.095 | — | — |
| Worker encode | — | 3.186 / 3.685 | 2.431 / 3.455 |
| Frame Exchange RPC | — | 4.292 / 5.308 | 3.457 / 4.763 |
| No-frame Exchange RPC | — | 0.747 / 0.920 | 0.606 / 0.811 |
| Viewer decode | — | 2.916 / 3.379 | 2.694 / 3.236 |
| Viewer image install | 0.010 / 0.013 | 0.011 / 0.014 | 0.010 / 0.013 |
| First GPUI paint call | 0.211 / 0.454 | 0.364 / 0.508 | 0.185 / 0.465 |
| First GPUI paint gap | 32.24 / 48.47 | 32.23 / 48.21 | 32.19 / 48.21 |

One synthetic ADM input-to-title probe per mode: 126 ms local, 207 ms
paired, 190 ms SSH. The owned terminal command-to-echo probe measured 206 ms
local and 207 ms paired while one browser pane was open; SSH terminal echo
was not sampled. These are CLI-inclusive single probes, not tails or proof of
response under heavy CPU/network load. Paired fresh tabs took 549 ms median
(six single sequential opens), SSH 566 ms, local 119 ms. The paired and SSH
switch-back samples checked selected identity/previous upload; the final local
sample waited for a fresh upload (57 ms, one sample).

### Scaling and cleanup

Numbers are median summed PSS in MiB / observed mean CPU cores (lower bound).
First two roles exclude the viewer Core (under 20 MiB and 0.04 cores), test relay
(about 10 MiB, ≤0.002 cores) and test `sshd` (about 9 MiB, ≤0.012 cores).

| Mode and tree | One visible | Seven loaded, one visible (24 s) | Eight loaded, two visible (12 s) | After close |
| --- | ---: | ---: | ---: | ---: |
| Local app + CEF | 582 / 0.661 | 848 / 0.704 | 736 / 1.355 | 568 / 0.048 |
| Paired viewer | 612 / 0.671 | 1174 / 0.716 | 1268 / 1.361 | 550 / 0.034 |
| Paired destination | 382 / 0.189 | 2040 / 0.689 | 2294 / 0.420 | 20 / 0.016 |
| SSH viewer | 588 / 0.658 | 1208 / 0.708 | 1297 / 1.357 | not sampled |
| SSH destination | 383 / 0.155 | 2105 / 0.634 | 2373 / 0.460 | not sampled |

- All six inactive local tabs had unchanged copy and upload counts through the
  24 s sample. All six inactive remote tabs had unchanged viewer uploads. But
  in the first ~5 s, each hidden paired worker still copied 167–172 frames
  without encoding; in the final ~4 s, only the visible worker copied and
  encoded. SSH showed the same pattern. `Viewer` sends its hidden maintenance
  poll after 20 s; Core leases last 60 s. This makes visibility propagation and
  retained worker memory higher-impact remote follow-ups than local acceleration.
- The paired and local workloads passed three close/reopen cycles. The SSH run
  sustained all eight sessions in the split phase, but attempting an immediate
  reopen after closing both panes received `browser session limit reached`.
  Core caps Browser at eight live sessions, including temporary discovery; the
  cap can still be occupied while asynchronous close drains. No SSH immediate
  reopen success is claimed. The runner now waits for owned destination worker
  processes to exit between close/reopen cycles instead of racing the cap.
- Both scratch cores stopped, ADM was destroyed, and the local CEF engine logged
  clean shutdown. None of 245 sampled process incarnations or the 19 recorded
  worker temp paths remained. The app left an inert private socket file, removed
  after exit. The local profile was persistent by design within the scratch home,
  not evidence of a leak. The sandbox helper stayed enabled; a paired process
  sample included `NoNewPrivs=1` and `Seccomp=2` zygote descendants, not a full
  Chromium sandbox audit.

### #23: defer the accelerated local prototype

The measured local copy and first GPUI staging call are each under 0.5 ms at
p95 in the sustained workload, versus 15.1 ms p95 callback-to-consume and
~30 images/s at the configured CEF cap. This does **not** isolate GPU or
compositor time, but does not show a local presentation bottleneck warranting
native buffer import. Keep the CPU path and existing platform patches. Before
reopening the gate, measure atlas flush/submission and actual Wayland presentation
on a hardware-backed display at the affected viewport/scale, and compare with
mailbox wait. Prototype only if that identifies a material upload/presentation
bottleneck; any prototype then needs actual readback plus fence, resize,
hide/close and memory-lifetime checks.

For remote, measure prompt hide on tab switch and worker memory/release at the
cap first, then repeat with separate viewer/destination hosts and controlled RTT.
Don't treat loopback results as evidence for a WAN, software/VA-API encoding,
hardware GPUI presentation, high-DPI/4K workloads, or hours-long soak. `#23`
adds no accelerated code or production claim.

### Measurement receipts

The numeric summaries are checked in for [local](browser-perf/local-summary.json),
[paired](browser-perf/paired-summary.json), and [SSH](browser-perf/ssh-summary.json).
The raw logs and screenshots are retained separately on the test machine in
`browser-perf-raw.tar.gz`
(SHA-256 `f00f4599979772e4d0000ef6112510b771baf2acba64c5ebc0cbb244fc3c8074`).
Contains original logs and `/proc` samples, screenshots reviewed in ADM,
summary JSON, warm build log, cleanup receipt and loopback test-relay builder.
Replay with e.g. `python3 scripts/browser_perf_summary.py paired.jsonl --log
viewer=apps.log --log worker=worker.log` from the unpacked bundle (use the
absolute script path if outside the repo). `local2.jsonl` needs only viewer;
`ssh3.jsonl` needs both. No keys, invitation or claim tokens are in the bundle.
