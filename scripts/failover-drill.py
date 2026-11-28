"""Fence a disposable primary, promote its synchronous standby and replay a real HTTP booking."""
import getpass
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid
from urllib.parse import urlencode

API = Path(os.environ.get("RAILWAY_BIN","target/debug/railway-api")).resolve()

def run(*args, **kwargs):
    return subprocess.run(args, check=True, text=True, stdout=subprocess.PIPE, **kwargs).stdout.strip()

def port():
    with socket.socket() as s:
        s.bind(("127.0.0.1",0))
        return s.getsockname()[1]

def main():
    with tempfile.TemporaryDirectory(prefix="rail-failover-") as directory:
        root=Path(directory)
        primary=root/"primary"
        standby=root/"standby"
        pg_port=port()
        api_port=port()
        ps=root/"p"
        ss=root/"s"
        ps.mkdir()
        ss.mkdir()
        def url(sock):
            return "postgres://"+getpass.getuser()+"@localhost:"+str(pg_port)+"/postgres?"+urlencode({"host":str(sock)})
        def sql(sock,statement):
            return run("psql","-XAtq","-v","ON_ERROR_STOP=1",url(sock),"-c",statement)
        def start_db(data,sock):
            run("pg_ctl","-D",data,"-l",root/(data.name+".log"),"-o",f"-k {sock} -h '' -p {pg_port}","start")
        processes=[]
        def start_api(sock):
            p=subprocess.Popen([API],env=dict(os.environ,DATABASE_URL=url(sock),BIND_ADDR=f"127.0.0.1:{api_port}",RUST_LOG="warn",MOCK_PAYMENT_OUTCOME="capture"),
                               stdout=subprocess.DEVNULL)
            processes.append(p)
            for _ in range(80):
                if p.poll() is not None:raise RuntimeError("API startup failed")
                try:
                    with urllib.request.urlopen(f"http://127.0.0.1:{api_port}/health/ready",timeout=.5):return p
                except OSError:time.sleep(.1)
            raise TimeoutError("API readiness")
        try:
            run("initdb","-A","trust","-D",primary)
            start_db(primary,ps)
            run("pg_basebackup","-d",url(ps),"-D",standby,"-R","-X","stream")
            with (standby/"postgresql.auto.conf").open("a") as config:
                config.write(f"\nprimary_conninfo = 'host={ps} port={pg_port} user={getpass.getuser()} application_name=rail_standby'\n")
            start_db(standby,ss)
            sql(ps,"ALTER SYSTEM SET synchronous_standby_names='FIRST 1 (rail_standby)'")
            sql(ps,"ALTER SYSTEM SET synchronous_commit='remote_apply'")
            sql(ps,"SELECT pg_reload_conf()")
            for _ in range(100):
                if sql(ps,"SELECT count(*) FROM pg_stat_replication WHERE sync_state='sync' AND state='streaming'")=="1":break
                time.sleep(.1)
            else:raise TimeoutError("synchronous standby")
            api=start_api(ps)
            run_id=str(uuid.uuid4())
            sql(ps,f"INSERT INTO train_runs VALUES('{run_id}','HA','2030-01-01',3)")
            sql(ps,f"INSERT INTO seats VALUES('{run_id}',1)")
            env=dict(os.environ,DATABASE_URL=url(ps))
            owner=run(API,"issue-session",str(uuid.uuid4()),env=env)
            rival=run(API,"issue-session",str(uuid.uuid4()),env=env)
            def request(path, token, data=None):
                q=urllib.request.Request(f"http://127.0.0.1:{api_port}"+path,
                    data=None if data is None else json.dumps(data).encode(),
                    headers={"Authorization":"Bearer "+token,"Idempotency-Key":"ha","Content-Type":"application/json"})
                with urllib.request.urlopen(q,timeout=5) as response:return json.load(response)
            journey=dict(run_id=run_id,from_stop=0,to_stop=2,passengers=1)
            held=request("/v1/holds",owner,journey)
            booking="/v1/bookings/"+held["id"]
            request(booking+"/checkout",owner,{})
            for _ in range(80):
                if request(booking,owner)["state"]=="CONFIRMED":break
                time.sleep(.1)
            else:raise TimeoutError("confirmation")
            assert sql(ss,"SELECT count(*) FROM seat_segment_claims")=="2"
            began=time.monotonic()
            run("pg_ctl","-D",primary,"-m","immediate","stop")
            api.kill()
            api.wait()
            run("pg_ctl","-D",standby,"promote")
            start_api(ss)
            recovered=request("/v1/holds",owner,journey)
            assert recovered["state"]=="CONFIRMED" and recovered["id"]==held["id"]
            try:request("/v1/holds",rival,journey)
            except urllib.error.HTTPError as error:assert error.code==409
            else:raise AssertionError("seat reallocated")
            assert sql(ss,"SELECT count(*) FROM outbox_events")=="2"
            print(json.dumps(dict(confirmed_before=1,confirmed_recovered=1,claims_recovered=2,
                old_primary_stopped=True,elapsed_to_verified_recovery_seconds=round(time.monotonic()-began,3))))
        finally:
            for proc in processes:
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=10)
            for data in (standby,primary):
                if (data/"postmaster.pid").exists():run("pg_ctl","-D",data,"-m","immediate","stop")

if __name__=="__main__":main()
