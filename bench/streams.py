"""Measure sustained HTTP/1.1 SSE connections and grant delivery on Linux loopback."""

import argparse
import asyncio
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import time
from urllib.parse import urlencode
import uuid


class Stream:
    def __init__(self, reader, writer, first, upstream):
        self.reader = reader
        self.writer = writer
        self.first = first
        self.upstream = upstream

    async def close(self):
        self.writer.close()
        await self.writer.wait_closed()


async def snapshot(reader):
    pending = b""
    while True:
        length = int((await reader.readline()).split(b";", 1)[0], 16)
        if not length:
            raise EOFError("stream ended before the expected snapshot")
        pending += await reader.readexactly(length)
        assert await reader.readexactly(2) == b"\r\n"
        while b"\n\n" in pending:
            event, pending = pending.split(b"\n\n", 1)
            for line in event.splitlines():
                if line.startswith(b"data: "):
                    return json.loads(line[6:])


async def open_stream(port, run, token, index, *, tls=None):
    # Spread connections across loopback peers to exercise the stream cap
    # while leaving the ordinary per-IP limiter enabled.
    peer = f"127.0.{1 + index % 200}.1"
    reader, writer = await asyncio.open_connection(
        "127.0.0.1", port, local_addr=(peer, 0), ssl=tls
    )
    try:
        writer.write(
            f"GET /v1/runs/{run}/queue/events HTTP/1.1\r\n"
            f"Host: localhost\r\nAuthorization: Bearer {token}\r\n"
            "Accept: text/event-stream\r\nConnection: close\r\n\r\n".encode()
        )
        await writer.drain()
        headers = await reader.readuntil(b"\r\n\r\n")
        status = int(headers.split(b" ", 2)[1])
        if status == 200:
            assert b"transfer-encoding: chunked" in headers.lower()
            upstream = next(
                (line.split(b":", 1)[1].split(b",")[-1].strip().decode() for line in headers.splitlines()
                 if line.lower().startswith(b"x-lab-upstream:")),
                None,
            )
            return status, Stream(reader, writer, await snapshot(reader), upstream)
        writer.close()
        await writer.wait_closed()
        return status, None
    except BaseException:
        writer.close()
        await writer.wait_closed()
        raise


def rss_kib(pid):
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith("VmRSS:"):
            return int(line.split()[1])
    raise RuntimeError("Unable to read the API process's resident memory")


async def request_text(port, path):
    reader, writer = await asyncio.open_connection("127.0.0.1", port)
    try:
        request = f"GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        writer.write(request.encode())
        await writer.drain()
        async with asyncio.timeout(2):
            return (await reader.read()).decode()
    finally:
        writer.close()
        await writer.wait_closed()


async def active_streams(port, desired):
    async with asyncio.timeout(10):
        while True:
            metrics = await request_text(port, "/metrics")
            active = next(
                line.split()[1] for line in metrics.splitlines()
                if line.startswith("railway_queue_streams_active ")
            )
            if float(active) == desired:
                return
            await asyncio.sleep(0.05)


