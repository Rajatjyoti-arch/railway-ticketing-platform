"""Open real SSE connections on loopback, fill the configured limit, then drain the queue."""
import concurrent.futures
import json
import os
from pathlib import Path
import queue
import secrets
import socket
import subprocess
import threading
import time
import urllib.error
import urllib.request
import uuid
from urllib.parse import urlencode

def main():
    accounts = 128
    root = os.environ["DATABASE_URL"]
    schema = "streams_" + uuid.uuid4().hex
    run = str(uuid.uuid4())
    binary = Path(os.environ.get("RAILWAY_BIN","target/release/railway-api")).resolve()
    def sql(statement,scoped=True):
        env=dict(os.environ)
        if scoped:env["PGOPTIONS"]="-csearch_path="+schema
        return subprocess.check_output(["psql",root,"-XAtq","-v","ON_ERROR_STOP=1"],input=statement,
                                       text=True,env=env).strip()
    sql("CREATE SCHEMA "+schema,False)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1",0))
        port=sock.getsockname()[1]
    env=dict(os.environ,DATABASE_URL=root+("&" if "?" in root else "?")+urlencode({"options[search_path]":schema}),
             BIND_ADDR=f"127.0.0.1:{port}",RUST_LOG="warn")
    base=f"http://127.0.0.1:{port}"
    process=None
    release=threading.Event()
    try:
        subprocess.run([binary,"issue-session",str(uuid.uuid4())],env=env,check=True,stdout=subprocess.DEVNULL)
        sql(f"INSERT INTO train_runs VALUES('{run}','SSE','2030-01-01',3)")
        subprocess.run([binary,"enable-sale",run,"32","256"],env=env,check=True)
        sql("UPDATE admission_clock SET grant_window=9223372036854775807")
        tokens=[secrets.token_hex(32) for _ in range(accounts+1)]
        owners=[str(uuid.uuid4()) for _ in tokens]
        sql("INSERT INTO api_sessions VALUES "+",".join(f"(sha256(convert_to('{t}','UTF8')),'{o}',now()+interval '1 hour')" for o,t in zip(owners,tokens)))
        sql("INSERT INTO queue_entries(run_id,owner_id) VALUES "+",".join(f"('{run}','{o}')" for o in owners))
        sql(f"UPDATE sales SET participants={len(owners)}")
        process=subprocess.Popen([binary],env=env)
        for _ in range(100):
            try:
                with urllib.request.urlopen(base+"/health/ready",timeout=1):break
            except OSError:time.sleep(.1)
        def rss():
            for line in Path(f"/proc/{process.pid}/status").read_text().splitlines():
                if line.startswith("VmRSS:"):return int(line.split()[1])
        idle=rss()
        ready=queue.Queue()
        def stream(token):
            request=urllib.request.Request(base+f"/v1/runs/{run}/queue/events",headers={"Authorization":"Bearer "+token})
            with urllib.request.urlopen(request,timeout=20) as response:
                def snapshot():
                    for line in response:
                        if line.startswith(b"data: "):return json.loads(line[6:])
                    raise EOFError("stream ended without snapshot")
                first=snapshot()
                assert first["state"]=="WAITING"
                ready.put(True)
                release.wait(10)
                second=snapshot()
                assert second["ticket"]==first["ticket"] and second["state"]=="ADMITTED"
                return second["grant"]
        with concurrent.futures.ThreadPoolExecutor(max_workers=accounts) as executor:
            tasks=[]
            for t in tokens[:accounts]:
                tasks.append(executor.submit(stream,t))
                time.sleep(.016)
            for _ in tasks:ready.get(timeout=8)
            occupied=rss()
            try:stream(tokens[-1])
            except urllib.error.HTTPError as error:assert error.code==429
            else:raise AssertionError("connection limit not enforced")
            began=time.monotonic()
            release.set()
            sql("UPDATE admission_clock SET grant_window=0")
            grants=[task.result(timeout=12) for task in tasks]
            assert len(set(grants))==accounts
            print(json.dumps(dict(streams=accounts,overflow_http=429,unique_grants=len(set(grants)),
                      seconds_to_deliver=round(time.monotonic()-began,3),idle_rss_kib=idle,
                      connected_rss_kib=occupied)))
    finally:
        release.set()
        if process and process.poll() is None:
            process.terminate()
            process.wait(timeout=35)
        sql("DROP SCHEMA "+schema+" CASCADE",False)

if __name__=="__main__":main()
