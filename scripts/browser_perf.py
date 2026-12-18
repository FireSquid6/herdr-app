#!/usr/bin/env python3
"""Drive a scratch Herdr app in ADM against an owned loopback fixture (Linux)."""
import argparse
from contextlib import contextmanager
import functools
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import threading
import time


def call(*argv):
    return subprocess.check_output(argv, text=True, timeout=30)


def until(check):
    deadline = time.monotonic() + 30
    while (result := check()) is None:
        if time.monotonic() >= deadline:
            raise TimeoutError("workload did not reach the expected application state")
        time.sleep(0.05)
    return result


def descendants(root):
    pids = {root}
    pending = [root]
    while pending:
        for thread in Path(f"/proc/{pending.pop()}/task").glob("*/children"):
            try:
                children = set(map(int, thread.read_text().split())) - pids
            except FileNotFoundError:
                continue
            pids.update(children)
            pending.extend(children)
    return pids


def process_sample(root):
    sample = {}
    for pid in sorted(descendants(root)):
        try:
            stat = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
            with Path(f"/proc/{pid}/smaps_rollup").open() as memory:
                pss = next(line for line in memory if line.startswith("Pss:")).split()[1]
        except (FileNotFoundError, ProcessLookupError, PermissionError, StopIteration):
            continue
        # Fields 14/15 and 22, relative to field 3 after splitting off comm.
        user_ticks, system_ticks = map(int, stat[11:13])
        incarnation = stat[19]
        sample[f"{pid}:{incarnation}"] = [user_ticks + system_ticks, int(pss)]
    return sample


@contextmanager
def fixture():
    directory = Path(__file__).resolve().parents[1] / "tests/fixtures/browser-perf"
    handler = functools.partial(SimpleHTTPRequestHandler, directory=str(directory))
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/index.html"
        finally:
            server.shutdown()
            thread.join()


