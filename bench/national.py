#!/usr/bin/env python3
"""Load the national timetable the way visitors would, then audit every booking.

Needs k6 and a disposable local database filled by scripts/import-timetable.py.
It adds bookings to that database and starts two copies of the release build.
"""
import argparse, json, os, pathlib, secrets, socket, subprocess, sys, tempfile, time, urllib.parse, urllib.request

ROOT = pathlib.Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--searches", type=int, default=60, help="visitors searching per second")
parser.add_argument("--bookings", type=int, default=20, help="bookings per second")
parser.add_argument("--rush", type=int, default=100, help="people booking one new train at once")
parser.add_argument("--duration", type=int, default=20)
parser.add_argument("--output")
args = parser.parse_args()
database = os.environ["DATABASE_URL"]
if urllib.parse.urlsplit(database).hostname not in ("127.0.0.1", "localhost"):
    sys.exit("use a disposable local database")


def sql(statement):
    return subprocess.run(["psql", "-XAtq", "-v", "ON_ERROR_STOP=1", database], input=statement, text=True,
                          check=True, capture_output=True).stdout.strip()


rows = lambda statement: [line.split("|") for line in sql(statement).splitlines()]
today = "(now() AT TIME ZONE 'Asia/Kolkata')::date"
direct = """SELECT a.station_code,b.station_code FROM {} s JOIN service_stops a USING (number)
    JOIN service_stops b ON b.number=s.number AND b.stop_index>a.stop_index"""
pairs = rows(f"SELECT * FROM ({direct.format('services')} WHERE 'SL'=ANY(s.classes) AND s.days=127 "
             "AND b.distance_km-a.distance_km>150 ORDER BY random() LIMIT 1500) p")
popular = rows("SELECT f.code,t.code FROM (VALUES('NDLS'),('HWH'),('MAS'),('CNB'),('PRYJ'),('BZA'),('NGP')) f(code), "
               "(VALUES('NDLS'),('HWH'),('MAS'),('CNB'),('PRYJ'),('BZA'),('NGP')) t(code) WHERE f.code<>t.code")
days = [row[0] for row in rows(f"SELECT {today}+i FROM generate_series(2,30) i")]
# A daily sleeper train on a date nobody has booked.
rush = rows(f"""SELECT service_run(s.number,{today}+40),(SELECT max(stop_index) FROM service_stops p WHERE p.number=s.number)
    FROM services s WHERE s.days=127 AND 'SL'=ANY(s.classes)
      AND NOT EXISTS(SELECT 1 FROM train_runs r WHERE r.service_code=s.number AND r.origin_date={today}+40)
    ORDER BY random() LIMIT 1""")[0]
users = [secrets.token_hex(32) for _ in range((args.bookings * args.duration) + args.rush + 50)]
sql("INSERT INTO api_sessions VALUES " + ",".join(
    f"(sha256(convert_to('{u}','UTF8')),gen_random_uuid(),now()+interval '1 hour')" for u in users))
before = int(sql("SELECT count(*) FROM bookings"))

with tempfile.TemporaryDirectory() as work:
    work, processes, urls = pathlib.Path(work), [], []
    try:
        for _ in range(2):
            with socket.socket() as probe:
                probe.bind(("127.0.0.1", 0))
                address = f"127.0.0.1:{probe.getsockname()[1]}"
            environment = dict(os.environ, BIND_ADDR=address, RUST_LOG="error", REQUIRE_TRAVELLERS="false",
                               TRUSTED_PROXY_IP="127.0.0.1", EVENT_PIPELINE="off")
            processes.append(subprocess.Popen([ROOT / "target/release/railway-api"], env=environment))
            urls.append(f"http://{address}")
            for _ in range(100):
                try:
                    urllib.request.urlopen(urls[-1] + "/health/ready", timeout=1)
                    break
                except OSError:
                    time.sleep(.1)
            else:
                sys.exit("the server did not start")
        (work / "fixture.json").write_text(json.dumps(dict(
            pairs=pairs, popular=popular, days=days, users=users,
            rush=dict(run_id=rush[0], from_stop=0, to_stop=int(rush[1]), users=args.rush))))
        subprocess.run(["k6", "run", "--no-usage-report", "--quiet", str(ROOT / "bench/national.js")], check=True,
                       env=dict(os.environ, FIXTURE=str(work / "fixture.json"), SUMMARY=str(work / "summary.json"),
                                BASE_URL=",".join(urls), SEARCHES=str(args.searches), BOOKINGS=str(args.bookings),
                                DURATION=str(args.duration)))
        metrics = json.loads((work / "summary.json").read_text())
    finally:
        for process in processes:
            process.terminate()
        for process in processes:
            process.wait(timeout=45)

count = lambda name: metrics.get(name, {}).get("values", {}).get("count", 0)
trend = lambda name: {k: round(v, 1) for k, v in metrics.get(name, {}).get("values", {}).items()}
audit = dict(
    confirmed=int(sql("SELECT count(*) FROM bookings WHERE state='CONFIRMED'")) ,
    created=int(sql("SELECT count(*) FROM bookings")) - before,
    # A live booking owns exactly one claim for each seat on each part of its route.
    wrong_claims=int(sql("""SELECT count(*) FROM bookings b WHERE state IN ('HELD','CONFIRMED') AND expires_at IS NOT NULL
        AND passengers*(to_stop-from_stop)<>(SELECT count(*) FROM seat_segment_claims c WHERE c.booking_id=b.id)""")),
    unpaid=int(sql("""SELECT count(*) FROM bookings b WHERE state='CONFIRMED'
        AND NOT EXISTS(SELECT 1 FROM payments p WHERE p.booking_id=b.id AND p.state='PAID')""")),
    rush_seats=int(sql(f"SELECT count(DISTINCT seat_no) FROM seat_segment_claims WHERE run_id='{rush[0]}'")),
    trains_created=int(sql("SELECT count(*) FROM train_runs")))
result = dict(
    settings=vars(args), requests=count("http_reqs"), dropped=count("dropped_iterations"), booked=count("booked"),
    failed=count("failed"), seat_retries=count("busy"), search_ms=trend("search_ms"), seats_ms=trend("seats_ms"),
    hold_ms=trend("hold_ms"), first_booking_ms=trend("first_booking_ms"), audit=audit)
result["accepted"] = (result["failed"] == 0 and result["dropped"] == 0 and audit["wrong_claims"] == 0
                      and audit["unpaid"] == 0 and audit["rush_seats"] == args.rush)
if args.output:
    pathlib.Path(args.output).write_text(json.dumps(result, indent=2) + "\n")
print(json.dumps(result))
sys.exit(not result["accepted"])
