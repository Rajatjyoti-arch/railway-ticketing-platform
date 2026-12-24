"""Verify a live outbox alert and recovery against disposable PostgreSQL and Kafka."""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from urllib.parse import urlencode
from urllib.request import Request, urlopen
import uuid

from vm_lab import free_port

ROOT = Path(__file__).resolve().parents[1]


def wait_for(check, seconds, description):
    for _ in range(seconds):
        try:
            result = check()
            if result:
                return result
        except OSError:
            pass
        time.sleep(1)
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


def main():
    db = os.environ["DATABASE_URL"]
    brokers = os.environ["KAFKA_BROKERS"]
    api = Path(os.environ.get("RAILWAY_BIN", ROOT / "target/release/railway-api")).resolve()
    schema = "alert_drill_" + uuid.uuid4().hex
    topic = os.environ["DRILL_KAFKA_TOPIC"]
    broker_start = os.environ.get("DRILL_KAFKA_START_SCRIPT")
    api_port, prom_port = free_port(), free_port()
    api_url = f"http://127.0.0.1:{api_port}"
    prom_url = f"http://127.0.0.1:{prom_port}"
    scoped_db = db + ("&" if "?" in db else "?") + urlencode({"options[search_path]": schema})
    env = dict(os.environ, DATABASE_URL=scoped_db, BIND_ADDR=f"127.0.0.1:{api_port}", REQUIRE_TRAVELLERS="false",
               KAFKA_BROKERS=brokers, KAFKA_TOPIC=topic, RUST_LOG="warn", MOCK_PAYMENT_OUTCOME="capture")

    def sql(query, scoped=False):
        cli_env = dict(os.environ, PGOPTIONS=f"-csearch_path={schema}") if scoped else os.environ
        return subprocess.check_output(["psql", "-XAtq", "-v", "ON_ERROR_STOP=1", db, "-c", query],
                                       text=True, env=cli_env).strip()

    sql(f"CREATE SCHEMA {schema}")
    try:
        with tempfile.TemporaryDirectory(prefix="rail-alert-") as tmp, ExitStack() as stack:
            work = Path(tmp)
            rules = ROOT / "ops/observability/railway-rules.yaml"
            config = (ROOT / "ops/observability/prometheus.yaml").read_text()
            config = config.replace("/etc/prometheus/railway-rules.yaml", json.dumps(str(rules)))
            config = config.replace("127.0.0.1:8080", f"127.0.0.1:{api_port}")
            (work / "prometheus.yaml").write_text(config)
            start(stack, work/"api.log", [api], env)
            start(stack, work/"prometheus.log",
                  ["prometheus", f"--config.file={work/'prometheus.yaml'}",
                   f"--web.listen-address=127.0.0.1:{prom_port}", f"--storage.tsdb.path={work/'tsdb'}"],
                  env)
            wait_for(lambda: urlopen(api_url+"/health/ready", timeout=2).read(), 20, "API readiness")
            token = subprocess.check_output([api, "issue-session", str(uuid.uuid4())],
                                            env=env, text=True).strip()
            run = str(uuid.uuid4())
            sql(f"""INSERT INTO train_runs VALUES('{run}','ALERT',current_date+1,2);
                    INSERT INTO seats(run_id,seat_no) VALUES('{run}',1);""", True)

            def request(path, body=None):
                headers = {"Authorization": f"Bearer {token}", "Content-Type": "application/json",
                           "Idempotency-Key": "alert-drill"}
                data = json.dumps(body).encode() if body is not None else None
                with urlopen(Request(api_url+path, data, headers), timeout=3) as response:
                    return json.load(response)

            def firing():
                with urlopen(prom_url+"/api/v1/alerts", timeout=3) as response:
                    alerts = json.load(response)["data"]["alerts"]
                return any(a["state"] == "firing" and a["labels"]["alertname"] == "RailwayWorkBacklogOld"
                           and a["labels"].get("work") == "outbox" for a in alerts)

            if broker_start:
                start(stack, work/"relay.log", [api, "publish-outbox"], env)
            began = time.monotonic()
            held = request("/v1/holds", dict(run_id=run, from_stop=0, to_stop=1, passengers=1))
            booking = "/v1/bookings/"+held["id"]
            request(booking+"/checkout", {})
            wait_for(lambda: request(booking)["state"] == "CONFIRMED", 15, "payment confirmation")
            assert sql("SELECT count(*) FROM outbox_events WHERE published_at IS NULL", True) == "2"
            wait_for(firing, 150, "outbox backlog firing")
            detected = time.monotonic()
            if broker_start:
                start(stack, work/"broker.log", [broker_start], env)
            else:
                start(stack, work/"relay.log", [api, "publish-outbox"], env)
            wait_for(lambda: sql("SELECT count(*) FROM outbox_events WHERE published_at IS NULL", True) == "0",
                     55, "outbox drain")
            wait_for(lambda: not firing(), 55, "alert clearance")
            assert request(booking)["state"] == "CONFIRMED"
            assert sql("SELECT (SELECT count(*) FROM payments WHERE state='PAID'), "
                       "(SELECT count(*) FROM seat_segment_claims)", True) == "1|1"
            print(json.dumps({"peak_unpublished_events": 2, "alert_fired": True,
                              "seconds_to_firing": round(detected-began, 2),
                              "recovered_dependency": "broker" if broker_start else "relay",
                              "seconds_from_recovery_start_to_clearance": round(time.monotonic()-detected, 2),
                              "confirmed_booking_retained": True}))
    finally:
        sql(f"DROP SCHEMA {schema} CASCADE")


if __name__ == "__main__":
    main()