class Run:
    def __init__(self, args, url):
        self.args, self.url = args, url
        self.roots = dict((role, int(pid)) for role, pid in
                          (root.split("=", 1) for root in args.root))
        self.logs = dict(log.split("=", 1) for log in args.log)
        self.panes = []

    def verify_viewer(self):
        viewer = self.roots.get("viewer")
        windows = json.loads(call("adm", "windows", self.args.adm))
        if not viewer or not any(window["pid"] == viewer for window in windows):
            raise RuntimeError("--root viewer must be the app window in the owned ADM session")
        if Path(f"/proc/{viewer}/exe").readlink() != self.args.app.resolve():
            raise RuntimeError("--app and the isolated viewer executable differ")
        environment = Path(f"/proc/{viewer}/environ").read_bytes().split(b"\0")
        keys = ["HERDR_APP_HOME"]
        if self.args.terminal:
            keys += ["HC_SOCKET", "HC_SESSION"]
        for key in keys:
            if os.fsencode(f"{key}={os.environ[key]}") not in environment:
                raise RuntimeError(f"{key} does not match the isolated viewer")

    def event(self, phase, **data):
        print(json.dumps({"phase": phase, "monotonic_ns": time.monotonic_ns(), **data}), flush=True)

    def command(self, name, **fields):
        result = json.loads(call(self.args.app, "do", name, json.dumps(fields)))
        if result.get("error"):
            raise RuntimeError(f"{name}: {result['error']}")
        return result

    def panes_in_space(self):
        state = json.loads(call(self.args.app, "ls"))
        spaces = [space for space in state["spaces"] if space["id"] == self.args.space]
        if len(spaces) != 1:
            raise RuntimeError("expected exactly one owned workspace")
        space = spaces[0]
        if bool(space["machine"]) != self.args.remote:
            raise RuntimeError("scratch workspace route does not match --remote")
        return [pane for tab in space["tabs"] for pane in tab["panes"]]

    def browser(self, pane):
        state = next((row["browser_state"] for row in self.panes_in_space()
                      if row.get("browser") and row["pane"] == pane), None)
        if state and state.get("error"):
            raise RuntimeError(state["error"])
        return state

    def wait_frame(self, pane, name, after=0):
        def ready():
            state = self.browser(pane)
            if state is None:
                return None
            return next((tab for tab in state["tabs"] if tab["visible"]
                         and tab["title"].startswith(f"Perf {name}:")
                         and tab["frame_uploads"] > after), None)
        return until(ready)

    def page_url(self, name):
        return f"{self.url}?tab={name}"

    def open_pane(self, name, **placement):
        pane = self.command("browser.new", url=self.page_url(name), **placement)["pane"]
        self.panes.append(pane)
        return pane, self.wait_frame(pane, name)

    def sample(self, phase, seconds):
        deadline = time.monotonic() + seconds
        while True:
            self.event(phase, tick_hz=os.sysconf("SC_CLK_TCK"), logs={
                role: Path(path).stat().st_size for role, path in self.logs.items()
            }, processes={
                role: process_sample(pid) for role, pid in self.roots.items()
            }, browser={pane: self.browser(pane) for pane in self.panes})
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return
            time.sleep(min(1, remaining))

    def close_pane(self, pane):
        self.command("pane.close", pane=pane)
        self.panes.remove(pane)
        if not self.panes and self.args.remote:
            # Wait for process teardown, not a guessed delay or a cap retry.
            until(self.no_remote_workers)

    def no_remote_workers(self):
        for pid in descendants(self.roots["destination"]):
            try:
                executable = Path(f"/proc/{pid}/exe").readlink()
            except (FileNotFoundError, PermissionError, ProcessLookupError):
                continue
            if executable == self.args.app.resolve():
                return None
        return True

    def responsiveness(self, pane):
        if self.args.input:
            started = time.monotonic_ns()
            call("adm", "click", self.args.adm, *self.args.input)
            call("adm", "type", self.args.adm, "herdr-perf")

            def echoed():
                return next((tab for tab in self.browser(pane)["tabs"]
                             if tab["visible"] and tab["title"] == "Perf first: herdr-perf"), None)

            until(echoed)
            self.event("browser_input", elapsed_ns=time.monotonic_ns() - started)
        if self.args.terminal:
            core, terminal = self.args.terminal
            started = time.monotonic_ns()
            call(core, "send", terminal, "owned-perf-terminal")

            def echoed():
                text = call(core, "read", "--lines", "8", terminal)
                return True if "ack:owned-perf-terminal" in text else None

            until(echoed)
            self.event("terminal_echo", elapsed_ns=time.monotonic_ns() - started)

    def workload(self):
        self.sample("idle", 3)
        main, first = self.open_pane("first", space=self.args.space)
        self.sample("one_visible", self.args.seconds)
        call("adm", "screenshot", self.args.adm, str(self.args.screenshot))
        self.responsiveness(main)
        for index in range(1, self.args.tabs):
            name = f"tab{index}"
            started = time.monotonic_ns()
            self.command("browser.tab.new", pane=main, url=self.page_url(name))
            tab = self.wait_frame(main, name)
            self.event("tab_open", elapsed_ns=time.monotonic_ns() - started, tab=tab)

        self.sample("one_visible_many_loaded", 24)

        uploads = next(tab["frame_uploads"] for tab in self.browser(main)["tabs"]
                       if tab["id"] == first["id"])
        started = time.monotonic_ns()
        self.command("browser.tab.select", pane=main, tab=first["id"])
        selected = self.wait_frame(main, "first", after=uploads)
        self.event("tab_select", elapsed_ns=time.monotonic_ns() - started, tab=selected)
        other, _ = self.open_pane("split", pane=main, place="right")
        self.sample("two_visible", 12)
        self.close_pane(other)
        self.close_pane(main)
        for index in range(3):
            pane, _ = self.open_pane(f"cycle{index}", space=self.args.space)
            self.close_pane(pane)
        self.sample("after_close", 5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", required=True, type=Path, help="private browser-enabled binary")
    parser.add_argument("--adm", required=True, help="owned isolated ADM instance")
    parser.add_argument("--space", required=True, help="owned workspace in scratch core")
    parser.add_argument("--root", action="append", required=True, help="role=PID (owned tree)")
    parser.add_argument("--log", action="append", default=[], help="role=PATH for perf log offsets")
    parser.add_argument("--screenshot", required=True, type=Path)
    parser.add_argument("--seconds", type=int, default=60, help="sustained visible workload")
    parser.add_argument("--tabs", type=int, default=6)

    parser.add_argument("--remote", action="store_true", help="same-host paired/SSH workspace")
    parser.add_argument("--input", nargs=2, metavar=("X", "Y"), help="fixture input pixel in ADM")
    parser.add_argument("--terminal", nargs=2, metavar=("CORE", "ID"),
                        help="scratch core and owned terminal that prefixes input with ack:")
    args = parser.parse_args()
    if args.terminal and (not os.environ.get("HC_SOCKET") or not os.environ.get("HC_SESSION")):
        parser.error("terminal sampling requires private HC_SOCKET and HC_SESSION")
    if args.remote and not any(root.startswith("destination=") for root in args.root):
        parser.error("loopback remote workloads require --root destination=PID")
    if not os.environ.get("HERDR_APP_HOME") or args.seconds < 1 or not 1 <= args.tabs <= 7:
        parser.error("set HERDR_APP_HOME to scratch, use positive seconds and 1–7 tabs")
    with fixture() as url:
        run = Run(args, url)
        run.verify_viewer()
        try:
            run.workload()
        finally:
            for pane in run.panes[:]:
                run.close_pane(pane)


if __name__ == "__main__":
    main()
