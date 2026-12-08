"""Exercise PostgreSQL primary-WAL ENOSPC and recovery on a private tmpfs."""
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
VOLUME_MIB = 128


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
    return process


def http(url, path, token=None, key=None, body=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    if key:
        headers["Idempotency-Key"] = key
    data = json.dumps(body).encode() if body is not None else None
    try:
        reply = urlopen(Request(url + path, data, headers), timeout=20)
    except HTTPError as error:
        reply = error
    with reply:
        raw = reply.read()
        if reply.headers.get_content_type() == "application/json":
            return reply.status, json.loads(raw)
        return reply.status, raw.decode(errors="replace")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bounded-volume", action="store_true",
                        help="run with primary pg_wal on a private 128 MiB tmpfs")
    args = parser.parse_args()
    if not args.bounded_volume:
        parser.error("--bounded-volume is required; this drill never uses host storage")
    if enter_mount_namespace(__file__, ["--bounded-volume"]):
        return

    pg_bin = Path(os.environ["PG_BIN"]) if os.environ.get("PG_BIN") else None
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
    with tempfile.TemporaryDirectory(prefix="rail-wal-volume-") as tmp, ExitStack() as stack:
        work = Path(tmp)
        wal = work / "wal-volume"
        mount_tmpfs(stack, wal, VOLUME_MIB)
        data, socket_dir = work / "pgdata", work / "socket"
        socket_dir.mkdir(mode=0o700)
        subprocess.run([initdb, "-D", str(data), "--waldir", str(wal),
                        "--auth-local=trust", "--auth-host=reject"], check=True,
                       stdout=subprocess.DEVNULL)
        assert (data / "pg_wal").is_symlink()
        assert (data / "pg_wal").resolve() == wal.resolve()
        pg_opts = f"-h '' -k {socket_dir} -p {pg_port}"
        pg_env = dict(os.environ, TZ="UTC", LC_ALL="C")

        def pg_start():
            subprocess.run([pg_ctl, "-D", str(data), "-l", str(work / "postgres.log"),
                            "-o", pg_opts, "-w", "start"], check=True, env=pg_env,
                           stdout=subprocess.DEVNULL)

        def pg_stop(mode):
            subprocess.run([pg_ctl, "-D", str(data), "-m", mode, "-w", "stop"],
                           check=True, env=pg_env, stdout=subprocess.DEVNULL)

        pg_start()
        stack.callback(lambda: pg_stop("immediate") if (data / "postmaster.pid").exists() else None)
        db_url = f"postgres:///postgres?{urlencode({'host': str(socket_dir), 'port': pg_port})}"
        env = dict(os.environ, DATABASE_URL=db_url, BIND_ADDR=f"127.0.0.1:{api_port}",
                   RUST_LOG="warn", MOCK_PAYMENT_OUTCOME="capture")
        for setting in ("REDIS_URL", "KAFKA_BROKERS", "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"):
            env.pop(setting, None)
        run_id, owner = str(uuid.uuid4()), str(uuid.uuid4())
        api_process = start(stack, work / "api.log", [str(api)], env)
        wait_for(lambda: http(api_url, "/health/ready")[0] == 200, 30, "API readiness")

        def sql(statement):
            return subprocess.check_output([psql, "-XAtq", "-v", "ON_ERROR_STOP=1",
                                            db_url, "-c", statement], text=True).strip()

        sql(f"INSERT INTO train_runs VALUES ('{run_id}', 'WAL-DRILL', current_date+1, 2); "
            f"INSERT INTO seats SELECT '{run_id}', generate_series(1,20)")
        token = subprocess.check_output([str(api), "issue-session", owner], env=env, text=True).strip()
        payload = {"run_id": run_id, "from_stop": 0, "to_stop": 1, "passengers": 1}
        prior_key, retry_key, fresh_key = "wal-prior-ack", "wal-failed-write", "wal-fresh-write"
        prior_status, prior = http(api_url, "/v1/holds", token, prior_key, payload)
        assert prior_status == 200, (prior_status, prior)

        sql("CREATE TABLE wal_payload (value text NOT NULL);")
        sql("""
            CREATE FUNCTION wal_volume_pressure() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN
              FOR i IN 1..3072 LOOP
                INSERT INTO wal_payload
                SELECT string_agg(encode(float8send(random()), 'hex'), '')
                FROM generate_series(1, 8192);
              END LOOP;
              RETURN NEW;
            END $$;
            CREATE TRIGGER wal_volume_pressure BEFORE INSERT ON outbox_events
            FOR EACH ROW EXECUTE FUNCTION wal_volume_pressure();
        """)

        filler = fill_tmpfs(wal, VOLUME_MIB)
        before = (work / "postgres.log").read_text(errors="replace")
        failed_status, failed_body = http(api_url, "/v1/holds", token, retry_key, payload)
        deadline = time.monotonic() + 15
        wal_log = ""
        new_log = ""
        while time.monotonic() < deadline:
            wal_log = (work / "postgres.log").read_text(errors="replace")
            new_log = wal_log[len(before):]
            if "No space left on device" in new_log:
                break
            time.sleep(0.2)
        assert "No space left on device" in new_log, (failed_status, failed_body, new_log[-3000:])
        assert "pg_wal" in new_log or "WAL" in new_log or "wal" in new_log, new_log[-3000:]
        assert failed_status == 503, (failed_status, failed_body)
        failed_observation = {"http_status": failed_status,
                              "response": failed_body,
                              "postgres_log": new_log[-1500:]}

        if api_process.poll() is None:
            api_process.terminate()
            api_process.wait(timeout=8)
        if (data / "postmaster.pid").exists():
            pg_stop("immediate")
        filler.unlink()
        pg_start()
        sql("DROP TRIGGER IF EXISTS wal_volume_pressure ON outbox_events; "
            "DROP FUNCTION IF EXISTS wal_volume_pressure(); DROP TABLE IF EXISTS wal_payload;")
        pre_retry_rows = sql(f"SELECT count(*) FROM bookings WHERE idempotency_key='{retry_key}'")
        assert pre_retry_rows == "0", pre_retry_rows
        api_process = start(stack, work / "api-after-restart.log", [str(api)], env)
        wait_for(lambda: http(api_url, "/health/ready")[0] == 200, 30, "API readiness after PostgreSQL restart")
        retry_status, retry = http(api_url, "/v1/holds", token, retry_key, payload)
        assert retry_status == 200, (retry_status, retry)
        replay_status, replay = http(api_url, "/v1/holds", token, retry_key, payload)
        assert replay_status == 200 and replay["id"] == retry["id"], (replay_status, replay)
        fresh_status, fresh = http(api_url, "/v1/holds", token, fresh_key, payload)
        assert fresh_status == 200, (fresh_status, fresh)
        prior_replay_status, prior_replay = http(api_url, "/v1/holds", token, prior_key, payload)
        assert prior_replay_status == 200 and prior_replay["id"] == prior["id"]
        sql("DROP TRIGGER IF EXISTS wal_volume_pressure ON outbox_events; "
            "DROP FUNCTION IF EXISTS wal_volume_pressure(); DROP TABLE IF EXISTS wal_payload;")
        booking_ids = (prior["id"], retry["id"], fresh["id"])
        assert len(set(booking_ids)) == 3, booking_ids
        id_list = ",".join(f"'{booking_id}'" for booking_id in booking_ids)
        audit = sql(f"""
            SELECT count(DISTINCT b.id) || '|' || count(DISTINCT bs.booking_id || ':' || bs.seat_no::text)
                   || '|' || count(DISTINCT c.booking_id || ':' || c.seat_no::text || ':' || c.segment::text)
                   || '|' || count(DISTINCT e.event_id)
            FROM bookings b
            LEFT JOIN booking_seats bs ON bs.booking_id=b.id
            LEFT JOIN seat_segment_claims c ON c.booking_id=b.id
            LEFT JOIN outbox_events e ON e.booking_id=b.id
            WHERE b.id IN ({id_list})
        """)
        assert audit == "3|3|3|3", audit
        log = (work / "postgres.log").read_text(errors="replace")
        print(json.dumps({"mode": "private_tmpfs_primary_wal", "volume_mib": VOLUME_MIB,
                          "prior_acknowledged_id": prior["id"], "failed_attempt": failed_observation,
                          "same_key_rows_before_retry": int(pre_retry_rows),
                          "same_key_recovered_id": retry["id"], "same_key_replay_id": replay["id"],
                          "fresh_write_id": fresh["id"], "prior_key_replay_id": prior_replay["id"],
                          "distinct_booking_ids": len(set(booking_ids)),
                          "durable_booking_seats_claims_events": audit,
                          "postgres_restarted_after_enospc": True,
                          "postgres_log_enospc": "No space left on device" in log}))


if __name__ == "__main__":
    main()
