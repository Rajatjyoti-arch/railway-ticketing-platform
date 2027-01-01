#!/usr/bin/env python3
"""Load every Indian station and running passenger train into the database.

The timetable is RailGrid India (github.com/134shubhamyadav/railgrid-india), an
independent project that is not affiliated with Indian Railways. It is downloaded at a
fixed version and never stored here, because parts were collected from a public website
and the authors ask for a licence review before redistribution. See docs/TIMETABLE.md.

Usage: DATABASE_URL=... scripts/import-timetable.py [--from DIRECTORY]
Without DATABASE_URL, psql uses PGHOST and the other standard variables.
"""
import argparse, csv, gzip, hashlib, io, json, math, os, pathlib, re, subprocess, urllib.request

COMMIT = "83bc078a6ac6f335358b447d7c86ff2729d177d3"
FILES = {
    "stations.json": "706d5ce09bc255065dc2542d5877e50c58b7d2247c04783c3d0898b19138f345",
    "trains.json.gz": "4d4345d896fd8bdef3909e78cb0db74d438f850aa0ef444a0e86dc7a7c5c1773",
    "routes.json.gz": "f1fa0a1d09e9239be90ac3c9906aa78722947730491cd671e3838a0c60c6d26b",
}
DAYS = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"]
RESERVED = ["1A", "2A", "3A", "3E", "EC", "CC", "FC", "SL", "2S"]
USUAL = {
    "Rajdhani": "1A 2A 3A", "Duronto": "1A 2A 3A SL", "Shatabdi": "EC CC", "Vande Bharat": "EC CC",
    "Tejas": "EC CC", "Jan Shatabdi": "CC 2S", "Double Decker": "CC", "Garib Rath": "3A", "Humsafar": "3A SL",
    "Amrit Bharat": "SL", "Sampark Kranti": "2A 3A SL", "Superfast": "2A 3A SL", "Express": "2A 3A SL",
    "Mail": "2A 3A SL",
}


def load(directory):
    out = {}
    for name, digest in FILES.items():
        if directory:
            data = (pathlib.Path(directory) / name).read_bytes()
        else:
            url = f"https://raw.githubusercontent.com/134shubhamyadav/railgrid-india/{COMMIT}/data/processed/{name}"
            with urllib.request.urlopen(url, timeout=120) as answer:
                data = answer.read()
        if hashlib.sha256(data).hexdigest() != digest:
            raise SystemExit(f"{name} does not match the reviewed version")
        out[name.split(".")[0]] = json.loads(gzip.decompress(data) if name.endswith(".gz") else data)
    return out["stations"], out["trains"], out["routes"]


def classes_of(train):
    listed = [c for c in RESERVED if c in train["classes"]]
    usual = USUAL.get(train["train_type"], "").split()
    # Hundreds of ordinary trains list first class alone or nothing reserved.
    if listed and listed != ["1A"]:
        return listed, False
    return usual, bool(usual)


SPELLED = {"SF": "Superfast", "EXP": "Express", "SPL": "Special", "H": "Holiday", "JN": "Junction"}
# Cities renamed since the source was compiled.
RENAMED = {"BANGALORE": "Bengaluru", "MYSORE": "Mysuru", "MANGALORE": "Mangaluru", "BELGAUM": "Belagavi", "HUBLI": "Hubballi",
           "SHIMOGA": "Shivamogga", "TUMKUR": "Tumakuru", "GULBARGA": "Kalaburagi", "GURGAON": "Gurugram",
           "TRIVANDRUM": "Thiruvananthapuram", "ALLAHABAD": "Prayagraj", "CANT": "Cantt", "CNTL": "Central"}
CAPITALS = {"AC", "MEMU", "DEMU", "EMU", "MMTS", "KSR", "SMVT", "BG", "MG"}


def readable(text):
    words = [w if w.upper() in CAPITALS else (SPELLED | RENAMED).get(w.upper(), w.capitalize() if w.isupper() else w)
             for w in text.split()]
    return " ".join(words)[:80]


def station_name(text):
    """In a station's name H is Halt, except in Hazrat Nizamuddin. In a train's name it is Holiday."""
    text = re.sub(r"\bH(?= NIZAMUDDIN\b)", "Hazrat", text, flags=re.I)
    return readable(re.sub(r"\bH\b", "Halt", text, flags=re.I))


GENERIC = {"SUPERFAST", "SF", "EXPRESS", "EXP", "MAIL", "SPECIAL", "SPL", "PASSENGER", "PASS", "FAST", "JN"}


def name_of(train):
    """'Howrah Jn New Delhi KOLKATA RAJDHANI' becomes 'Kolkata Rajdhani'."""
    words = train["train_name"].split()
    start = len(words)
    while start and words[start - 1].isupper():
        start -= 1
    # The source puts the route in mixed case before the train's own name in capitals.
    if start and set(words[start:]) - GENERIC:
        words = words[start:]
    codes = {train["origin_code"], train["destination_code"]}
    # 'MAS MYS VANDE BHARAT' needs its codes only when nothing else names the train.
    if set(words) - GENERIC - codes:
        words = [w for w in words if w not in codes]
    return " ".join(w if w in codes else readable(w) for w in words)[:80]


