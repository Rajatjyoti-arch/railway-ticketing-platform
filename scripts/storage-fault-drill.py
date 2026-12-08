"""Check booking rollback on a storage error in a private PostgreSQL fixture."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import Request, urlopen
import uuid

from bounded_volume import enter_mount_namespace, fill_tmpfs, mount_tmpfs
from vm_lab import free_port

ROOT = Path(__file__).resolve().parents[1]


def wait_for(check, seconds, description):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            value = check()
            if value:
                return value
        except OSError:
            pass
        time.sleep(0.25)
    raise TimeoutError(description)


def start(stack, logfile, argv, env):
    output = stack.enter_context(logfile.open("w"))
    process = subprocess.Popen(argv, env=env, stdout=output, stderr=subprocess.STDOUT)

    def stop():
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=8)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
    stack.callback(stop)


def http(url, path, token=None, key=None, body=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if key:
        headers["Idempotency-Key"] = key
    data = json.dumps(body).encode() if body is not None else None
    try:
        reply = urlopen(Request(url + path, data, headers), timeout=8)
    except HTTPError as error:
        reply = error
    with reply:
        raw = reply.read()
        if reply.headers.get_content_type() == "application/json":
            return reply.status, json.loads(raw)
        return reply.status, raw.decode()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bounded-volume", action="store_true",
                        help="cause real ENOSPC on a private 16 MiB tmpfs tablespace")
    args = parser.parse_args()
    if args.bounded_volume and enter_mount_namespace(__file__, ["--bounded-volume"]):
        return
    pg_bin = Path(os.environ.get("PG_BIN", "")) if os.environ.get("PG_BIN") else None

    def pgtool(name):
        candidate = pg_bin / name if pg_bin else None
        found = str(candidate) if candidate and candidate.is_file() else shutil.which(name)
        if not found:
            raise RuntimeError(f"missing PostgreSQL tool: {name}; set PG_BIN")
        return found

    initdb, pg_ctl, psql = (pgtool(name) for name in ("initdb", "pg_ctl", "psql"))
    api = Path(os.environ.get("RAILWAY_BIN", ROOT / "target/release/railway-api")).resolve()
    if not api.is_file():
        raise RuntimeError(f"API binary not found: {api}")
    pg_port, api_port = free_port(), free_port()
    api_url = f"http://127.0.0.1:{api_port}"

    with tempfile.TemporaryDirectory(prefix="rail-storage-fault-") as tmp, ExitStack() as stack:
        work = Path(tmp)
        bounded = work / "bounded"
        if args.bounded_volume:
            mount_tmpfs(stack, bounded, 16)
        data, socket_dir = work / "pgdata", work / "socket"
        socket_dir.mkdir(mode=0o700)
        subprocess.run([initdb, "-D", str(data), "--auth-local=trust", "--auth-host=reject"], check=True,
                       stdout=subprocess.DEVNULL)
        pg_opts = f"-h '' -k {socket_dir} -p {pg_port}"
        pg_env = dict(os.environ, TZ="UTC", LC_ALL="C")

        def pg_start():
            subprocess.run([pg_ctl, "-D", str(data), "-l", str(work / "postgres.log"), "-o", pg_opts,
                            "-w", "start"], check=True, env=pg_env, stdout=subprocess.DEVNULL)

        def pg_stop(mode):
            subprocess.run([pg_ctl, "-D", str(data), "-m", mode, "-w", "stop"], check=True,
                           env=pg_env, stdout=subprocess.DEVNULL)

        pg_start()
        stack.callback(lambda: pg_stop("immediate") if (data / "postmaster.pid").exists() else None)
        db_url = f"postgres:///postgres?{urlencode({'host': str(socket_dir), 'port': pg_port})}"
        env = dict(os.environ, DATABASE_URL=db_url, BIND_ADDR=f"127.0.0.1:{api_port}", RUST_LOG="warn",
                   MOCK_PAYMENT_OUTCOME="capture")
        for setting in ("REDIS_URL", "KAFKA_BROKERS", "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"):
            env.pop(setting, None)
        run_id, owner = str(uuid.uuid4()), str(uuid.uuid4())
        start(stack, work / "api.log", [str(api)], env)
        wait_for(lambda: http(api_url, "/health/ready")[0] == 200, 30, "API readiness")
        def sql(statement):
            return subprocess.check_output(
                [psql, "-XAtq", "-v", "ON_ERROR_STOP=1", db_url, "-c", statement],
                text=True,
            ).strip()

        sql(f"INSERT INTO train_runs VALUES ('{run_id}', 'STORAGE-DRILL', current_date+1, 2); "
            f"INSERT INTO seats SELECT '{run_id}', generate_series(1,3)")
        token = subprocess.check_output([str(api), "issue-session", owner], env=env, text=True).strip()
        payload = {"run_id": run_id, "from_stop": 0, "to_stop": 1, "passengers": 2}
        key = "group-hold"
        earlier_key = "acknowledged-hold"
        earlier_payload = dict(payload, passengers=1)
        earlier_status, earlier = http(api_url, "/v1/holds", token, earlier_key, earlier_payload)
        assert earlier_status == 200, (earlier_status, earlier)

        if args.bounded_volume:
            # The last write of the booking transaction touches a fresh relation
            # on the private mount. Its first page allocation must hit ENOSPC.
            sql(f"CREATE TABLESPACE bounded_test LOCATION '{bounded}'")
            sql("CREATE TABLE storage_probe (touched boolean) TABLESPACE bounded_test")
            trigger_body = "INSERT INTO storage_probe VALUES (true); RETURN NEW;"
        else:
            trigger_body = "RAISE disk_full USING MESSAGE = 'injected SQLSTATE 53100';"
        sql(f"""
            CREATE FUNCTION storage_failure() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN {trigger_body} END $$;
            CREATE TRIGGER storage_failure BEFORE INSERT ON outbox_events
            FOR EACH ROW EXECUTE FUNCTION storage_failure()
        """)
        if args.bounded_volume:
            filler = fill_tmpfs(bounded, 16)
        failed_status, failed_body = http(api_url, "/v1/holds", token, key, payload)
        assert failed_status == 503, (failed_status, failed_body)
        if args.bounded_volume:
            assert "No space left on device" in (work / "postgres.log").read_text()

        def counts(idempotency_key):
            return sql(f"""
                SELECT count(DISTINCT b.id), count(DISTINCT s.seat_no), count(DISTINCT c.seat_no),
                       count(DISTINCT e.event_id)
                FROM (SELECT id FROM bookings WHERE idempotency_key='{idempotency_key}') b
                LEFT JOIN booking_seats s ON s.booking_id=b.id
                LEFT JOIN seat_segment_claims c ON c.booking_id=b.id
                LEFT JOIN outbox_events e ON e.booking_id=b.id
            """)

        assert counts(key) == "0|0|0|0"
        assert counts(earlier_key) == "1|1|1|1"
        if args.bounded_volume:
            filler.unlink()
        sql("DROP TRIGGER storage_failure ON outbox_events; DROP FUNCTION storage_failure()")
        status, held = http(api_url, "/v1/holds", token, key, payload)
        assert status == 200, (status, held)
        pg_stop("immediate")
        pg_start()
        wait_for(lambda: http(api_url, "/health/ready")[0] == 200, 30, "API readiness after restart")
        for original, original_key, body, expected in (
            (earlier, earlier_key, earlier_payload, "1|1|1|1"),
            (held, key, payload, "1|2|2|1"),
        ):
            replay_status, replay = http(api_url, "/v1/holds", token, original_key, body)
            assert replay_status == 200 and replay["id"] == original["id"], (replay_status, replay)
            assert counts(original_key) == expected, counts(original_key)
        print(json.dumps({"mode": "bounded_tmpfs_tablespace" if args.bounded_volume else "sqlstate_simulation",
                          "bounded_volume_mib": 16 if args.bounded_volume else None,
                          "sqlstate": "53100", "failed_status": failed_status,
                          "failed_transaction_residue": 0, "acknowledged_holds_replayed": 2,
                          "group_claims_after_crash_recovery": 2}))


if __name__ == "__main__":
    main()
