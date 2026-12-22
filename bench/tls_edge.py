"""Run a local NGINX TLS failover and reconnect drill against two API processes."""

import argparse
import asyncio
from collections import Counter
from contextlib import ExitStack
import http.client
import json
import os
from pathlib import Path
import random
import secrets
import socket
import ssl
import subprocess
import tempfile
import time
from urllib.parse import urlencode
import uuid

from streams import active_streams, open_stream, snapshot


def ports(count):
    with ExitStack() as stack:
        sockets = [stack.enter_context(socket.socket()) for _ in range(count)]
        for listener in sockets:
            listener.bind(("127.0.0.1", 0))
        return [listener.getsockname()[1] for listener in sockets]


def request(port, path, context, token=None, body=None):
    headers = {}
    if token:
        headers["Authorization"] = "Bearer " + token
    if body is not None:
        headers.update({"Content-Type": "application/json", "Idempotency-Key": "edge-drill"})
    connection = http.client.HTTPSConnection("127.0.0.1", port, context=context, timeout=5)
    try:
        connection.request("POST" if body is not None else "GET", path,
                           json.dumps(body) if body is not None else None, headers)
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


async def ready(port, context):
    async with asyncio.timeout(10):
        while True:
            try:
                status, _ = await asyncio.to_thread(request, port, "/health/ready", context)
                if status == 200:
                    return
            except OSError:
                pass
            await asyncio.sleep(0.1)


async def drill(port, backends, replicas, context, run, ordinary_run, tokens, buyers, sql):
    await ready(port, context)
    active = [None] * len(tokens)
    handshakes = asyncio.Semaphore(8)
    retries = Counter()

    async def connect(index):
        async with handshakes, asyncio.timeout(35):
            while True:
                try:
                    status, stream = await open_stream(port, run, tokens[index], index, tls=context)
                except (OSError, EOFError):
                    retries["connection"] += 1
                else:
                    if status == 200:
                        active[index] = stream
                        assert stream.first["state"] == "WAITING"
                        return
                    assert status in (429, 502, 503, 504), status
                    retries[str(status)] += 1
                await asyncio.sleep(random.uniform(0.15, 0.35))

    async def connect_all(indices):
        async with asyncio.TaskGroup() as group:
            for index in indices:
                group.create_task(connect(index))

    async def book(token):
        body = {"run_id": ordinary_run, "from_stop": 0, "to_stop": 2, "passengers": 1}
        async with asyncio.timeout(8):
            while True:
                status, content = await asyncio.to_thread(
                    request, port, "/v1/holds", context, token, body
                )
                if status not in (409, 429):
                    break
                await asyncio.sleep(random.uniform(0.05, 0.15))
        assert status == 200, status
        booking = "/v1/bookings/" + json.loads(content)["id"]
        status, _ = await asyncio.to_thread(request, port, booking + "/checkout", context, token, {})
        assert status == 200, status
        async with asyncio.timeout(8):
            while True:
                status, content = await asyncio.to_thread(request, port, booking, context, token)
                assert status == 200, status
                if json.loads(content)["state"] == "CONFIRMED":
                    return
                await asyncio.sleep(0.1)

    async def book_while_reconnecting():
        began = time.monotonic()
        write_slots = asyncio.Semaphore(4)

        async def book_with_slot(token):
            async with write_slots:
                await book(token)

        async with asyncio.TaskGroup() as group:
            for token in buyers:
                group.create_task(book_with_slot(token))
        return round(time.monotonic() - began, 3)

    try:
        await connect_all(range(len(active)))
        counts = Counter(stream.upstream for stream in active)
        expected_upstreams = [f"127.0.0.1:{backend}" for backend in backends]
        assert counts.keys() == set(expected_upstreams), counts
        await asyncio.gather(*(active_streams(backend, counts[upstream])
                               for backend, upstream in zip(backends, expected_upstreams)))

        # Exceed the proxy read timeout. App heartbeats must keep both cohorts open.
        await asyncio.sleep(15)
        await asyncio.gather(*(active_streams(backend, counts[upstream])
                               for backend, upstream in zip(backends, expected_upstreams)))
        lost = [index for index, stream in enumerate(active)
                if stream.upstream == expected_upstreams[0]]
        tickets = [active[index].first["ticket"] for index in lost]
        began = time.monotonic()
        replicas[0].kill()
        await asyncio.to_thread(replicas[0].wait, timeout=5)

        async def reconnect():
            async with asyncio.timeout(5):
                await asyncio.gather(*(active[index].reader.read() for index in lost))
            await asyncio.gather(*(active[index].close() for index in lost))
            await connect_all(lost)
            assert tickets == [active[index].first["ticket"] for index in lost]
            assert all(active[index].upstream == expected_upstreams[1] for index in lost)
            return round(time.monotonic() - began, 3)

        reconnect_seconds, booking_seconds = await asyncio.gather(reconnect(), book_while_reconnecting())
        await active_streams(backends[1], len(active))
        began = time.monotonic()
        await asyncio.to_thread(sql, "UPDATE admission_clock SET grant_window=0")

        async def grant(stream):
            admitted = await snapshot(stream.reader)
            assert admitted["state"] == "ADMITTED" and admitted["ticket"] == stream.first["ticket"]
            return admitted["grant"]

        async with asyncio.timeout(15):
            grants = await asyncio.gather(*(grant(stream) for stream in active))
        assert len(set(grants)) == len(active)
        paid = int(await asyncio.to_thread(sql, """
            SELECT count(*) FROM bookings b JOIN payments p ON p.booking_id=b.id
            WHERE b.state='CONFIRMED' AND p.state='PAID'
        """))
        assert paid == len(buyers)
        return {
            "tls_streams": len(active),
            "streams_per_replica_before_failure": [counts[upstream] for upstream in expected_upstreams],
            "idle_seconds": 15,
            "proxy_read_timeout_seconds": 12,
            "same_ticket_after_replica_loss": len(lost),
            "seconds_to_reconnect": reconnect_seconds,
            "bookings_confirmed_during_replica_outage": paid,
            "seconds_to_confirm_booking_batch": booking_seconds,
            "unique_grants": len(grants),
            "seconds_to_deliver_grants": round(time.monotonic() - began, 3),
            "handshake_retries": dict(retries),
        }
    finally:
        await asyncio.gather(*(stream.close() for stream in active if stream), return_exceptions=True)


