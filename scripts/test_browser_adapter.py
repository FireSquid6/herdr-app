"""Socketpair-only tests for the routed browser's private SOCKS5 adapter."""

import asyncio
import base64
import importlib.util
import json
import os
from pathlib import Path
import socket
import unittest
from unittest.mock import AsyncMock, patch

SPEC = importlib.util.spec_from_file_location(
    "browser_adapter", Path(__file__).resolve().parents[1] / "src/browser/adapter.py"
)
adapter = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(adapter)


def event(kind, stream_id=1, **fields):
    return dict(type=kind, id=stream_id, **fields)


def data(payload, stream_id=1):
    return event("data", stream_id, data=base64.b64encode(payload).decode())


def reply(code):
    return b"\x05" + bytes([code]) + b"\x00\x01" + bytes(6)


async def socket_streams(limit=adapter.MAX_JSON + 1):
    first, second = socket.socketpair()
    return (await asyncio.open_unix_connection(sock=first, limit=limit),
            await asyncio.open_unix_connection(sock=second, limit=limit))


class AdapterTest(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.enterContext(patch.multiple(adapter, CONNECT_TIMEOUT=None, POLL_TIMEOUT=None))
        wire, parent = await socket_streams()
        self.parent_reader, self.parent_writer = parent
        self.tunnel = adapter.Tunnel()
        self.polling = asyncio.create_task(self.tunnel.poll(*wire))
        self.writers = [wire[1], self.parent_writer]

    async def asyncTearDown(self):
        tasks = [self.polling, *self.tunnel.clients]
        for task in tasks:
            task.cancel()
        for writer in self.writers:
            writer.transport.abort()
        await asyncio.gather(*tasks, return_exceptions=True)
        for writer in self.writers:
            await writer.wait_closed()

    async def browser(self, request, expected_method=b"\x05\x00", configure=None):
        local, browser = await socket_streams()
        self.writers.extend([local[1], browser[1]])
        if configure:
            configure(*local)
        self.tunnel.accept(*local)
        browser[1].write(request)
        self.assertEqual(await browser[0].readexactly(2), expected_method)
        return browser

    async def next_poll(self):
        line = await self.parent_reader.readline()
        self.assertTrue(line.endswith(b"\n"))
        self.assertLessEqual(len(line) - 1, 240 * 1024)
        poll = json.loads(line)
        self.assertEqual(poll.keys(), {"op", "events"})
        self.assertEqual(poll["op"], "poll")
        self.assertLessEqual(len(poll["events"]), 128)
        return poll["events"]

    def respond(self, *events):
        self.parent_writer.write(json.dumps(dict(events=events)).encode() + b"\n")

    async def next_events(self):
        while not (events := await self.next_poll()):
            self.respond()
        return events

    async def open_domain(self, configure=None):
        browser = await self.browser(b"\x05\x01\x00\x05\x01\x00\x03\x0cworkspace.ln\x01\xbb",
                                     configure=configure)
        self.assertEqual(await self.next_events(),
                         [event("open", host="workspace.ln", port=443)])
        self.respond(event("ready"))
        self.assertEqual(await browser[0].readexactly(10), reply(0))
        return browser

    async def test_connect_preserves_name_and_half_close_keeps_reverse_direction(self):
        reader, writer = await self.open_domain()
        writer.write(b"hi")
        writer.write_eof()
        outgoing = []
        while event("eof") not in outgoing:
            outgoing.extend(await self.next_events())
            if event("eof") not in outgoing:
                self.respond()
        self.assertEqual(outgoing, [data(b"hi"), event("eof")])
        self.respond(data(b"bye"), event("eof"))
        self.assertEqual(await reader.read(), b"bye")
        self.assertEqual(await self.next_events(), [event("credit", bytes=3)])
        self.respond(event("credit", bytes=2), event("reset"))
        self.assertEqual(await self.next_poll(), [])

    async def test_no_auth_udp_and_malformed_targets_do_not_open_streams(self):
        reader, _ = await self.browser(b"\x05\x01\x02", expected_method=b"\x05\xff")
        self.assertEqual(await reader.read(), b"")
        for target, code in [(b"\x05\x03\x00\x01", 7),
                             (b"\x05\x01\x00\x03\x03a/b\x00\x50", 8),
                             (b"\x05\x01\x00\x01\x7f\x00\x00\x01\x00\x00", 1)]:
            reader, _ = await self.browser(b"\x05\x01\x00" + target)
            self.assertEqual(await reader.read(), reply(code))
        self.assertEqual(await self.next_poll(), [])
        self.respond()
        self.assertEqual(await self.next_poll(), [])

    async def test_pipelined_data_is_not_sent_before_ready_and_reset_rejects_connect(self):
        request = b"\x05\x01\x00\x05\x01\x00\x01\x7f\x00\x00\x01\x1f\x90extra"
        reader, _ = await self.browser(request)
        self.assertEqual(await self.next_events(), [event("open", host="127.0.0.1", port=8080)])
        self.respond()
        self.assertEqual(await self.next_poll(), [])
        self.respond(event("reset"))
        self.assertEqual(await reader.read(), reply(5))
        reader, _ = await self.browser(request)
        self.assertEqual(await self.next_events(), [event("open", 2, host="127.0.0.1", port=8080)])
        self.respond(event("ready", 2), event("ready"), data(b"crossed"))
        self.assertEqual(await reader.readexactly(10), reply(0))
        self.assertEqual(await self.next_events(), [data(b"extra", 2)])

    async def test_outbound_window_pauses_at_zero_until_peer_returns_credit(self):
        _, writer = await self.open_domain()
        writer.write(b"a" * 131072 + b"b")
        collected = bytearray()
        while len(collected) < 131072:
            events = await self.next_events()
            for outgoing in events:
                self.assertEqual((outgoing["type"], outgoing["id"]), ("data", 1))
                chunk = base64.b64decode(outgoing["data"], validate=True)
                self.assertLessEqual(len(chunk), 32768)
                collected.extend(chunk)
            self.respond()
        self.assertEqual(collected, b"a" * 131072)
        for _ in range(3):
            self.assertEqual(await self.next_poll(), [])
            self.respond()
        self.assertEqual(await self.next_poll(), [])
        self.respond(event("credit", bytes=1))
        self.assertEqual(await self.next_events(), [data(b"b")])

    async def test_full_windows_split_into_bounded_polls(self):
        browsers = []
        windows_ready = [asyncio.Event(), asyncio.Event()]

        def observe_window(signal):
            def configure(reader, _):
                original = reader.read
                total = 0

                async def read(size):
                    nonlocal total
                    chunk = await original(size)
                    total += len(chunk)
                    if total == 131072:
                        signal.set()
                    return chunk

                reader.read = read

            return configure

        for signal in windows_ready:
            browser = await self.browser(b"\x05\x01\x00\x05\x01\x00\x01\x7f\x00\x00\x01\x00\x50",
                                         configure=observe_window(signal))
            browsers.append(browser)
        opened = []
        while len(opened) < 2:
            opened.extend(await self.next_events())
            if len(opened) < 2:
                self.respond()
        self.assertEqual(opened, [event("open", stream_id, host="127.0.0.1", port=80)
                                  for stream_id in (1, 2)])
        self.respond(event("ready"), event("ready", 2))
        self.assertEqual(await self.next_poll(), [])
        for index, (reader, writer) in enumerate(browsers, start=1):
            self.assertEqual(await reader.readexactly(10), reply(0))
            writer.write(bytes([index]) * 131072)
        await asyncio.gather(*(signal.wait() for signal in windows_ready))
        self.respond()
        batches = [await self.next_events()]
        self.respond()
        batches.append(await self.next_events())
        self.assertEqual([len(batch) for batch in batches], [5, 3])
        for stream_id in (1, 2):
            chunks = [base64.b64decode(item["data"]) for batch in batches for item in batch
                      if item["id"] == stream_id]
            self.assertEqual(b"".join(chunks), bytes([stream_id]) * 131072)

    async def test_credit_waits_for_drain_and_eof_waits_behind_data(self):
        blocked = asyncio.Event()
        release = asyncio.Event()

        def gate_drain(_, writer):
            original = writer.drain

            async def drain():
                blocked.set()
                await release.wait()
                await original()

            writer.drain = drain

        reader, _ = await self.open_domain(configure=gate_drain)
        self.assertEqual(await self.next_poll(), [])
        self.respond(data(b"wait"), event("eof"))
        await blocked.wait()
        self.assertEqual(await reader.readexactly(4), b"wait")
        self.assertEqual(await self.next_poll(), [])
        self.respond()
        self.assertEqual(await self.next_poll(), [])
        release.set()
        self.assertEqual(await reader.read(), b"")
        self.respond()
        self.assertEqual(await self.next_events(), [event("credit", bytes=4)])

    async def test_inbound_window_cannot_be_exceeded(self):
        await self.open_domain()
        self.assertEqual(await self.next_poll(), [])
        chunk = data(bytes(32768))
        self.respond(chunk, chunk, chunk, chunk, data(b"excess"))
        with self.assertRaisesRegex(adapter.ProtocolError, "credit"):
            await self.polling

    async def test_invalid_reply_envelopes_and_events(self):
        cases = [b'{"events":[],"events":[]}\n', b'{"events":[' + b'{},' * 128 + b'{}]}\n',
                 b'{"events":[{"id":true,"type":"eof"}]}\n',
                 b'{"events":[{"id":1,"type":"data","data":"Zg"}]}\n',
                 b'{"events":[{"id":1,"type":"data","data":"Zh=="}]}\n',
                 b'{"events":[{"id":1,"type":"credit","bytes":0}]}\n',
                 b'{"events":[{"id":1,"type":"ready"}]}\n']
        for line in cases:
            with self.subTest(line=line[:80]), self.assertRaises(adapter.ProtocolError):
                self.tunnel.receive(line)

    async def test_oversize_reply_is_rejected_without_resynchronizing(self):
        self.assertEqual(await self.next_poll(), [])
        self.parent_writer.write(b" " * (240 * 1024 + 2))
        with self.assertRaisesRegex(adapter.ProtocolError, "oversized"):
            await self.polling

    async def test_data_before_ready_fails_closed(self):
        request = b"\x05\x01\x00\x05\x01\x00\x04" + bytes(15) + b"\x01\x00\x50"
        await self.browser(request)
        self.assertEqual(await self.next_events(), [event("open", host="::1", port=80)])
        self.respond(data(b"early"))
        with self.assertRaisesRegex(adapter.ProtocolError, "before ready"):
            await self.polling

    async def test_stream_cap_includes_stalled_handshakes(self):
        for _ in range(32):
            await self.browser(b"\x05\x01\x00")
        local, browser = await socket_streams()
        self.writers.extend([local[1], browser[1]])
        self.tunnel.accept(*local)
        self.assertEqual(await browser[0].read(), b"")
        self.assertEqual(await self.next_poll(), [])


class LifecycleTest(unittest.IsolatedAsyncioTestCase):
    async def test_parent_or_worker_exit_closes_route_and_stops_worker(self):
        for parent_exits in (True, False):
            with self.subTest(parent_exits=parent_exits):
                await self.exit_one_side(parent_exits)

    async def exit_one_side(self, parent_exits):
        class Worker:
            returncode = None

            def __init__(self):
                self.exited = asyncio.Event()

            async def wait(self):
                await self.exited.wait()
                return self.returncode

            def kill(self):
                self.returncode = -9
                self.exited.set()

        class Server:
            def __init__(self):
                self.sockets = [self]

            def getsockname(self):
                return "127.0.0.1", 12345

            def close(self):
                self.closed = True

            async def wait_closed(self):
                self.completed = True

        worker, server = Worker(), Server()
        route, parent = socket.socketpair()
        reader, writer = await asyncio.open_unix_connection(sock=parent)
        with (
            patch.object(adapter, "POLL_TIMEOUT", None),
            patch.object(asyncio, "start_server", new=AsyncMock(return_value=server)) as listen,
            patch.object(asyncio, "create_subprocess_exec",
                         new=AsyncMock(return_value=worker)) as spawn,
        ):
            running = asyncio.create_task(adapter.run(route))
            try:
                self.assertEqual(json.loads(await reader.readline()), dict(op="poll", events=[]))
                self.assertEqual(listen.call_args.args[1:], ("127.0.0.1", 0))
                self.assertEqual(listen.call_args.kwargs["flags"], socket.AI_NUMERICHOST)
                self.assertEqual(spawn.call_args.args, ("/app/herdr-app",))
                options = spawn.call_args.kwargs
                self.assertTrue(options["close_fds"])
                self.assertNotIn("stdin", options)
                self.assertNotIn("stdout", options)
                self.assertEqual(options["env"]["SOCKS_SERVER"], "127.0.0.1:12345")
                self.assertEqual(options["env"]["SOCKS_VERSION"], "5")
                self.assertEqual(options["env"]["no_proxy"], "<-loopback>")
                self.assertEqual(options["env"]["HERDR_BROWSER_LOCAL_RENDER"], "1")
                if parent_exits:
                    writer.close()
                    await writer.wait_closed()
                    with self.assertRaisesRegex(adapter.ProtocolError, "missing"):
                        await running
                    self.assertEqual(worker.returncode, -9)
                else:
                    worker.returncode = 0
                    worker.exited.set()
                    await running
                    self.assertEqual(await reader.read(), b"")
                self.assertTrue(server.closed and server.completed)
            finally:
                running.cancel()
                writer.close()
                await writer.wait_closed()
                await asyncio.gather(running, return_exceptions=True)


class StartupTest(unittest.TestCase):
    def test_refuses_root_shared_namespace_and_additional_interfaces(self):
        with patch.object(os, "getuid", return_value=0):
            with self.assertRaisesRegex(ValueError, "nonroot"):
                adapter.checked_socket(3, "net:[1]")
        with patch.object(os, "getuid", return_value=1000), \
                patch.object(os, "geteuid", return_value=1000), \
                patch.object(os, "readlink", return_value="net:[2]"):
            cases = [("net:[2]", [(1, "lo")]), ("net:[1]", [(1, "lo"), (2, "eth0")])]
            for parent, interfaces in cases:
                with patch.object(socket, "if_nameindex", return_value=interfaces):
                    with self.assertRaisesRegex(ValueError, "private"):
                        adapter.checked_socket(3, parent)

    def test_validates_and_cloexecs_inherited_descriptor(self):
        with patch.object(os, "getuid", return_value=1000), \
                patch.object(os, "geteuid", return_value=1000), \
                patch.object(os, "readlink", return_value="net:[2]"), \
                patch.object(socket, "if_nameindex", return_value=[(1, "lo")]):
            first, second = socket.socketpair()
            with first, second:
                first.set_inheritable(True)
                with adapter.checked_socket(first.detach(), "net:[1]") as route:
                    self.assertFalse(route.get_inheritable())
            with socket.socket(socket.AF_UNIX) as unconnected:
                with self.assertRaises(OSError):
                    adapter.checked_socket(unconnected.detach(), "net:[1]")


if __name__ == "__main__":
    unittest.main()
