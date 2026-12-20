"""Private loopback SOCKS5 endpoint for a routed browser's tcp-v1 session."""

import asyncio
import base64
import ipaddress
import json
import os
import re
import socket
import sys
from collections import deque

CHUNK = 32768
WINDOW = 131072
MAX_STREAMS = 32
MAX_EVENTS = 128
MAX_JSON = 240 * 1024
MAX_ID = 2**32 - 1
CONNECT_TIMEOUT = 15
POLL_TIMEOUT = 30
SOCKS_REPLY = b"\x05%s\x00\x01" + bytes(6)
HOST_LABEL = re.compile(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?")


class ProtocolError(ValueError):
    pass


class SocksError(Exception):
    def __init__(self, reply):
        self.reply = reply


def socks_reply(code):
    return SOCKS_REPLY % bytes([code])


async def socks_target(reader, writer):
    version, count = await reader.readexactly(2)
    if version != 5:
        raise SocksError(b"")
    if 0 not in await reader.readexactly(count):
        raise SocksError(b"\x05\xff")
    writer.write(b"\x05\x00")

    version, command, reserved, kind = await reader.readexactly(4)
    if version != 5 or reserved != 0:
        raise SocksError(socks_reply(1))
    if command != 1:
        raise SocksError(socks_reply(7))
    if kind == 3:
        (size,) = await reader.readexactly(1)
        raw = await reader.readexactly(size)
        # Match wire-format DNS names without ever resolving them here.
        host = raw.decode("ascii", errors="replace")
        labels = host.removesuffix(".").split(".")
        if len(host.removesuffix(".")) > 253 or not all(map(HOST_LABEL.fullmatch, labels)):
            raise SocksError(socks_reply(8))
    elif kind in (1, 4):
        host = str(ipaddress.ip_address(await reader.readexactly(4 if kind == 1 else 16)))
    else:
        raise SocksError(socks_reply(8))
    port = int.from_bytes(await reader.readexactly(2), "big")
    if not port:
        raise SocksError(socks_reply(1))
    return host, port


def unique_object(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ProtocolError("duplicate JSON key")
    return result


def compact(value):
    return json.dumps(value, separators=(",", ":")).encode("ascii")


def decode_event(event):
    if not isinstance(event, dict):
        raise ProtocolError("expected event object")
    stream_id, kind = event.get("id"), event.get("type")
    if type(stream_id) is not int or not 1 <= stream_id <= MAX_ID:
        raise ProtocolError("invalid stream id")
    if kind == "data" and event.keys() == {"id", "type", "data"}:
        encoded = event["data"]
        if not isinstance(encoded, str) or not 4 <= len(encoded) <= 4 * ((CHUNK + 2) // 3):
            raise ProtocolError("invalid data length")
        try:
            data = base64.b64decode(encoded, validate=True)
        except ValueError as error:
            raise ProtocolError("invalid base64") from error
        if not 1 <= len(data) <= CHUNK or base64.b64encode(data).decode("ascii") != encoded:
            raise ProtocolError("invalid data encoding")
        return stream_id, kind, data
    if kind == "credit" and event.keys() == {"id", "type", "bytes"}:
        credit = event["bytes"]
        if type(credit) is int and 1 <= credit <= WINDOW:
            return stream_id, kind, credit
    if kind in ("ready", "eof", "reset") and event.keys() == {"id", "type"}:
        return stream_id, kind, None
    raise ProtocolError("invalid server event")


class Stream:
    def __init__(self, host, port, owner):
        self.host, self.port = host, port
        self.owner = owner
        self.id = None
        self.changed = asyncio.Event()
        self.ready = False
        self.connected = False
        self.local_reset = self.remote_reset = False
        self.send_credit = self.recv_credit = WINDOW
        self.outgoing = bytearray()
        self.incoming = bytearray()
        self.credit_pending = 0
        self.read_eof = self.sent_eof = False
        self.recv_eof = self.wrote_eof = False

    def next_event(self, next_id):
        if self.id is None:
            if next_id > MAX_ID:
                raise ProtocolError("stream ids exhausted")
            return dict(type="open", id=next_id, host=self.host, port=self.port)
        if self.local_reset:
            return dict(type="reset", id=self.id)
        if self.credit_pending:
            return dict(type="credit", id=self.id, bytes=self.credit_pending)
        if self.outgoing:
            data = base64.b64encode(self.outgoing[:CHUNK]).decode("ascii")
            return dict(type="data", id=self.id, data=data)
        if self.read_eof and not self.sent_eof:
            return dict(type="eof", id=self.id)
        return None

    async def read_browser(self, reader):
        while True:
            # Bytes buffered for a future poll already reserve part of the window.
            available = self.send_credit - len(self.outgoing)
            if not available:
                self.changed.clear()
                await self.changed.wait()
                continue
            data = await reader.read(min(CHUNK, available))
            if not data:
                self.read_eof = True
                return
            self.outgoing.extend(data)

    async def write_browser(self, writer):
        # Return credit only after asyncio's write buffer has drained to the socket.
        writer.transport.set_write_buffer_limits(high=0)
        while True:
            if self.incoming:
                data = self.incoming[:CHUNK]
                del self.incoming[:len(data)]
                writer.write(data)
                await writer.drain()
                self.credit_pending += len(data)
            elif self.recv_eof:
                writer.write_eof()
                self.wrote_eof = True
                return
            else:
                self.changed.clear()
                await self.changed.wait()

    def receive(self, kind, value):
        if kind == "reset":
            self.remote_reset = True
            if self.connected:
                self.owner.cancel()
        elif kind == "ready" and not self.ready:
            self.ready = True
        elif not self.ready:
            raise ProtocolError("event before ready")
        elif kind == "credit" and self.send_credit + value <= WINDOW:
            self.send_credit += value
        elif kind == "data" and not self.recv_eof and len(value) <= self.recv_credit:
            self.recv_credit -= len(value)
            self.incoming.extend(value)
        elif kind == "eof" and not self.recv_eof:
            self.recv_eof = True
        else:
            raise ProtocolError("invalid event for stream state or credit")
        self.changed.set()


class Tunnel:
    def __init__(self):
        self.clients = {}
        self.streams = {}
        self.by_id = {}
        self.last_id = 0
        self.closed = False

    def accept(self, reader, writer):
        if self.closed or max(len(self.clients), len(self.streams)) >= MAX_STREAMS:
            writer.transport.abort()
            return
        task = asyncio.create_task(self.client(reader, writer))
        self.clients[task] = writer
        task.add_done_callback(self.clients.pop)

    async def client(self, reader, writer):
        stream = None
        clean = abort = False
        try:
            async with asyncio.timeout(CONNECT_TIMEOUT):
                host, port = await socks_target(reader, writer)
                if len(self.streams) >= MAX_STREAMS:
                    raise SocksError(socks_reply(1))
                stream = Stream(host, port, asyncio.current_task())
                self.streams[stream] = None
                await stream.changed.wait()
                if stream.remote_reset:
                    raise SocksError(socks_reply(5))
                stream.connected = True
                writer.write(socks_reply(0))
            await self.relay(stream, reader, writer)
            clean = True
        except SocksError as error:
            writer.write(error.reply)
        except TimeoutError:
            if stream is None or stream.connected:
                abort = True
            else:
                writer.write(socks_reply(6))
        except (OSError, asyncio.IncompleteReadError, asyncio.CancelledError):
            abort = True
        finally:
            if stream is not None and not clean and not stream.remote_reset:
                if stream.id is None:
                    self.retire(stream)
                else:
                    stream.local_reset = True
            if abort:
                writer.transport.abort()
            else:
                writer.close()

    @staticmethod
    async def relay(stream, reader, writer):
        tasks = [
            asyncio.create_task(stream.read_browser(reader)),
            asyncio.create_task(stream.write_browser(writer)),
        ]
        try:
            await asyncio.gather(*tasks)
        finally:
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)

    def retire(self, stream):
        del self.streams[stream]
        if stream.id is not None:
            del self.by_id[stream.id]

    def emitted(self, stream, event):
        kind = event["type"]
        if kind == "open":
            self.last_id = stream.id = event["id"]
            self.by_id[stream.id] = stream
        elif kind == "reset":
            self.retire(stream)
        elif kind == "credit":
            stream.recv_credit += stream.credit_pending
            stream.credit_pending = 0
        elif kind == "data":
            size = min(CHUNK, len(stream.outgoing))
            del stream.outgoing[:size]
            stream.send_credit -= size
        elif kind == "eof":
            stream.sent_eof = True

    def batch(self):
        prefix, suffix = b'{"op":"poll","events":[', b']}'
        remaining = MAX_JSON - len(prefix) - len(suffix)
        events = []
        pending = deque(self.streams)
        while pending and len(events) < MAX_EVENTS:
            stream = pending.popleft()
            event = stream.next_event(self.last_id + 1)
            if event is None:
                if stream.sent_eof and stream.wrote_eof:
                    self.retire(stream)
                continue
            encoded = compact(event)
            cost = len(encoded) + bool(events)
            if cost > remaining:
                break
            remaining -= cost
            events.append(encoded)
            self.emitted(stream, event)
            if stream in self.streams:
                # Rotate serviced streams so a busy stream cannot monopolize polls.
                del self.streams[stream]
                self.streams[stream] = None
                pending.append(stream)
        return prefix + b",".join(events) + suffix + b"\n"

    def receive(self, line):
        if not line.endswith(b"\n") or len(line) - 1 > MAX_JSON:
            raise ProtocolError("missing or oversized poll reply")
        try:
            reply = json.loads(line.decode("utf-8"), object_pairs_hook=unique_object)
        except (ValueError, RecursionError) as error:
            raise ProtocolError("invalid poll JSON") from error
        if not isinstance(reply, dict) or reply.keys() != {"events"}:
            raise ProtocolError("invalid poll reply")
        events = reply["events"]
        if not isinstance(events, list) or len(events) > MAX_EVENTS:
            raise ProtocolError("invalid event batch")
        for event in events:
            stream_id, kind, value = decode_event(event)
            if stream_id > self.last_id:
                raise ProtocolError("event for unopened stream")
            stream = self.by_id.get(stream_id)
            if stream is None:
                continue  # Crossed events for retired streams.
            if not stream.local_reset:
                stream.receive(kind, value)
            if kind == "reset":
                self.retire(stream)

    def stop(self):
        self.closed = True
        for task, writer in self.clients.items():
            writer.transport.abort()
            task.cancel()
        return list(self.clients)

    async def poll(self, reader, writer):
        while True:
            try:
                async with asyncio.timeout(POLL_TIMEOUT):
                    writer.write(self.batch())
                    await writer.drain()
                    try:
                        line = await reader.readline()
                    except ValueError as error:
                        raise ProtocolError("oversized poll reply") from error
                    self.receive(line)
            except TimeoutError as error:
                raise ProtocolError("poll timed out") from error


def checked_socket(fd, parent_netns):
    if os.getuid() == 0 or os.geteuid() == 0:
        raise ValueError("browser adapter requires nonroot")
    if not re.fullmatch(r"net:\[[1-9][0-9]*\]", parent_netns):
        raise ValueError("invalid parent network namespace")
    if (os.readlink("/proc/self/ns/net") == parent_netns
            or {name for _, name in socket.if_nameindex()} != {"lo"}):
        raise ValueError("browser adapter requires private loopback networking")
    if fd < 3:
        raise ValueError("route must not overlap worker stdio")
    route = socket.socket(fileno=fd)
    try:
        if route.family != socket.AF_UNIX or route.type != socket.SOCK_STREAM:
            raise ValueError("route must be a connected Unix stream")
        route.getpeername()
        route.set_inheritable(False)
    except (OSError, ValueError):
        route.close()
        raise
    return route


async def run(route):
    tunnel = Tunnel()
    reader, writer = await asyncio.open_unix_connection(sock=route, limit=MAX_JSON + 1)
    server = worker = None
    ongoing = []
    try:
        server = await asyncio.start_server(
            tunnel.accept, "127.0.0.1", 0, family=socket.AF_INET,
            flags=socket.AI_NUMERICHOST, limit=CHUNK, backlog=MAX_STREAMS,
        )
        port = server.sockets[0].getsockname()[1]
        env = dict(os.environ, SOCKS_SERVER=f"127.0.0.1:{port}", SOCKS_VERSION="5",
                   no_proxy="<-loopback>", HERDR_BROWSER_WORKER_MODE="1",
                   HERDR_BROWSER_LOCAL_RENDER="1")
        worker = await asyncio.create_subprocess_exec("/app/herdr-app", env=env, close_fds=True)
        polling = asyncio.create_task(tunnel.poll(reader, writer))
        waiting = asyncio.create_task(worker.wait())
        ongoing = [polling, waiting]
        done, _ = await asyncio.wait(ongoing, return_when=asyncio.FIRST_COMPLETED)
        if polling in done:
            polling.result()
        if waiting.result():
            raise ValueError("browser worker exited unsuccessfully")
    finally:
        if server is not None:
            server.close()
        writer.transport.abort()
        if worker is not None and worker.returncode is None:
            try:
                worker.kill()
            except ProcessLookupError:
                await worker.wait()
        clients = tunnel.stop()
        for task in ongoing:
            task.cancel()
        await asyncio.gather(*ongoing, *clients, return_exceptions=True)
        if worker is not None:
            await worker.wait()
        if server is not None:
            await server.wait_closed()


if __name__ == "__main__":
    try:
        _, descriptor, parent_namespace = sys.argv
        with checked_socket(int(descriptor), parent_namespace) as sock:
            asyncio.run(run(sock))
    except (OSError, ValueError) as error:
        sys.exit(f"browser adapter: {error}")