def minutes(clock):
    return int(clock[:2]) * 60 + int(clock[3:5])


def stops_of(route, places, total):
    """Clean times, and share the published distance along the straight-line distances."""
    stops, travelled, last, previous = [], 0.0, None, -1
    for stop in route:
        arrives = stop["arr"] and minutes(stop["arr"]) + 1440 * stop["day"]
        departs = stop["dep"] and minutes(stop["dep"]) + 1440 * stop["dep_day"]
        arrives, departs = arrives if arrives not in (None, "") else departs, departs if departs not in (None, "") else arrives
        if arrives is None:
            continue  # The source gives no time for this halt.
        if arrives < previous or departs < arrives or (stops and arrives == previous and stops[-1][0] == stop["code"]):
            return None
        place = places[stop["code"]]
        if place and last:
            dy, dx = place[0] - last[0], (place[1] - last[1]) * math.cos(math.radians(place[0]))
            travelled += math.hypot(dx, dy) * 111.2
        last = place or last
        stops.append([stop["code"], arrives, departs, travelled])
        previous = departs
    if len(stops) < 2 or travelled <= 0:
        return None
    # Track is longer than a straight line. Without a published length, assume 20%.
    scale = total / travelled if total and total >= travelled * 0.9 else 1.2
    distance = -1
    for stop in stops:
        distance = max(distance + 1, round(stop[3] * scale))
        stop[3] = distance
    return stops


def copy(table, columns, rows):
    text = io.StringIO()
    csv.writer(text, lineterminator="\n").writerows(rows)
    return f"COPY {table}({columns}) FROM STDIN WITH (FORMAT csv);\n{text.getvalue()}\\.\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--from", dest="directory", help="use files already downloaded here")
    options = parser.parse_args()
    if not os.environ.get("DATABASE_URL") and not os.environ.get("PGHOST"):
        parser.error("set DATABASE_URL, or PGHOST and its related variables")
    stations, trains, routes = load(options.directory)
    code_ok = re.compile(r"[A-Z0-9]{1,8}\Z")
    places, station_rows = {}, []
    for s in stations:
        code = s["station_code"]
        if s["station_status"] != "ACTIVE" or not code_ok.match(code):
            continue
        places[code] = (s["latitude"], s["longitude"]) if s["latitude"] else None
        station_rows.append((code, station_name(s["station_name"]), s["state"],
                             *(places[code] or (None, None))))
    service_rows, stop_rows, skipped, assumed = [], [], 0, 0
    for t in trains:
        number = t["train_number"]
        freight = re.search("PARCEL|CARGO|FREIGHT", (t["source_classification"] or "") + t["train_name"], re.I)
        if t["train_status"] != "ACTIVE" or freight:
            continue
        days = sum(1 << DAYS.index(d) for d in t["operating_days"])
        route = routes[number]
        known = all(s["code"] in places for s in route)
        stops = known and days and stops_of(route, places, t["total_distance_km"])
        if not stops or not re.fullmatch(r"\d{5}", number):
            skipped += 1
            continue
        classes, guessed = classes_of(t)
        assumed += guessed
        service_rows.append((number, name_of(t), t["train_type"], days, "{%s}" % ",".join(classes), guessed))
        stop_rows += [(number, i, *stop) for i, stop in enumerate(stops)]
    script = ("\\set ON_ERROR_STOP on\nBEGIN;\nCREATE TEMP TABLE incoming(LIKE stations INCLUDING DEFAULTS) ON COMMIT DROP;\n"
              + copy("incoming", "code,name,state,latitude,longitude", station_rows)
              + "INSERT INTO stations SELECT * FROM incoming ON CONFLICT (code) DO UPDATE SET name=excluded.name,\n"
                "  state=excluded.state,latitude=excluded.latitude,longitude=excluded.longitude;\n"
                "DELETE FROM services;\n"
              + copy("services", "number,name,kind,days,classes,classes_assumed", service_rows)
              + copy("service_stops", "number,stop_index,station_code,arrives,departs,distance_km", stop_rows)
              + "UPDATE stations s SET trains=(SELECT count(DISTINCT number) FROM service_stops p WHERE p.station_code=s.code);\n"
                "COMMIT;\nVACUUM ANALYZE stations;\nVACUUM ANALYZE services;\nVACUUM ANALYZE service_stops;\n")
    subprocess.run(["psql", "-XqAt", os.environ.get("DATABASE_URL", "")], input=script, text=True, check=True)
    bookable = sum(row[4] != "{}" for row in service_rows)
    print(f"{len(station_rows)} stations and {len(service_rows)} trains with {len(stop_rows)} stops. "
          f"{bookable} trains take reservations, {assumed} of them with usual classes for their type. "
          f"{skipped} trains skipped for unusable times.")


if __name__ == "__main__":
    main()
