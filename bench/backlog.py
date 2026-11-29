"""Seed one million queue entries, run two schedulers, and audit eight complete windows."""
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import secrets
import socket
import statistics
import subprocess
import time
import urllib.request
import uuid
from urllib.parse import urlencode

def main():
    db=os.environ["DATABASE_URL"]
    name="depth_"+uuid.uuid4().hex
    binary=Path(os.environ.get("RAILWAY_BIN","target/release/railway-api")).resolve()
    def sql(q, scoped=True):
        env=dict(os.environ)
        if scoped:env["PGOPTIONS"]="-csearch_path="+name
        return subprocess.check_output(["psql",db,"-XAtq","-v","ON_ERROR_STOP=1"],input=q,text=True,env=env).strip()
    sql("CREATE SCHEMA "+name,False)
    env=dict(os.environ,DATABASE_URL=db+("&" if "?" in db else "?")+urlencode({"options[search_path]":name}),RUST_LOG="warn")
    apis=[]
    urls=[]
    try:
        subprocess.run([binary,"issue-session",str(uuid.uuid4())],env=env,check=True,stdout=subprocess.DEVNULL)
        runs=[str(uuid.uuid4()) for _ in range(4)]
        for i,r in enumerate(runs):
            sql(f"INSERT INTO train_runs VALUES('{r}','DEPTH{i}','2030-01-01',2)")
            subprocess.run([binary,"enable-sale",r,"8","1000000"],env=env,check=True)
        array="ARRAY["+",".join("'"+r+"'::uuid" for r in runs)+"]"
        began=time.monotonic()
        sql(f"""INSERT INTO queue_entries(run_id,owner_id) SELECT ({array})[1+(n%4)],md5(n::text)::uuid
                FROM generate_series(1,1000000) n ORDER BY n;
                UPDATE sales SET participants=250000;
                ANALYZE queue_entries;
                UPDATE admission_clock SET grant_window=9223372036854775807;""")
        seed_time=time.monotonic()-began
        samples=[]
        for i in range(100):
            n=10001+i*7919
            owner=str(uuid.UUID(hashlib.md5(str(n).encode(),usedforsecurity=False).hexdigest()))
            token=secrets.token_hex(32)
            samples.append((runs[n%4],owner,token))
        sql("INSERT INTO api_sessions VALUES "+",".join(f"(sha256(convert_to('{t}','UTF8')),'{o}',now()+interval '1 hour')" for r,o,t in samples))
        for i in range(2):
            with socket.socket() as sock:
                sock.bind(("127.0.0.1",0)); port=sock.getsockname()[1]
            url=f"http://127.0.0.1:{port}"
            apis.append(subprocess.Popen([binary],env=dict(env,BIND_ADDR=f"127.0.0.1:{port}")))
            urls.append(url)
            for _ in range(100):
                try:
                    with urllib.request.urlopen(url+"/health/ready",timeout=1):break
                except OSError:time.sleep(.1)
            else:raise TimeoutError("API readiness")
        sql("UPDATE admission_clock SET grant_window=0")
        def reconnect(i):
            run,owner,token=samples[i]
            req=urllib.request.Request(urls[i%2]+f"/v1/runs/{run}/queue",data=b"",headers={"Authorization":"Bearer "+token})
            start=time.monotonic()
            with urllib.request.urlopen(req,timeout=5) as response:status=json.load(response)
            assert status["state"]=="WAITING"
            return 1000*(time.monotonic()-start)
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as clients:
            latency=list(clients.map(reconnect,range(len(samples))))
        for _ in range(120):
            if int(sql("SELECT count(DISTINCT issued_window) FROM queue_entries WHERE issued_window IS NOT NULL"))>=8:break
            time.sleep(.1)
        else:raise TimeoutError("admission windows")
        for p in apis:p.terminate();p.wait(timeout=10)
        windows=[json.loads(x) for x in sql("""SELECT json_build_object('window',issued_window,'global',sum(n),'largest_run',max(n),'runs',count(*))
          FROM (SELECT issued_window,run_id,count(*) n FROM queue_entries WHERE issued_window IS NOT NULL GROUP BY 1,2) counts
          GROUP BY issued_window ORDER BY issued_window LIMIT 8""").splitlines()]
        assert len(windows)==8 and all(w["global"]==32 and w["largest_run"]==8 and w["runs"]==4 for w in windows)
        fifo=sql("""SELECT count(*) FROM (SELECT run_id FROM queue_entries GROUP BY run_id
            HAVING max(ticket) FILTER(WHERE issued_window IS NOT NULL) > min(ticket) FILTER(WHERE issued_window IS NULL)) violations""")
        assert fifo=="0" and sql("SELECT count(*) FROM queue_entries")=="1000000"
        size=int(sql("SELECT pg_total_relation_size('queue_entries')"))
        print(json.dumps(dict(queued_rows=1000000,replicas=2,windows_verified=len(windows),grants_in_verified_windows=256,
             max_grants_per_run_window=8,fifo_violations=int(fifo),seed_and_analyze_seconds=round(seed_time,2),
             queue_table_and_indexes_bytes=size,sampled_reconnects=len(latency),
             reconnect_p99_ms=round(statistics.quantiles(latency,n=100,method='inclusive')[98],3))))
    finally:
        for p in apis:
            if p.poll() is None:p.terminate();p.wait(timeout=10)
        sql("DROP SCHEMA "+name+" CASCADE",False)

if __name__=="__main__":main()
