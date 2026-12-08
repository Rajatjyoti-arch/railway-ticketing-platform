"""Exercise bounded API behavior during SQL and proxied COMMIT response delays."""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import getpass
import shutil
import socket
import struct
import subprocess
import tempfile
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlencode
from urllib.request import Request, urlopen
import uuid

from vm_lab import free_port

ROOT = Path(__file__).resolve().parents[1]
DELAY_SECONDS = 4


def recv_exact(connection, length):
    chunks = bytearray()
    while len(chunks) < length:
        part = connection.recv(length - len(chunks))
        if not part:
            return None
        chunks.extend(part)
    return bytes(chunks)


class DelayingPostgresProxy:
    """A private loopback relay delaying one INSERT response after Execute."""

    def __init__(self, listen_port, server_port, delay_seconds):
        self.server_port = server_port
        self.delay_seconds = delay_seconds
        self.listener = socket.socket()
        self.listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.listener.bind(("127.0.0.1", listen_port))
        self.listener.listen()
        self.stopping = threading.Event()
        self.target_seen = threading.Event()
        self.delay_started = threading.Event()
        self.delay_finished = threading.Event()
        self.target_claimed = threading.Event()
        self.claim_lock = threading.Lock()
        threading.Thread(target=self.accept_clients, daemon=True).start()

    def close(self):
        self.stopping.set()
        self.listener.close()

    def accept_clients(self):
        while not self.stopping.is_set():
            try:
                client, _ = self.listener.accept()
            except OSError:
                return
            threading.Thread(target=self.handle_client, args=(client,), daemon=True).start()

    def handle_client(self, client):
        server = None
        try:
            server = socket.create_connection(("127.0.0.1", self.server_port), timeout=5)
            client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            server.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            client.settimeout(None)
            server.settimeout(None)
            startup_length = recv_exact(client, 4)
            if startup_length is None:
                return
            length = struct.unpack("!I", startup_length)[0]
            startup_rest = recv_exact(client, length - 4)
            if startup_rest is None:
                return
            server.sendall(startup_length + startup_rest)
            local_commit = threading.Event()
            upstream = threading.Thread(target=self.client_to_server,
                                        args=(client, server, local_commit), daemon=True)
            downstream = threading.Thread(target=self.server_to_client,
                                          args=(server, client, local_commit), daemon=True)
            upstream.start()
            downstream.start()
            upstream.join()
            try:
                server.shutdown(socket.SHUT_WR)
            except OSError:
                pass
            downstream.join(timeout=self.delay_seconds + 8)
        except OSError:
            pass
        finally:
            for connection in (client, server):
                if connection:
                    try:
                        connection.close()
                    except OSError:
                        pass

    def client_to_server(self, client, server, local_commit):
        target_statement = None
        commit_statement = None
        execute_target = False
        execute_commit = False
        target_transaction = False
        try:
            while True:
                header = recv_exact(client, 5)
                if header is None:
                    return
                kind = header[:1]
                length = struct.unpack("!I", header[1:])[0]
                payload = recv_exact(client, length - 4)
                if payload is None:
                    return
                if kind == b"Q":
                    query = payload.split(b"\0", 1)[0].strip().upper()
                    if target_transaction and query.startswith(b"COMMIT"):
                        local_commit.set()
                elif kind == b"P":
                    statement = payload.split(b"\0", 1)[0]
                    query = payload.split(b"\0", 1)[1].split(b"\0", 1)[0].strip().upper()
                    if b"INSERT INTO BOOKINGS" in query.upper():
                        with self.claim_lock:
                            if not self.target_claimed.is_set():
                                self.target_claimed.set()
                                target_statement = statement
                    elif query == b"COMMIT":
                        commit_statement = statement
                elif kind == b"B":
                    fields = payload.split(b"\0", 2)
                    if len(fields) >= 2 and fields[1] == target_statement:
                        execute_target = True
                    elif len(fields) >= 2 and fields[1] == commit_statement:
                        execute_commit = True
                elif kind == b"E":
                    if execute_target:
                        self.target_seen.set()
                        target_transaction = True
                        execute_target = False
                    if execute_commit and target_transaction:
                        local_commit.set()
                        execute_commit = False
                server.sendall(header + payload)
        except OSError:
            return

    def server_to_client(self, server, client, local_commit):
        try:
            while True:
                header = recv_exact(server, 5)
                if header is None:
                    return
                length = struct.unpack("!I", header[1:])[0]
                payload = recv_exact(server, length - 4)
                if payload is None:
                    return
                if (local_commit.is_set() and header[:1] == b"C"
                        and payload.startswith(b"COMMIT\0")
                        and not self.delay_finished.is_set()):
                    self.delay_started.set()
                    time.sleep(self.delay_seconds)
                    self.delay_finished.set()
                client.sendall(header + payload)
        except OSError:
            return


