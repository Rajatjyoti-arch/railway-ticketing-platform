"""Run the k6 spike in a fresh schema, audit each booking and optionally drill a restore."""
import argparse
import base64
from contextlib import ExitStack
import json
import os
from pathlib import Path
import re
import secrets
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlencode
import urllib.request
import uuid

ROOT = Path(__file__).resolve().parents[1]

def ready(url):
    try:
        with urllib.request.urlopen(url + "/health/ready", timeout=1):
            return True
    except OSError:
        return False

def vm_apis(work, api, db_url, guests):
    sys.path.insert(0, str(ROOT / "scripts"))
    import vm_lab

    urls = []
    for index in range(2):
        vm = vm_lab.Guest(work, f"rail-api-{index + 1}")
        vm.program(api)
        port = vm_lab.free_port()
        url = f"http://127.0.0.1:{port}"
        workload = (
            f"export DATABASE_URL={shlex.quote(vm_lab.guest_url(db_url))}\n"
            "export BIND_ADDR=0.0.0.0:8080 RUST_LOG=warn MOCK_PAYMENT_OUTCOME=capture\n"
            f"exec /usr/bin/{shlex.quote(api.name)}\n"
        )
        process = guests.enter_context(vm.run(workload, forward=f",hostfwd=tcp:127.0.0.1:{port}-:8080"))
        vm.wait(process, lambda: ready(url))
        urls.append(url)
    return urls