def configure_proxy(work, edge, backends):
    cert, key = work / "lab.crt", work / "lab.key"
    subprocess.run(
        ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
         "-subj", "/CN=railway-local", "-addext", "subjectAltName=IP:127.0.0.1",
         "-keyout", key, "-out", cert],
        check=True, capture_output=True,
    )
    upstream = "\n".join(f"server 127.0.0.1:{port} max_fails=1 fail_timeout=1s;" for port in backends)
    config = work / "edge.conf"
    config.write_text(f"""
worker_processes 1;
daemon off;
master_process off;
pid "{work / 'nginx.pid'}";
error_log "{work / 'nginx.log'}" warn;
events {{ worker_connections 8192; }}
http {{
  access_log off;
  client_body_temp_path "{work / 'client_body'}";
  proxy_temp_path "{work / 'proxy'}";
  fastcgi_temp_path "{work / 'fastcgi'}";
  uwsgi_temp_path "{work / 'uwsgi'}";
  scgi_temp_path "{work / 'scgi'}";
  upstream railway {{ {upstream} }}
  server {{
    listen 127.0.0.1:{edge} ssl;
    ssl_certificate "{cert}";
    ssl_certificate_key "{key}";
    ssl_protocols TLSv1.2 TLSv1.3;
    location / {{
      proxy_pass http://railway;
      proxy_http_version 1.1;
      proxy_set_header Connection "";
      proxy_set_header X-Real-IP $remote_addr;
      proxy_buffering off;
      proxy_connect_timeout 1s;
      proxy_read_timeout 12s;
      add_header X-Lab-Upstream $upstream_addr always;
    }}
  }}
}}
""")
    return config, ssl.create_default_context(cafile=str(cert))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--connections", type=int, default=1024)
    parser.add_argument("--socket-peer-only", action="store_true",
                        help="measure the edge with per-socket-peer limits")
    args = parser.parse_args()
    if not 2 <= args.connections <= 2048:
        parser.error("--connections must be within 2..2048")

    base = os.environ["DATABASE_URL"]
    schema = "edge_" + uuid.uuid4().hex
    run, ordinary_run = str(uuid.uuid4()), str(uuid.uuid4())
    api = Path(os.environ.get("RAILWAY_BIN", "target/release/railway-api")).resolve()
    nginx = os.environ.get("NGINX_BIN", "nginx")
    db = base + ("&" if "?" in base else "?") + urlencode({"options[search_path]": schema})
    env = dict(os.environ, DATABASE_URL=db, RUST_LOG="warn", MOCK_PAYMENT_OUTCOME="capture", REQUIRE_TRAVELLERS="false",
               QUEUE_MAX_STREAMS=str(args.connections), QUEUE_STREAM_MAX_AGE_SECONDS="120")

    if args.socket_peer_only:
        env.pop("TRUSTED_PROXY_IP", None)
    else:
        env["TRUSTED_PROXY_IP"] = "127.0.0.1"

    def sql(statement, scoped=True):
        psql_env = dict(os.environ)
        if scoped:
            psql_env["PGOPTIONS"] = "-csearch_path=" + schema
        return subprocess.check_output(["psql", "-XAtq", "-v", "ON_ERROR_STOP=1", base],
                                       input=statement, text=True, env=psql_env).strip()

    sql("CREATE SCHEMA " + schema, False)
    processes = []
    try:
        subprocess.run([api, "issue-session", str(uuid.uuid4())], env=env,
                       stdout=subprocess.DEVNULL, check=True)
        sql(f"""INSERT INTO train_runs VALUES
              ('{run}','EDGE','2030-01-01',3), ('{ordinary_run}','EDGE-BOOK','2030-01-01',3);
              INSERT INTO seats(run_id,seat_no)
              SELECT '{ordinary_run}',generate_series(1,32);""")
        subprocess.run([api, "enable-sale", run, "1000", str(args.connections)], env=env, check=True)
        sql("UPDATE admission_clock SET grant_window=9223372036854775807, global_limit=1000")
        tokens = [secrets.token_hex(32) for _ in range(args.connections + 16)]
        owners = [str(uuid.uuid4()) for _ in tokens]
        sessions = ",".join(
            f"(sha256(convert_to('{token}','UTF8')),'{owner}',now()+interval '1 hour')"
            for owner, token in zip(owners, tokens)
        )
        sql("INSERT INTO api_sessions VALUES " + sessions)
        sql("INSERT INTO queue_entries(run_id,owner_id) VALUES " +
            ",".join(f"('{run}','{owner}')" for owner in owners[:args.connections]))
        sql(f"UPDATE sales SET participants={args.connections}")
        edge, *backends = ports(3)
        with tempfile.TemporaryDirectory(prefix="rail-tls-") as directory:
            work = Path(directory)
            config, context = configure_proxy(work, edge, backends)
            try:
                for port in backends:
                    processes.append(subprocess.Popen([api], env=dict(env, BIND_ADDR=f"127.0.0.1:{port}")))
                proxy = subprocess.Popen([nginx, "-e", "stderr", "-p", work, "-c", config], env=env)
                processes.append(proxy)
                result = asyncio.run(drill(edge, backends, processes[:2], context, run,
                                           ordinary_run, tokens[:args.connections],
                                           tokens[args.connections:], sql))
                result["trust_proxy_client_ip"] = not args.socket_peer_only
                print(json.dumps(result))
            finally:
                for process in reversed(processes):
                    if process.poll() is None:
                        process.terminate()
                for process in processes:
                    try:
                        process.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
    finally:
        sql("DROP SCHEMA " + schema + " CASCADE", False)


if __name__ == "__main__":
    main()
