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

def process_usage(processes):
    usage = []
    for replica, process in enumerate(processes):
        proc = Path("/proc") / str(process.pid)
        try:
            status = (proc / "status").read_text()
            resident = re.search(r"^VmRSS:\s+(\d+) kB", status, re.MULTILINE)
            if resident:
                usage.append(dict(replica=replica, rss_kib=int(resident[1]),
                                  open_fds=len(list((proc / "fd").iterdir()))))
        except FileNotFoundError:
            continue
    return usage


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runs", type=int, choices=[1, 4], default=1)
    parser.add_argument("--seats", type=int, default=256)
    parser.add_argument("--restore", action="store_true")
    parser.add_argument("--vm", action="store_true", help="Run two API and two k6 Linux guests")
    parser.add_argument("--tatkal", action="store_true", help="Book configured 3A Tatkal inventory")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--mixed", action="store_true", help="Local mixed workload against two API replicas")
    parser.add_argument("--degraded", action="store_true", help="Add mock database payment latency and kill one replica midway")
    parser.add_argument("--rate", type=int, default=16, help="Mixed offered arrivals per second (default: 16)")
    parser.add_argument("--duration", type=int, default=90, help="Mixed workload duration in seconds (default: 90)")
    parser.add_argument("--accounts", type=int, default=1520,
                        help="Synthetic mixed-workload accounts (default: 1520; maximum: 50000)")
    parser.add_argument("--grants-per-run", type=int, default=8,
                        help="Mixed fixture admission grants per train per second (default: 8)")
    parser.add_argument("--peers", type=int, default=1,
                        help="Synthetic client peers distributed through the private loopback fixture (default: 1)")
    parser.add_argument("--cooldown", type=int, default=0, help="Observe mixed replicas after traffic stops (0–30 seconds)")
    args = parser.parse_args()
    if args.mixed and (args.vm or args.restore or args.runs != 4 or args.seats < 400):
        parser.error("--mixed needs four local runs with at least 400 seats each")
    if args.degraded and not args.mixed:
        parser.error("--degraded requires --mixed")
    if not args.mixed and (args.rate != 16 or args.duration != 90 or args.cooldown
                           or args.accounts != 1520 or args.grants_per_run != 8 or args.peers != 1):
        parser.error("--rate, --duration, --cooldown, --accounts, --grants-per-run and --peers require --mixed")
    if args.seats < 1:
        parser.error("seats must be positive")
    if not 1 <= args.rate <= 256:
        parser.error("--rate must be between 1 and 256")
    if not 1 <= args.duration <= 3600:
        parser.error("--duration must be between 1 and 3600 seconds")
    if not 1 <= args.accounts <= 50000:
        parser.error("--accounts must be between 1 and 50000")
    if not 1 <= args.grants_per_run <= 64:
        parser.error("--grants-per-run must be between 1 and 64")
    if not 1 <= args.peers <= 1024:
        parser.error("--peers must be between 1 and 1024")
    if args.mixed and args.accounts < args.duration:
        parser.error("--accounts must cover at least one arrival per second of duration")
    if not 0 <= args.cooldown <= 30:
        parser.error("--cooldown must be between 0 and 30 seconds")
    requested_rate = args.rate
    rate_limit = min(256, args.accounts // args.duration)
    args.rate = min(requested_rate, rate_limit)
    rate_limit_reason = None
    if args.rate < requested_rate:
        rate_limit_reason = f"account fixture supports at most {args.accounts} arrivals"
        print(f"mixed offered rate limited: requested={requested_rate}/s effective={args.rate}/s ({rate_limit_reason})",
              file=sys.stderr)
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
        env = dict(os.environ, DATABASE_URL=db_url, BIND_ADDR=address, RUST_LOG="warn", MOCK_PAYMENT_OUTCOME="capture", REQUIRE_TRAVELLERS="false", CANCELLATION_RULES="full-refund", CHART_HOURS="0")
        env.pop("REDIS_URL", None)
        env.pop("TRUSTED_PROXY_IP", None)
        if args.peers > 1:
            env["TRUSTED_PROXY_IP"] = "127.0.0.1"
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
            # k6 may start one extra arrival at the boundary of its window.
            account_count = args.accounts + 1 if args.mixed else 512 if args.vm else 256
            queue_capacity = max(1000, (account_count + args.runs - 1) // args.runs)
            for i, run in enumerate(runs):
                sql(f"INSERT INTO train_runs VALUES ('{run}','BENCH{i}',CURRENT_DATE,4);"
                    "INSERT INTO seats(run_id,seat_no,travel_class) "
                    f"SELECT '{run}',generate_series(1,{args.seats}),'{travel_class}';"
                    f"INSERT INTO run_stops(run_id,stop_index,station_code,departure_at) "
                    f"VALUES ('{run}',0,'START',now()+interval '2 hours'),('{run}',3,'END',NULL);")
                if args.tatkal:
                    subprocess.run([api, "configure-tatkal", run, travel_class, "0", "3",
                                    *map(str, range(1, args.seats + 1))], env=env, check=True)
                subprocess.run([api, "enable-sale", run, str(args.grants_per_run), str(queue_capacity)],
                               env=env, check=True)
            if args.mixed:
                sql(f"UPDATE admission_clock SET global_limit={args.grants_per_run * args.runs}")
            if args.degraded:
                sql("""CREATE FUNCTION slow_mock_capture() RETURNS trigger LANGUAGE plpgsql AS $$
                    BEGIN PERFORM pg_sleep(0.25); RETURN NEW; END $$;
                    CREATE TRIGGER slow_mock_capture BEFORE INSERT ON mock_charges
                    FOR EACH ROW EXECUTE FUNCTION slow_mock_capture();""")
            users = [secrets.token_hex(32) for _ in range(account_count)]
            # Keep SQL statements bounded for long soaks while avoiding one INSERT per account.
            for offset in range(0, len(users), 2000):
                rows = ",".join(
                    f"(sha256(convert_to('{token}','UTF8')),gen_random_uuid(),now()+interval '2 hours')"
                    for token in users[offset:offset + 2000])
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
                                  BASE_URL=",".join(urls), MIXED=str(int(args.mixed)),
                                  RATE=str(args.rate), DURATION=str(args.duration), PEERS=str(args.peers))
                samples = []
                usage_before = process_usage(processes) if args.mixed else []
                replica_killed_at = None
                with subprocess.Popen(["k6", "run", "--no-usage-report", "--quiet", str(ROOT/"bench/spike.js")],
                                      env=loader_env) as loader:
                    while loader.poll() is None:
                        if args.mixed:
                            age = time.monotonic() - start
                            if args.degraded and replica_killed_at is None and age >= args.duration / 2:
                                processes[0].kill()
                                processes[0].wait(timeout=5)
                                replica_killed_at = age
                            counts = sql("""SELECT
                                (SELECT count(*) FROM queue_entries WHERE expires_at IS NULL),
                                (SELECT count(*) FROM payments WHERE state IN ('PENDING','REFUND_PENDING'))""")
                            waiting, payment_work = map(int, counts.split("|"))
                            samples.append(dict(elapsed_seconds=round(age, 2), waiting=waiting,
                                                payment_work=payment_work, api_usage=process_usage(processes)))
                        time.sleep(1)
                    if loader.returncode and not summary.exists():
                        raise subprocess.CalledProcessError(loader.returncode, loader.args)
                metrics = json.loads(summary.read_text())
                if args.mixed:
                    started = metrics.get("iterations", {}).get("count", 0)
                    confirmed = metrics.get("confirmed", {}).get("count", 0)
                    # Each completed mixed iteration makes exactly two logical reads.
                    # k6 counts the final result of each call, excluding intermediate retries.
                    read_check = dict(expected=2 * started,
                                      successful=metrics.get("mixed_reads_ok", {}).get("count", 0))
                    report = dict(
                        read_check=read_check, accepted=False, k6_exit_code=loader.returncode, workload="mixed",
                        requested_arrival_rate=requested_rate, arrival_rate=args.rate,
                        duration_seconds=args.duration, rate_limit_reason=rate_limit_reason,
                        grants_per_run=args.grants_per_run,
                        global_grants_per_second=args.grants_per_run * args.runs,
                        synthetic_peers=args.peers,
                        synthetic_accounts=account_count,
                        observed_completed_iterations=started, observed_confirmed=confirmed,
                        observed_dropped_iterations=metrics.get("dropped_iterations", {}).get("count", 0),
                        metrics=metrics, queue_samples=samples,
                    )
                    args.output.write_text(json.dumps(report, indent=2) + "\n")
                if loader.returncode and not args.mixed:
                    raise subprocess.CalledProcessError(loader.returncode, loader.args)
            payment_drain_completed = False
            for _ in range(100):
                if sql("SELECT count(*) FROM payments WHERE state IN ('PENDING','REFUND_PENDING')") == "0":
                    payment_drain_completed = True
                    break
                time.sleep(.1)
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
              'booking_payment_state_pairs',(SELECT coalesce(json_object_agg(pair, entries), '{}'::json)
                  FROM (SELECT b.state || '/' || coalesce(p.state, 'NO_PAYMENT') AS pair, count(*) AS entries
                        FROM bookings b LEFT JOIN payments p ON p.booking_id=b.id
                        GROUP BY 1) state_pairs),
              'paid',(SELECT count(*) FROM payments WHERE state='PAID'),
              'claims',(SELECT count(*) FROM seat_segment_claims),
              'outbox',(SELECT count(*) FROM outbox_events),
              'incomplete_confirmations',(SELECT count(*) FROM bookings b WHERE state='CONFIRMED'
                AND passengers*(to_stop-from_stop)<>(SELECT count(*) FROM seat_segment_claims c WHERE c.booking_id=b.id)),
              'conflicting_histories',(SELECT count(*) FROM (SELECT b.run_id,s.seat_no,seg FROM bookings b
                JOIN booking_seats s ON s.booking_id=b.id CROSS JOIN LATERAL generate_series(b.from_stop,b.to_stop-1) seg
                WHERE b.state='CONFIRMED' GROUP BY b.run_id,s.seat_no,seg HAVING count(DISTINCT b.id)>1) collisions))"""
            counts=json.loads(sql(counts_query))
            if args.mixed:
                report["audited"] = counts
                report["payment_drain_completed"] = payment_drain_completed
                args.output.write_text(json.dumps(report, indent=2) + "\n")
                if loader.returncode:
                    raise subprocess.CalledProcessError(loader.returncode, loader.args)
            if not payment_drain_completed:
                raise TimeoutError("payment drain")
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
                            failed=total("journey_failed"), dropped_iterations=total("dropped_iterations"))
            outcomes["conversion_rate"] = outcomes["confirmed"] / outcomes["iterations"] if outcomes["iterations"] else 0
            expected = int(sql(f"""SELECT coalesce(sum(least(registered,{args.seats})),0)
                FROM (SELECT count(*) registered FROM queue_entries GROUP BY run_id) per_run"""))
            assert outcomes["iterations"] == counts["registered"] > 0, (outcomes, counts)
            if args.mixed:
                assert abs(outcomes["iterations"] + outcomes["dropped_iterations"] - args.rate * args.duration) <= 1, outcomes
            assert outcomes["dropped_iterations"] == 0, outcomes
            assert outcomes["failed"] == 0, outcomes
            assert outcomes["checkout_accepted"] == outcomes["confirmed"] == counts["bookings"] == expected, (outcomes, counts, expected)
            if args.mixed:
                assert metrics["cancelled"]["count"] == counts["cancelled"]
                if read_check["successful"] != read_check["expected"]:
                    raise AssertionError(f"mixed search/availability deficit: {read_check}")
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
            if args.cooldown:
                time.sleep(args.cooldown)
                assert all(ready(endpoint) for endpoint in (urls[1:] if args.degraded else urls))
            usage_after = process_usage(processes) if args.mixed else []
            guests.close()
            for process in processes:
                if process.poll() is None:
                    process.terminate()
                    process.wait(timeout=10)
            report=dict(accepted=True,runs=len(runs),seats_per_run=args.seats,elapsed_seconds=elapsed,
                        audited=counts,outcomes=outcomes,expected_confirmations=expected,metrics=metrics)
            if args.mixed:
                report.update(workload="mixed", read_check=read_check, arrival_rate=args.rate, duration_seconds=args.duration,
                              requested_arrival_rate=requested_rate,
                              rate_configuration_limited=rate_limit_reason is not None,
                              rate_limit_reason=rate_limit_reason,
                              rate_limit_per_second=rate_limit, scheduled_arrivals=args.rate * args.duration,
                              synthetic_accounts=account_count,
                              maximum_arrivals=args.accounts,
                              grants_per_run=args.grants_per_run,
                              global_grants_per_second=args.grants_per_run * args.runs,
                              synthetic_peers=args.peers,
                              configured_vu_limit=min(512, max(32, args.rate * 8)),
                              dropped_iterations=total("dropped_iterations"),
                              api_replicas=2, physical_hosts=1, queue_samples=samples,
                              cooldown_seconds=args.cooldown, api_usage_before=usage_before, api_usage_after=usage_after,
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