def vm_k6(work, urls, fixture, guests):
    import vm_lab

    loaders = []
    k6 = Path(shutil.which("k6"))
    for index in range(2):
        vm = vm_lab.Guest(work, f"rail-load-{index + 1}")
        vm.program(k6)
        vm.put(ROOT / "bench/spike.js", "/spike.js")
        users = fixture["users"][256*index:256*(index+1)]
        (vm.root / "fixture.json").write_text(json.dumps(dict(fixture, users=users)))
        loaders.append(vm)
    # The guests have independent networking. Each generator alternates between both API replicas.
    endpoints = shlex.quote(",".join(vm_lab.guest_url(url) for url in urls))
    workload = (
        f"export BASE_URL={endpoints} FIXTURE=/fixture.json SUMMARY=/summary.json\n"
        "k6 run --no-usage-report --quiet /spike.js\n"
        "printf 'RAIL_SUMMARY='; base64 -w 0 /summary.json; printf '\\n'\n"
        "poweroff -f\n"
    )
    processes = [guests.enter_context(vm.run(workload)) for vm in loaders]
    result = {}
    for vm, process in zip(loaders, processes):
        process.wait(timeout=110)
        log = vm.log.read_text(errors="replace")
        records = [line.removeprefix("RAIL_SUMMARY=") for line in log.splitlines()
                   if line.startswith("RAIL_SUMMARY=")]
        if process.returncode or len(records) != 1:
            raise RuntimeError(f"{vm.name} did not finish successfully:\n{log[-3500:]}")
        result[vm.name] = json.loads(base64.b64decode(records[0], validate=True))
    return result

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runs", type=int, choices=[1, 4], default=1)
    parser.add_argument("--seats", type=int, default=256)
    parser.add_argument("--restore", action="store_true")
    parser.add_argument("--vm", action="store_true", help="Run two API and two k6 Linux guests")
    parser.add_argument("--tatkal", action="store_true", help="Book configured 3A Tatkal inventory")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--mixed", action="store_true", help="90-second local workload against two API replicas")
    parser.add_argument("--degraded", action="store_true", help="Add mock database payment latency and kill one replica midway")
    args = parser.parse_args()
    if args.mixed and (args.vm or args.restore or args.runs != 4 or args.seats < 400):
        parser.error("--mixed needs four local runs with at least 400 seats each")
    if args.degraded and not args.mixed:
        parser.error("--degraded requires --mixed")
    if args.seats < 1:
        parser.error("seats must be positive")
    base = os.environ["DATABASE_URL"]
    schema = "bench_" + uuid.uuid4().hex
    api = Path(os.environ.get("RAILWAY_BIN", ROOT / "target/release/railway-api")).resolve()
    def sql(statement, scoped=True):
        env = dict(os.environ)
        if scoped:
            env["PGOPTIONS"] = "-csearch_path=" + schema
        return subprocess.check_output(["psql", "-XAtq", "-v", "ON_ERROR_STOP=1", base], input=statement,
                                       text=True, env=env).strip()
    sql("CREATE SCHEMA " + schema, False)
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as guests:
        work = Path(tmp)
        def local_endpoint():
            with socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                port = listener.getsockname()[1]
            return f"http://127.0.0.1:{port}", f"127.0.0.1:{port}"
        url, address = local_endpoint()
        db_url = base + ("&" if "?" in base else "?") + urlencode({"options[search_path]":schema})
        env = dict(os.environ, DATABASE_URL=db_url, BIND_ADDR=address, RUST_LOG="warn", MOCK_PAYMENT_OUTCOME="capture")
        env.pop("REDIS_URL", None)
        processes = []
        try:
            if args.vm:
                urls = vm_apis(work, api, db_url, guests)
            else:
                urls = []
                for endpoint, bind in [(url, address)] + ([local_endpoint()] if args.mixed else []):
                    process = subprocess.Popen([api], env=dict(env, BIND_ADDR=bind))
                    processes.append(process)
                    for _ in range(100):
                        if process.poll() is not None:
                            raise RuntimeError("API exited before readiness")
                        if ready(endpoint):
                            break
                        time.sleep(.1)
                    else:
                        raise TimeoutError("API readiness")
                    urls.append(endpoint)
            runs = [str(uuid.uuid4()) for _ in range(args.runs)]
            travel_class = "3A" if args.tatkal else "SL"
            for i, run in enumerate(runs):
                sql(f"INSERT INTO train_runs VALUES ('{run}','BENCH{i}',CURRENT_DATE,4);"
                    "INSERT INTO seats(run_id,seat_no,travel_class) "
                    f"SELECT '{run}',generate_series(1,{args.seats}),'{travel_class}';"
                    f"INSERT INTO run_stops(run_id,stop_index,station_code,departure_at) "
                    f"VALUES ('{run}',0,'START',now()+interval '1 hour'),('{run}',3,'END',NULL);")
                if args.tatkal:
                    subprocess.run([api, "configure-tatkal", run, travel_class, "0", "3",
                                    *map(str, range(1, args.seats + 1))], env=env, check=True)
                subprocess.run([api,"enable-sale",run,"8","1000"],env=env,check=True)
            if args.degraded:
                sql("""CREATE FUNCTION slow_mock_capture() RETURNS trigger LANGUAGE plpgsql AS $$
                    BEGIN PERFORM pg_sleep(0.25); RETURN NEW; END $$;
                    CREATE TRIGGER slow_mock_capture BEFORE INSERT ON mock_charges
                    FOR EACH ROW EXECUTE FUNCTION slow_mock_capture();""")
            users = [secrets.token_hex(32) for _ in range(1520 if args.mixed else 512 if args.vm else 256)]
            rows = ",".join(f"(sha256(convert_to('{token}','UTF8')),gen_random_uuid(),now()+interval '1 hour')" for token in users)
            sql("INSERT INTO api_sessions VALUES "+rows)
            if args.tatkal:
                sql("INSERT INTO tatkal_eligible_accounts SELECT owner_id FROM api_sessions")
            fixture = dict(runs=runs, users=users, origin_date=sql("SELECT CURRENT_DATE"),
                           pool={"class": travel_class, "quota": "TATKAL"} if args.tatkal else {})
            start = time.monotonic()
            if args.vm:
                metrics = vm_k6(work, urls, fixture, guests)
            else:
                fixture_path = work/"fixture.json"
                fixture_path.write_text(json.dumps(fixture))
                summary = work/"summary.json"
                loader_env = dict(os.environ, FIXTURE=str(fixture_path), SUMMARY=str(summary),
                                  BASE_URL=",".join(urls), MIXED=str(int(args.mixed)))
                samples = []
                replica_killed_at = None
                with subprocess.Popen(["k6", "run", "--no-usage-report", "--quiet", str(ROOT/"bench/spike.js")],
                                      env=loader_env) as loader:
                    while loader.poll() is None:
                        if args.mixed:
                            age = time.monotonic() - start
                            if args.degraded and replica_killed_at is None and age >= 45:
                                processes[0].kill()
                                processes[0].wait(timeout=5)
                                replica_killed_at = age
                            counts = sql("""SELECT
                                (SELECT count(*) FROM queue_entries WHERE expires_at IS NULL),
                                (SELECT count(*) FROM payments WHERE state IN ('PENDING','REFUND_PENDING'))""")
                            waiting, payment_work = map(int, counts.split("|"))
                            samples.append(dict(elapsed_seconds=round(age, 2), waiting=waiting, payment_work=payment_work))
                        time.sleep(1)
                    if loader.returncode:
                        raise subprocess.CalledProcessError(loader.returncode, loader.args)
                metrics = json.loads(summary.read_text())
            for _ in range(100):
                if sql("SELECT count(*) FROM payments WHERE state IN ('PENDING','REFUND_PENDING')") == "0": break
                time.sleep(.1)
            else: raise TimeoutError("payment drain")
            elapsed=time.monotonic()-start
            counts_query = """SELECT json_build_object(
              'registered',(SELECT count(*) FROM queue_entries),
              'redeemed',(SELECT count(*) FROM queue_entries WHERE used),
              'bookings',(SELECT count(*) FROM bookings),
              'confirmed_tickets',(SELECT coalesce(sum(passengers),0) FROM bookings WHERE state='CONFIRMED'),
              'cancelled',(SELECT count(*) FROM bookings WHERE state='CANCELLED'),
              'refunded',(SELECT count(*) FROM payments WHERE state='REFUNDED'),
              'invalid_booking_payment_pairs',(SELECT count(*) FROM bookings b LEFT JOIN payments p ON p.booking_id=b.id
                  WHERE NOT coalesce((b.state='CONFIRMED' AND p.state='PAID')
                      OR (b.state='CANCELLED' AND p.state='REFUNDED'),false)),
              'paid',(SELECT count(*) FROM payments WHERE state='PAID'),
              'claims',(SELECT count(*) FROM seat_segment_claims),
              'outbox',(SELECT count(*) FROM outbox_events),
              'incomplete_confirmations',(SELECT count(*) FROM bookings b WHERE state='CONFIRMED'
                AND passengers*(to_stop-from_stop)<>(SELECT count(*) FROM seat_segment_claims c WHERE c.booking_id=b.id)),
              'conflicting_histories',(SELECT count(*) FROM (SELECT b.run_id,s.seat_no,seg FROM bookings b
                JOIN booking_seats s ON s.booking_id=b.id CROSS JOIN LATERAL generate_series(b.from_stop,b.to_stop-1) seg
                WHERE b.state='CONFIRMED' GROUP BY b.run_id,s.seat_no,seg HAVING count(DISTINCT b.id)>1) collisions))"""
            counts=json.loads(sql(counts_query))
            assert counts["confirmed_tickets"]>0 and counts["paid"]==counts["confirmed_tickets"], counts
            assert counts["bookings"]==counts["redeemed"]==counts["confirmed_tickets"]+counts["cancelled"], counts
            assert counts["invalid_booking_payment_pairs"]==0 and counts["refunded"]==counts["cancelled"], counts
            assert counts["incomplete_confirmations"]==counts["conflicting_histories"]==0,counts
            assert counts["claims"]==3*counts["confirmed_tickets"] and counts["outbox"]==2*counts["bookings"]+counts["cancelled"],counts
            if args.tatkal:
                assert int(sql("SELECT count(*) FROM bookings WHERE travel_class='3A' AND quota='TATKAL'")) == counts["bookings"], counts
            loaders = metrics.values() if args.vm else [metrics]

            def total(metric):
                return sum(loader.get(metric, {}).get("count", 0) for loader in loaders)

            outcomes = dict(iterations=total("iterations"), checkout_accepted=total("checkout_accepted"),
                            confirmed=total("confirmed"), inventory_unavailable=total("inventory_unavailable"),
                            failed=total("journey_failed"))
            expected = int(sql(f"""SELECT coalesce(sum(least(registered,{args.seats})),0)
                FROM (SELECT count(*) registered FROM queue_entries GROUP BY run_id) per_run"""))
            assert outcomes["iterations"] == counts["registered"] > 0, (outcomes, counts)
            assert outcomes["failed"] == 0, outcomes
            assert outcomes["checkout_accepted"] == outcomes["confirmed"] == counts["bookings"] == expected, (outcomes, counts, expected)
            if args.mixed:
                assert metrics["cancelled"]["count"] == counts["cancelled"]
                assert metrics["mixed_reads_ok"]["count"] > 0
                assert not args.degraded or metrics["replica_fallback"]["count"] > 0
            assert outcomes["inventory_unavailable"] == outcomes["iterations"] - expected, (outcomes, expected)
            replica_successful_hold_responses = []
            for endpoint in (urls if not args.degraded else urls[1:]):
                with urllib.request.urlopen(endpoint+"/metrics",timeout=3) as response:
                    scrape = response.read().decode()
                match = re.search(
                    r'^railway_http_duration_seconds_count\{route="/v1/holds",status="200"\} (\d+)$',
                    scrape, re.MULTILINE)
                assert match, f"{endpoint} did not serve a successful hold"
                replica_successful_hold_responses.append(int(match[1]))
            if not args.degraded:
                assert sum(replica_successful_hold_responses) == 2 * counts["bookings"]
            guests.close()
            for process in processes:
                if process.poll() is None:
                    process.terminate()
                    process.wait(timeout=10)
            report=dict(runs=len(runs),seats_per_run=args.seats,elapsed_seconds=elapsed,
                        audited=counts,outcomes=outcomes,expected_confirmations=expected,metrics=metrics)
            if args.mixed:
                report.update(workload="mixed", arrival_rate=16, duration_seconds=90,
                              api_replicas=2, physical_hosts=1, queue_samples=samples,
                              injected_capture_delay_ms=250 if args.degraded else 0,
                              replica_killed_at_seconds=replica_killed_at)
            if args.tatkal:
                report["class"] = travel_class
                report["quota"] = "TATKAL"
            if args.vm:
                report["topology"] = {"api_guests": 2, "k6_guests": 2, "postgres_hosts": 1, "physical_hosts": 1}
                report["successful_hold_responses_by_replica"] = replica_successful_hold_responses
            if args.restore:
                dump=work/"fixture.dump"
                subprocess.run(["pg_dump",base,"-Fc","--schema",schema,"-f",dump],check=True)
                # Preserve the source under a unique name. pg_restore recreates its original name.
                source=schema+"_source"
                sql(f"ALTER SCHEMA {schema} RENAME TO {source}",False)
                try:
                    started=time.monotonic()
                    subprocess.run(["pg_restore","--single-transaction","--exit-on-error","-d",base,dump],check=True)
                    assert json.loads(sql(counts_query))==counts
                    report["restore_and_audit_seconds"]=time.monotonic()-started
                finally: sql("DROP SCHEMA "+source+" CASCADE",False)
            args.output.write_text(json.dumps(report,indent=2)+"\n")
            print(json.dumps(counts),f"elapsed={elapsed:.2f}s",args.output)
        finally:
            guests.close()
            for process in processes:
                if process.poll() is None:
                    process.terminate()
                    process.wait(timeout=10)
            sql("DROP SCHEMA IF EXISTS "+schema+" CASCADE",False)

if __name__=="__main__":
    main()
