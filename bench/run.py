"""Run the k6 spike in a fresh schema, audit each booking and optionally drill a restore."""
import argparse
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import time
from urllib.parse import urlencode
import urllib.request
import uuid

ROOT = Path(__file__).resolve().parents[1]

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runs", type=int, choices=[1, 4], default=1)
    parser.add_argument("--seats", type=int, default=256)
    parser.add_argument("--restore", action="store_true")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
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
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        url = "http://127.0.0.1:" + str(port)
        db_url = base + ("&" if "?" in base else "?") + urlencode({"options[search_path]":schema})
        env = dict(os.environ, DATABASE_URL=db_url, BIND_ADDR=f"127.0.0.1:{port}", RUST_LOG="warn", MOCK_PAYMENT_OUTCOME="capture")
        env.pop("REDIS_URL", None)
        process = None
        try:
            process = subprocess.Popen([api], env=env)
            for _ in range(100):
                if process.poll() is not None:
                    raise RuntimeError("API exited before readiness")
                try:
                    with urllib.request.urlopen(url+"/health/ready",timeout=1): break
                except OSError: time.sleep(.1)
            else: raise TimeoutError("API readiness")
            runs = [str(uuid.uuid4()) for _ in range(args.runs)]
            for i, run in enumerate(runs):
                sql(f"INSERT INTO train_runs VALUES ('{run}','BENCH{i}','2030-01-01',4);"
                    f"INSERT INTO seats SELECT '{run}',generate_series(1,{args.seats});")
                subprocess.run([api,"enable-sale",run,"8","1000"],env=env,check=True)
            users = [secrets.token_hex(32) for _ in range(256)]
            rows = ",".join(f"(sha256(convert_to('{token}','UTF8')),gen_random_uuid(),now()+interval '1 hour')" for token in users)
            sql("INSERT INTO api_sessions VALUES "+rows)
            fixture = work/"fixture.json"
            fixture.write_text(json.dumps(dict(runs=runs,users=users)))
            metrics = work/"summary.json"
            start=time.monotonic()
            subprocess.run(["k6","run","--no-usage-report","--quiet",str(ROOT/"bench/spike.js")],
                           env=dict(os.environ,FIXTURE=str(fixture),SUMMARY=str(metrics),BASE_URL=url),check=True)
            for _ in range(100):
                if sql("SELECT count(*) FROM payments WHERE state='PENDING'") == "0": break
                time.sleep(.1)
            else: raise TimeoutError("payment drain")
            elapsed=time.monotonic()-start
            counts_query = """SELECT json_build_object(
              'registered',(SELECT count(*) FROM queue_entries),
              'redeemed',(SELECT count(*) FROM queue_entries WHERE used),
              'bookings',(SELECT count(*) FROM bookings),
              'confirmed_tickets',(SELECT coalesce(sum(passengers),0) FROM bookings WHERE state='CONFIRMED'),
              'paid',(SELECT count(*) FROM payments WHERE state='PAID'),
              'claims',(SELECT count(*) FROM seat_segment_claims),
              'outbox',(SELECT count(*) FROM outbox_events),
              'incomplete_confirmations',(SELECT count(*) FROM bookings b WHERE state='CONFIRMED'
                AND passengers*(to_stop-from_stop)<>(SELECT count(*) FROM seat_segment_claims c WHERE c.booking_id=b.id)),
              'conflicting_histories',(SELECT count(*) FROM (SELECT b.run_id,s.seat_no,seg FROM bookings b
                JOIN booking_seats s ON s.booking_id=b.id CROSS JOIN LATERAL generate_series(b.from_stop,b.to_stop-1) seg
                GROUP BY b.run_id,s.seat_no,seg HAVING count(DISTINCT b.id)>1) collisions))"""
            counts=json.loads(sql(counts_query))
            assert counts["confirmed_tickets"]>0 and counts["paid"]==counts["confirmed_tickets"]==counts["bookings"]==counts["redeemed"], counts
            assert counts["incomplete_confirmations"]==counts["conflicting_histories"]==0,counts
            assert counts["claims"]==3*counts["bookings"] and counts["outbox"]==2*counts["bookings"],counts
            with urllib.request.urlopen(url+"/metrics",timeout=3) as response:
                assert b'railway_http_duration_seconds_bucket' in response.read()
            process.terminate()
            process.wait(timeout=10)
            report=dict(runs=len(runs),seats_per_run=args.seats,elapsed_seconds=elapsed,
                        audited=counts,metrics=json.loads(metrics.read_text()))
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
            if process and process.poll() is None:
                process.terminate()
                process.wait(timeout=10)
            sql("DROP SCHEMA IF EXISTS "+schema+" CASCADE",False)

if __name__=="__main__":
    main()
