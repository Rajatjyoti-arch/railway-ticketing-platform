"""Exercise API behavior through complete loss and return of a private PostgreSQL cluster."""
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
    required = ("initdb", "pg_ctl", "psql")
    missing = [tool for tool in required if not shutil.which(tool)]
    if missing:
        raise RuntimeError("missing PostgreSQL tools: " + ", ".join(missing))
    api = Path(os.environ.get("RAILWAY_BIN", ROOT / "target/release/railway-api")).resolve()
    if not api.is_file():
        raise RuntimeError(f"API binary not found: {api}")
    pg_port, api_port = free_port(), free_port()
    api_url = f"http://127.0.0.1:{api_port}"
    with tempfile.TemporaryDirectory(prefix="rail-db-reconnect-") as tmp, ExitStack() as stack:
        work = Path(tmp)
        data, socket_dir = work / "pgdata", work / "socket"
        socket_dir.mkdir(mode=0o700)
        pg_ctl = shutil.which("pg_ctl")
        initdb = shutil.which("initdb")
        psql = shutil.which("psql")
        subprocess.run([initdb, "-D", str(data), "--auth-local=trust", "--auth-host=reject"], check=True,
                       stdout=subprocess.DEVNULL)
        pg_opts = f"-h '' -k {socket_dir} -p {pg_port}"
        pg_env = dict(os.environ, TZ="UTC")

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
        run_id, owner1, owner2 = (str(uuid.uuid4()) for _ in range(3))
        start(stack, work / "api.log", [str(api)], env)
        wait_for(lambda: http(api_url, "/health/ready")[0] == 200, 30, "API readiness")
        subprocess.run([psql, "-X", "-v", "ON_ERROR_STOP=1", db_url, "-c",
                        f"INSERT INTO train_runs VALUES ('{run_id}', 'DB-DRILL', current_date+1, 2); "
                        f"INSERT INTO seats VALUES ('{run_id}', 1), ('{run_id}', 2);"], check=True,
                       stdout=subprocess.DEVNULL)
        token1 = subprocess.check_output([api, "issue-session", owner1], env=env, text=True).strip()
        token2 = subprocess.check_output([api, "issue-session", owner2], env=env, text=True).strip()
        payload = {"run_id": run_id, "from_stop": 0, "to_stop": 1, "passengers": 1}
        key = "db-reconnect-" + uuid.uuid4().hex
        status, original = http(api_url, "/v1/holds", token1, key, payload)
        assert status == 200, (status, original)
        booking_id = original["id"]
        assert http(api_url, "/health/live")[0] == 200

        pg_stop("immediate")
        assert http(api_url, "/health/live")[0] == 200, "API liveness failed during database outage"
        assert http(api_url, "/health/ready")[0] == 503, "readiness did not fail during database outage"
        retry_status, retry_body = http(api_url, "/v1/holds", token1, key, payload)
        assert retry_status == 503, (retry_status, retry_body)

        pg_start()
        wait_for(lambda: http(api_url, "/health/ready")[0] == 200, 30, "API readiness recovery")
        replay_status, replay = http(api_url, "/v1/holds", token1, key, payload)
        assert replay_status == 200 and replay["id"] == booking_id, (replay_status, replay)
        fresh_status, fresh = http(api_url, "/v1/holds", token2, key + "-fresh", payload)
        assert fresh_status == 200 and fresh["id"] != booking_id, (fresh_status, fresh)
        claims = subprocess.check_output([psql, "-XAtq", "-v", "ON_ERROR_STOP=1", db_url, "-c",
            f"SELECT count(*),count(DISTINCT booking_id),count(DISTINCT seat_no) FROM seat_segment_claims WHERE booking_id IN ('{booking_id}', '{fresh['id']}')"],
            text=True).strip()
        assert claims == "2|2|2", claims
        print(json.dumps({"api_survived": True, "readiness_failed_during_outage": True,
                          "outage_retry_status": retry_status, "original_hold_replayed": True,
                          "claims_after_recovery": 2, "fresh_hold_succeeded": True}))


if __name__ == "__main__":
    main()