def wait_for(check, seconds, description):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            value = check()
            if value:
                return value
        except (OSError, subprocess.CalledProcessError):
            pass
        time.sleep(0.1)
    raise TimeoutError(description)


def http(url, path, token=None, key=None, body=None, timeout=5):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if key:
        headers["Idempotency-Key"] = key
    data = json.dumps(body).encode() if body is not None else None
    try:
        reply = urlopen(Request(url + path, data, headers), timeout=timeout)
    except HTTPError as error:
        reply = error
    with reply:
        raw = reply.read()
        if reply.headers.get_content_type() == "application/json":
            return reply.status, json.loads(raw)
        return reply.status, raw.decode()


def main():
    required = ("initdb", "pg_ctl", "psql")
    missing = [tool for tool in required if not shutil.which(tool)]
    if missing:
        raise RuntimeError("missing PostgreSQL tools: " + ", ".join(missing))
    api = Path(os.environ.get("RAILWAY_BIN", ROOT / "target/debug/railway-api")).resolve()
    if not api.is_file():
        raise RuntimeError(f"API binary not found: {api}")

    initdb, pg_ctl, psql = (shutil.which(tool) for tool in required)
    pg_port, proxy_port, api_port = free_port(), free_port(), free_port()
    api_url = f"http://127.0.0.1:{api_port}"
    run_id, fresh_run_id, proxy_run_id, proxy_fresh_run_id = (str(uuid.uuid4()) for _ in range(4))
    delayed_owner, fresh_owner, proxy_owner, proxy_fresh_owner = (str(uuid.uuid4()) for _ in range(4))
    delayed_key = "latency-" + uuid.uuid4().hex
    fresh_key = delayed_key + "-fresh"
    proxy_key = "proxy-latency-" + uuid.uuid4().hex
    proxy_fresh_key = proxy_key + "-fresh"
    delay_gate = "latency_drill_gate"
    delay_function = "latency_drill_delay_booking"
    delay_trigger = "latency_drill_delay_booking_insert"

    with tempfile.TemporaryDirectory(prefix="rail-db-latency-") as tmp, ExitStack() as stack:
        work = Path(tmp)
        data, socket_dir = work / "pgdata", work / "socket"
        socket_dir.mkdir(mode=0o700)
        subprocess.run([initdb, "-D", str(data), "--auth-local=trust", "--auth-host=trust"],
                       check=True, stdout=subprocess.DEVNULL)
        pg_opts = f"-h 127.0.0.1 -k {socket_dir} -p {pg_port}"
        pg_env = dict(os.environ, TZ="UTC")

        subprocess.run([pg_ctl, "-D", str(data), "-l", str(work / "postgres.log"),
                        "-o", pg_opts, "-w", "start"], check=True, env=pg_env,
                       stdout=subprocess.DEVNULL)
        stack.callback(lambda: subprocess.run(
            [pg_ctl, "-D", str(data), "-m", "immediate", "-w", "stop"],
            check=True, env=pg_env, stdout=subprocess.DEVNULL
        ) if (data / "postmaster.pid").exists() else None)
        db_url = f"postgres:///postgres?{urlencode({'host': str(socket_dir), 'port': pg_port})}"
        api_db_url = (f"postgres://{quote(getpass.getuser(), safe='')}@127.0.0.1:{proxy_port}/postgres"
                      "?sslmode=disable")
        proxy = DelayingPostgresProxy(proxy_port, pg_port, DELAY_SECONDS)
        stack.callback(proxy.close)
        env = dict(os.environ, DATABASE_URL=api_db_url, BIND_ADDR=f"127.0.0.1:{api_port}",
                   RUST_LOG="warn", MOCK_PAYMENT_OUTCOME="capture")
        for setting in ("REDIS_URL", "KAFKA_BROKERS", "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"):
            env.pop(setting, None)

        log = stack.enter_context((work / "api.log").open("w"))
        process = subprocess.Popen([str(api)], env=env, stdout=log, stderr=subprocess.STDOUT)

        def stop_api():
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
        stack.callback(stop_api)

        try:
            wait_for(lambda: http(api_url, "/health/ready")[0] == 200, 30, "API readiness")
        except TimeoutError as error:
            raise AssertionError(
                f"{error}; API log: {(work / 'api.log').read_text()}; "
                f"PostgreSQL log: {(work / 'postgres.log').read_text()[-2000:]}"
            ) from error
        subprocess.run([psql, "-X", "-v", "ON_ERROR_STOP=1", db_url, "-c",
                        f"INSERT INTO train_runs VALUES ('{run_id}', 'LATENCY-DRILL', current_date+1, 2), "
                        f"('{fresh_run_id}', 'LATENCY-FRESH', current_date+1, 2), "
                        f"('{proxy_run_id}', 'PROXY-DRILL', current_date+1, 2), "
                        f"('{proxy_fresh_run_id}', 'PROXY-FRESH', current_date+1, 2); "
                        f"INSERT INTO seats VALUES ('{run_id}', 1), ('{run_id}', 2), ('{run_id}', 3), "
                        f"('{fresh_run_id}', 1), ('{fresh_run_id}', 2), "
                        f"('{proxy_run_id}', 1), ('{proxy_run_id}', 2), "
                        f"('{proxy_fresh_run_id}', 1), ('{proxy_fresh_run_id}', 2);"],
                       check=True, stdout=subprocess.DEVNULL)
        token_delayed = subprocess.check_output(
            [str(api), "issue-session", delayed_owner], env=env, text=True
        ).strip()
        token_fresh = subprocess.check_output(
            [str(api), "issue-session", fresh_owner], env=env, text=True
        ).strip()
        token_proxy = subprocess.check_output(
            [str(api), "issue-session", proxy_owner], env=env, text=True
        ).strip()
        token_proxy_fresh = subprocess.check_output(
            [str(api), "issue-session", proxy_fresh_owner], env=env, text=True
        ).strip()

        # Delay one PostgreSQL response on the private loopback TCP proxy.
        proxy_payload = {"run_id": proxy_run_id, "from_stop": 0,
                         "to_stop": 1, "passengers": 1}
        proxy_result = {}

        def proxy_request():
            try:
                proxy_result["response"] = http(
                    api_url, "/v1/holds", token_proxy, proxy_key,
                    proxy_payload, timeout=1.5
                )
            except (TimeoutError, URLError) as error:
                if isinstance(error, URLError) and not isinstance(error.reason, TimeoutError):
                    proxy_result["error"] = repr(error)
                else:
                    proxy_result["error"] = "client deadline exceeded"

        proxy_thread = threading.Thread(target=proxy_request, daemon=True)
        proxy_thread.start()
        wait_for(proxy.target_seen.is_set, 3, "proxy observed booking Execute")
        wait_for(proxy.delay_started.is_set, 2, "proxy began holding the COMMIT response")
        proxy_live, _ = http(api_url, "/health/live", timeout=1)
        proxy_ready, _ = http(api_url, "/health/ready", timeout=2)
        assert proxy_live == 200 and proxy_ready == 200, (proxy_live, proxy_ready)
        proxy_fresh_payload = dict(proxy_payload, run_id=proxy_fresh_run_id)
        fresh_started = time.monotonic()
        proxy_fresh_status, proxy_fresh = http(
            api_url, "/v1/holds", token_proxy_fresh, proxy_fresh_key,
            proxy_fresh_payload, timeout=5
        )
        proxy_fresh_elapsed = time.monotonic() - fresh_started
        assert proxy_fresh_status == 200, (proxy_fresh_status, proxy_fresh)
        assert proxy_fresh_elapsed < DELAY_SECONDS - 0.2, proxy_fresh_elapsed
        proxy_thread.join(timeout=3)
        assert not proxy_thread.is_alive(), "proxy case did not meet the client deadline"
        assert proxy_result.get("error") == "client deadline exceeded", proxy_result
        assert proxy.delay_finished.wait(DELAY_SECONDS + 3), "proxy response delay did not release"
        proxy_booking_id = subprocess.check_output(
            [psql, "-XAtq", "-v", "ON_ERROR_STOP=1", db_url, "-c",
             "SELECT id FROM bookings "
             f"WHERE owner_id='{proxy_owner}' AND idempotency_key='{proxy_key}'"],
            text=True,
        ).strip()
        assert proxy_booking_id, "delayed COMMIT response was not durably committed"
        proxy_retry_status, proxy_retry = http(
            api_url, "/v1/holds", token_proxy, proxy_key, proxy_payload,
            timeout=DELAY_SECONDS + 5
        )
        assert proxy_retry_status == 200, (proxy_retry_status, proxy_retry)
        proxy_replay_status, proxy_replay = http(
            api_url, "/v1/holds", token_proxy, proxy_key, proxy_payload, timeout=3
        )
        assert proxy_replay_status == 200 and proxy_replay["id"] == proxy_retry["id"], (
            proxy_replay_status, proxy_replay
        )
        assert proxy_retry["id"] == proxy_booking_id, (proxy_retry["id"], proxy_booking_id)
        proxy_audit_sql = (
            "SELECT (SELECT count(*) FROM bookings WHERE owner_id='{}' AND idempotency_key='{}') || ':' || "
            "(SELECT count(*) FROM seat_segment_claims c JOIN bookings b ON b.id=c.booking_id "
            "WHERE b.owner_id='{}' AND b.idempotency_key='{}') || ':' || "
            "(SELECT count(*) FROM outbox_events o JOIN bookings b ON b.id=o.booking_id "
            "WHERE b.owner_id='{}' AND b.idempotency_key='{}') || ':' || "
            "(SELECT count(*) FROM payments p JOIN bookings b ON b.id=p.booking_id "
            "WHERE b.owner_id='{}' AND b.idempotency_key='{}')"
        ).format(proxy_owner, proxy_key, proxy_owner, proxy_key,
                 proxy_owner, proxy_key, proxy_owner, proxy_key)
        proxy_audit = subprocess.check_output(
            [psql, "-XAtq", "-v", "ON_ERROR_STOP=1", db_url, "-c", proxy_audit_sql],
            text=True,
        ).strip()
        assert proxy_audit == "1:1:1:0", proxy_audit

        # This fixture trigger sleeps once, inside the transaction for the
        # selected run. It does not alter production code or require network
        # impairment; its marker prevents an idempotent replay sleeping again.
        trigger_sql = f"""
CREATE TABLE {delay_gate} (run_id uuid PRIMARY KEY);
CREATE FUNCTION {delay_function}() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.run_id = '{run_id}'::uuid THEN
        INSERT INTO {delay_gate} (run_id) VALUES (NEW.run_id)
        ON CONFLICT DO NOTHING;
        IF FOUND THEN
            PERFORM pg_sleep({DELAY_SECONDS});
        END IF;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER {delay_trigger} BEFORE INSERT ON bookings
FOR EACH ROW EXECUTE FUNCTION {delay_function}();
"""
        subprocess.run([psql, "-X", "-v", "ON_ERROR_STOP=1", db_url, "-c", trigger_sql],
                       check=True, stdout=subprocess.DEVNULL)

        payload = {"run_id": run_id, "from_stop": 0, "to_stop": 1, "passengers": 1}
        call_result = {}

        def delayed_request():
            try:
                call_result["result"] = http(
                    api_url, "/v1/holds", token_delayed, delayed_key, payload, timeout=0.8
                )
            except (TimeoutError, URLError) as error:
                if isinstance(error, URLError) and not isinstance(error.reason, TimeoutError):
                    call_result["error"] = repr(error)
                else:
                    call_result["error"] = "client deadline exceeded"

        request_thread = threading.Thread(target=delayed_request, daemon=True)
        request_thread.start()
        activity_query = (
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event='PgSleep' "
            "AND query LIKE 'INSERT INTO bookings%'"
        )

        def delay_active():
            return subprocess.check_output(
                [psql, "-XAtq", "-v", "ON_ERROR_STOP=1", db_url, "-c", activity_query],
                text=True,
            ).strip() == "1"

        wait_for(delay_active, 3, "synthetic PostgreSQL sleep became active")
        live_status, _ = http(api_url, "/health/live", timeout=1)
        ready_status, _ = http(api_url, "/health/ready", timeout=2)
        assert live_status == 200, live_status
        assert ready_status == 200, ready_status

        fresh_payload = dict(payload, run_id=fresh_run_id)
        fresh_status, fresh = http(api_url, "/v1/holds", token_fresh, fresh_key,
                                   fresh_payload, timeout=2)
        assert fresh_status == 200, (fresh_status, fresh)
        request_thread.join(timeout=2)
        assert not request_thread.is_alive(), "client deadline did not fire within the bound"
        assert call_result.get("error") == "client deadline exceeded", call_result

        def delayed_booking_id():
            return subprocess.check_output(
                [psql, "-XAtq", "-v", "ON_ERROR_STOP=1", db_url, "-c",
                 "SELECT id FROM bookings "
                 f"WHERE owner_id='{delayed_owner}' AND idempotency_key='{delayed_key}'"],
                text=True,
            ).strip()

        # When the handler loses its DB connection after the client deadline,
        # its transaction must roll back. Confirm no partial write, then replay
        # the same key with enough time for the synthetic delay to complete.
        wait_for(lambda: delay_active() is False, DELAY_SECONDS + 3,
                 "timed-out database statement to leave its wait")
        no_booking = delayed_booking_id()
        assert no_booking == "", no_booking
        status, replay = http(api_url, "/v1/holds", token_delayed, delayed_key,
                              payload, timeout=DELAY_SECONDS + 5)
        assert status == 200, (status, replay)
        assert replay["state"] == "HELD", replay
        booking_id = replay["id"]
        status, duplicate = http(api_url, "/v1/holds", token_delayed, delayed_key,
                                 payload, timeout=3)
        assert status == 200 and duplicate["id"] == booking_id, (status, duplicate)

        audit_sql = (
            "SELECT (SELECT count(*) FROM bookings WHERE owner_id='{}' AND idempotency_key='{}') || ':' || "
            "(SELECT count(*) FROM seat_segment_claims c JOIN bookings b ON b.id=c.booking_id "
            "WHERE b.owner_id='{}' AND b.idempotency_key='{}') || ':' || "
            "(SELECT count(*) FROM outbox_events o JOIN bookings b ON b.id=o.booking_id "
            "WHERE b.owner_id='{}' AND b.idempotency_key='{}') || ':' || "
            "(SELECT count(*) FROM payments p JOIN bookings b ON b.id=p.booking_id "
            "WHERE b.owner_id='{}' AND b.idempotency_key='{}')"
        ).format(delayed_owner, delayed_key, delayed_owner, delayed_key,
                 delayed_owner, delayed_key, delayed_owner, delayed_key)
        audit = subprocess.check_output(
            [psql, "-XAtq", "-v", "ON_ERROR_STOP=1", db_url, "-c", audit_sql], text=True
        ).strip()
        assert audit == "1:1:1:0", audit
        print(json.dumps({
            "synthetic_delay_seconds": DELAY_SECONDS,
            "timed_request": call_result["error"],
            "liveness_status": live_status,
            "readiness_status": ready_status,
            "unrelated_hold_status": fresh_status,
            "delayed_hold_replayed": booking_id,
            "delayed_hold_audit": audit,
            "fresh_hold_id": fresh["id"],
            "transport_proxy": {
                "commit_ack_delay_seconds": DELAY_SECONDS,
                "client_deadline": proxy_result["error"],
                "commit_visible_before_ack": True,
                "same_key_booking_id": proxy_booking_id,
                "fresh_hold_status": proxy_fresh_status,
                "fresh_hold_elapsed_seconds": round(proxy_fresh_elapsed, 3),
                "audit": proxy_audit,
            },
        }))


if __name__ == "__main__":
    main()