async def measure(process, port, run, tokens, shutdown_probe_owner, idle_seconds, sql):
    async with asyncio.timeout(10):
        while True:
            try:
                if (await request_text(port, "/health/ready")).startswith("HTTP/1.1 200"):
                    break
            except OSError:
                if process.poll() is not None:
                    raise RuntimeError("API exited before readiness")
            await asyncio.sleep(0.1)

    count = len(tokens) - 1
    idle_rss = rss_kib(process.pid)
    handshakes = asyncio.Semaphore(8)
    streams = [None] * count

    async def connect(index):
        async with handshakes, asyncio.timeout(10):
            status, stream = await open_stream(port, run, tokens[index], index)
            assert status == 200, f"Stream {index} received HTTP {status}"
            streams[index] = stream
            assert stream.first["state"] == "WAITING"
            return stream

    started = time.monotonic()
    try:
        async with asyncio.TaskGroup() as group:
            for index in range(count):
                group.create_task(connect(index))
        connected_after = time.monotonic() - started
        await active_streams(port, count)
        connected_rss = rss_kib(process.pid)
        assert (await open_stream(port, run, tokens[-1], count))[0] == 429

        await asyncio.sleep(idle_seconds)
        await active_streams(port, count)
        reconnects = max(1, count // 8)
        prior = [stream.first["ticket"] for stream in streams[:reconnects]]
        await asyncio.gather(*(stream.close() for stream in streams[:reconnects]))
        await active_streams(port, count - reconnects)
        async with asyncio.TaskGroup() as group:
            for index in range(reconnects):
                group.create_task(connect(index))
        assert prior == [stream.first["ticket"] for stream in streams[:reconnects]]
        await active_streams(port, count)

        async def grant(stream):
            admitted = await snapshot(stream.reader)
            assert admitted["state"] == "ADMITTED"
            assert admitted["ticket"] == stream.first["ticket"]
            return admitted["grant"]

        began = time.monotonic()
        dispatch_query = "UPDATE admission_clock SET grant_window=0"
        await asyncio.to_thread(sql, dispatch_query)
        async with asyncio.timeout(40):
            grants = await asyncio.gather(*(grant(stream) for stream in streams))
        delivered_after = time.monotonic() - began
        assert len(set(grants)) == count
        await active_streams(port, 0)

        # The extra account is only used to probe overflow and graceful shutdown.
        # Reset its fixture entry so the API has a live waiting stream at SIGTERM.
        sql("UPDATE admission_clock SET grant_window=9223372036854775807")
        sql(f"UPDATE queue_entries SET expires_at=NULL WHERE owner_id='{shutdown_probe_owner}'")
        status, waiting = await open_stream(port, run, tokens[-1], count)
        assert status == 200 and waiting.first["state"] == "WAITING"
        try:
            began = time.monotonic()
            process.terminate()
            async with asyncio.timeout(10):
                await waiting.reader.read()
                assert await asyncio.to_thread(process.wait, timeout=10) == 0
            shutdown_after = time.monotonic() - began
        finally:
            await waiting.close()
        return {
            "streams": count,
            "overflow_http": 429,
            "idle_seconds": idle_seconds,
            "streams_reconnected": reconnects,
            "unique_grants": count,
            "grant_budget_per_second": 1000,
            "seconds_to_connect": round(connected_after, 3),
            "seconds_to_deliver": round(delivered_after, 3),
            "idle_rss_kib": idle_rss,
            "connected_rss_kib": connected_rss,
            "seconds_to_drain_active_stream_on_shutdown": round(shutdown_after, 3),
        }
    finally:
        await asyncio.gather(
            *(stream.close() for stream in streams if stream is not None),
            return_exceptions=True,
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--connections", type=int, choices=range(1, 16001), default=128,
                        metavar="1..16000")
    parser.add_argument("--idle-seconds", type=int, default=35)
    args = parser.parse_args()
    if not 0 <= args.idle_seconds <= 60:
        parser.error("--idle-seconds must be within 0..60")

    root = os.environ["DATABASE_URL"]
    schema = "streams_" + uuid.uuid4().hex
    run = str(uuid.uuid4())
    binary = Path(os.environ.get("RAILWAY_BIN", "target/release/railway-api")).resolve()

    def sql(statement, scoped=True):
        env = dict(os.environ)
        if scoped:
            env["PGOPTIONS"] = "-csearch_path=" + schema
        return subprocess.check_output(
            ["psql", root, "-XAtq", "-v", "ON_ERROR_STOP=1"],
            input=statement, text=True, env=env,
        ).strip()

    sql("CREATE SCHEMA " + schema, False)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    db = root + ("&" if "?" in root else "?") + urlencode({"options[search_path]": schema})
    env = dict(
        os.environ, DATABASE_URL=db, BIND_ADDR=f"127.0.0.1:{port}", RUST_LOG="warn",
        QUEUE_MAX_STREAMS=str(args.connections), QUEUE_STREAM_MAX_AGE_SECONDS="120",
    )
    process = None
    try:
        subprocess.run(
            [binary, "issue-session", str(uuid.uuid4())],
            env=env, check=True, stdout=subprocess.DEVNULL,
        )
        sql(f"INSERT INTO train_runs VALUES('{run}','SSE','2030-01-01',3)")
        capacity = args.connections + 1
        subprocess.run(
            [binary, "enable-sale", run, "1000", str(capacity)], env=env, check=True,
        )
        sql("UPDATE admission_clock SET grant_window=9223372036854775807, global_limit=1000")
        tokens = [secrets.token_hex(32) for _ in range(capacity)]
        owners = [str(uuid.uuid4()) for _ in tokens]
        sessions = ",".join(
            f"(sha256(convert_to('{token}','UTF8')),'{owner}',now()+interval '1 hour')"
            for owner, token in zip(owners, tokens)
        )
        sql("INSERT INTO api_sessions VALUES " + sessions)
        entries = ",".join(f"('{run}','{owner}')" for owner in owners)
        sql("INSERT INTO queue_entries(run_id,owner_id) VALUES " + entries)
        sql(f"UPDATE sales SET participants={capacity}")
        process = subprocess.Popen([binary], env=env)
        result = asyncio.run(
            measure(process, port, run, tokens, owners[-1], args.idle_seconds, sql)
        )
        print(json.dumps(result))
    finally:
        if process is not None and process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
        sql("DROP SCHEMA " + schema + " CASCADE", False)


if __name__ == "__main__":
    main()
