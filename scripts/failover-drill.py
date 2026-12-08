"""Verify a real HTTP booking after standby promotion or point-in-time recovery."""
import argparse
from contextlib import ExitStack
import getpass
import json
import os
from pathlib import Path
import secrets
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid
from urllib.parse import quote, urlencode, urlsplit, urlunsplit

from bounded_volume import enter_mount_namespace, fill_tmpfs, mount_tmpfs
from vm_lab import Guest, free_port, guest_url

API = Path(os.environ.get("RAILWAY_BIN","target/debug/railway-api")).resolve()

def run(*args, **kwargs):
    return subprocess.run(args, check=True, text=True, stdout=subprocess.PIPE, **kwargs).stdout.strip()

def vm_standby(root, primary_url, guests, disk):
    standby = Guest(root, "rail-pg-standby")
    for program in ("pg_basebackup", "postgres"):
        standby.program(Path(shutil.which(program)))
    shutil.copytree(run("pg_config", "--sharedir"), standby.root / "usr/share/postgresql")
    standby.put(Path("/usr/share/zoneinfo/UTC"), "/usr/share/zoneinfo/UTC")
    modules = Path(run("pg_config", "--pkglibdir"))
    for module in ("plpgsql.so", "libpqwalreceiver.so"):
        standby.program(modules / module, "/usr/lib/postgresql/" + module)
    port = free_port()
    conninfo = guest_url(primary_url) + "?application_name=rail_standby&connect_timeout=5"
    workload = (
        "mkdir /pgdisk\n"
        "mount -t ext4 /dev/vda /pgdisk\n"
        f"export RAIL_PRIMARY={shlex.quote(conninfo)}\n"
        """if [ ! -f /pgdisk/data/PG_VERSION ]; then
    mkdir -m 700 /pgdisk/data
    chown railway:railway /pgdisk/data
    su -s /bin/sh railway -c 'pg_basebackup -D /pgdisk/data -R -X stream -d "$RAIL_PRIMARY"'
    printf '\nhost postgres all 10.0.2.2/32 scram-sha-256\n' >> /pgdisk/data/pg_hba.conf
fi
exec su -s /bin/sh railway -c "exec postgres -D /pgdisk/data -h 0.0.0.0 -k /pgdisk/data -p 5432"
"""
    )
    parsed = urlsplit(primary_url)
    credentials = parsed.netloc.rsplit("@", 1)[0]
    endpoint = urlunsplit(parsed._replace(netloc=f"{credentials}@127.0.0.1:{port}"))

    def boot():
        process = guests.enter_context(standby.run(
            workload, forward=f",hostfwd=tcp:127.0.0.1:{port}-:5432", memory=768, disk=disk))
        standby.wait(process, lambda: subprocess.run(
            ["pg_isready", "-q", "-d", endpoint, "-t", "1"], stderr=subprocess.DEVNULL
        ).returncode == 0, timeout=60)

    boot()
    return endpoint, boot

def recovery_config(data, **settings):
    with (data / "postgresql.auto.conf").open("a") as config:
        for name, value in settings.items():
            config.write(f"\n{name} = '" + value.replace("'", "''") + "'\n")

def wait_for_archived_segment(archive, segment):
    for _ in range(200):
        if (archive / segment).is_file():
            return
        time.sleep(.1)
    raise TimeoutError(f"WAL segment {segment} was not archived")

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--vm-standby", action="store_true", help="Stream WAL over TCP to a QEMU Linux standby")
    modes.add_argument("--pitr", action="store_true", help="Recover from an earlier base backup and archived WAL")
    parser.add_argument("--archive-full", action="store_true",
                        help="fill a private WAL archive mount before the restore point (requires --pitr)")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.archive_full and not args.pitr:
        parser.error("--archive-full requires --pitr")
    if args.archive_full and enter_mount_namespace(__file__, sys.argv[1:]):
        return
    with tempfile.TemporaryDirectory(prefix="rail-failover-") as directory, ExitStack() as guests:
        root=Path(directory)
        archive = root / "archive"
        primary=root/"primary"
        standby=root/"standby"
        pg_port=free_port()
        api_port=free_port()
        ps=root/"p"
        ss=root/"s"
        ps.mkdir()
        ss.mkdir()
        account = getpass.getuser()
        def local_url(sock):
            return "postgres://"+quote(account,safe="")+"@localhost:"+str(pg_port)+"/postgres?"+urlencode({"host":str(sock)})
        def sql(url,statement):
            return run("psql","-XAtq","-v","ON_ERROR_STOP=1",url,"-c",statement)
        def start_db(data,sock,listen=""):
            run("pg_ctl","-D",data,"-l",root/(data.name+".log"),"-o",
                f"-k {shlex.quote(str(sock))} -h {shlex.quote(listen)} -p {pg_port}","start")
        processes=[]
        def start_api(url):
            p=subprocess.Popen([API],env=dict(os.environ,DATABASE_URL=url,BIND_ADDR=f"127.0.0.1:{api_port}",RUST_LOG="warn",MOCK_PAYMENT_OUTCOME="capture"),
                               stdout=subprocess.DEVNULL)
            processes.append(p)
            for _ in range(80):
                if p.poll() is not None:raise RuntimeError("API startup failed")
                try:
                    with urllib.request.urlopen(f"http://127.0.0.1:{api_port}/health/ready",timeout=.5):return p
                except OSError:time.sleep(.1)
            raise TimeoutError("API readiness")
        try:
            init_args = ["--auth-local=trust", "-D", primary, "--no-locale", "--encoding=UTF8"]
            primary_url = local_url(ps)
            if args.vm_standby:
                password = secrets.token_hex(24)
                password_file = root / "pg-password"
                password_file.touch(mode=0o600)
                password_file.write_text(password + "\n")
                run("initdb", *init_args, "--auth-host=scram-sha-256", f"--pwfile={password_file}",
                    env=dict(os.environ, TZ="UTC"))
                start_db(primary, ps, "127.0.0.1")
                tcp_url = f"postgres://{quote(account,safe='')}:{password}@127.0.0.1:{pg_port}/postgres"
                cache = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache"))
                cache.mkdir(parents=True, exist_ok=True)
                disk_dir = Path(guests.enter_context(tempfile.TemporaryDirectory(prefix="rail-standby-", dir=cache)))
                disk = disk_dir / "postgres.raw"
                with disk.open("wb") as image:
                    image.truncate(512 * 1024 * 1024)
                run("mkfs.ext4", "-q", "-F", disk)
                vm = guests.enter_context(ExitStack())
                standby_url, boot_standby = vm_standby(root, tcp_url, vm, disk)
            else:
                run("initdb", *init_args, "--auth-host=reject")
                if args.pitr:
                    if args.archive_full:
                        mount_tmpfs(guests, archive, 96)
                    else:
                        archive.mkdir()
                    destination = shlex.quote(str(archive))
                    recovery_config(primary, archive_mode="on",
                                    archive_command=f"cp '%p' {destination}/'%f'.part && mv {destination}/'%f'.part {destination}/'%f'")
                start_db(primary,ps)
                standby_url = local_url(ss)
                if not args.pitr:
                    run("pg_basebackup","-d",primary_url+"&application_name=rail_standby","-D",standby,"-R","-X","stream")
                    start_db(standby,ss)
            if not args.pitr:
                sql(primary_url,"ALTER SYSTEM SET synchronous_standby_names='FIRST 1 (rail_standby)'")
                sql(primary_url,"ALTER SYSTEM SET synchronous_commit='remote_apply'")
                sql(primary_url,"SELECT pg_reload_conf()")
                for _ in range(100):
                    if sql(primary_url,"SELECT count(*) FROM pg_stat_replication WHERE sync_state='sync' AND state='streaming'")=="1":break
                    time.sleep(.1)
                else:raise TimeoutError("synchronous standby")
            api=start_api(primary_url)
            if args.pitr:
                run("pg_basebackup", "-d", primary_url, "-D", standby, "-X", "stream")
                run("pg_verifybackup", standby)
            run_id=str(uuid.uuid4())
            other_run=str(uuid.uuid4())
            sql(primary_url,f"INSERT INTO train_runs VALUES('{run_id}','HA',CURRENT_DATE,3),('{other_run}','HA2',CURRENT_DATE,3)")
            sql(primary_url,f"INSERT INTO seats(run_id,seat_no,travel_class) VALUES('{run_id}',1,'3A'),('{other_run}',1,'SL')")
            sql(primary_url,f"INSERT INTO run_stops(run_id, stop_index, station_code, departure_at) "
                f"VALUES ('{run_id}',0,'START',now()+interval '1 hour'),('{other_run}',0,'START',now()+interval '1 hour')")
            env=dict(os.environ,DATABASE_URL=primary_url)
            run(API, "configure-tatkal", run_id, "3A", "0", "2", "1", env=env)
            owner_id, rival_id = str(uuid.uuid4()), str(uuid.uuid4())
            for account_id in (owner_id, rival_id):
                run(API, "allow-tatkal", account_id, env=env)
            owner=run(API,"issue-session",owner_id,env=env)
            rival=run(API,"issue-session",rival_id,env=env)
            def request(path, token, data=None, key="ha"):
                q=urllib.request.Request(f"http://127.0.0.1:{api_port}"+path,
                    data=None if data is None else json.dumps(data).encode(),
                    headers={"Authorization":"Bearer "+token,"Idempotency-Key":key,"Content-Type":"application/json"})
                with urllib.request.urlopen(q,timeout=5) as response:return json.load(response)
            if args.archive_full:
                filler = fill_tmpfs(archive, 96)
            journey={"run_id":run_id,"from_stop":0,"to_stop":2,"passengers":1,"class":"3A","quota":"TATKAL"}
            held=request("/v1/holds",owner,journey)
            booking="/v1/bookings/"+held["id"]
            request(booking+"/checkout",owner,{})
            for _ in range(80):
                if request(booking,owner)["state"]=="CONFIRMED":break
                time.sleep(.1)
            else:raise TimeoutError("confirmation")
            confirmed_wal = sql(primary_url, "SELECT pg_current_wal_flush_lsn()")
            if args.pitr:
                segment = sql(primary_url,
                              "SELECT pg_walfile_name(pg_create_restore_point('before_operator_error'))")
                sql(primary_url, "SELECT pg_switch_wal()")
                if args.archive_full:
                    for _ in range(160):
                        if sql(primary_url, "SELECT coalesce(last_failed_wal,'') FROM pg_stat_archiver") == segment:
                            break
                        time.sleep(.25)
                    else:
                        raise TimeoutError(f"full archive did not report WAL failure for {segment}")
                    assert not (archive / segment).exists()
                    assert request(booking, owner)["state"] == "CONFIRMED"
                    filler.unlink()
                wait_for_archived_segment(archive, segment)
                sql(primary_url, "DELETE FROM seat_segment_claims")
                assert sql(primary_url, "SELECT count(*) FROM seat_segment_claims") == "0"
                # Archive the destructive transaction as well. Recovery must stop at the named boundary.
                segment = sql(primary_url, "SELECT pg_walfile_name(pg_switch_wal())")
                wait_for_archived_segment(archive, segment)
            else:
                assert sql(standby_url,"SELECT pg_is_in_recovery()")=="t"
                assert sql(standby_url,"SELECT count(*) FROM seat_segment_claims")=="2"
            began=time.monotonic()
            run("pg_ctl","-D",primary,"-m","immediate","stop")
            assert not (primary/"postmaster.pid").exists(), "old primary must be stopped before promotion"
            api.kill()
            api.wait()
            if args.pitr:
                destination = shlex.quote(str(archive))
                recovery_config(standby, archive_mode="off",
                                restore_command=f"cp {destination}/'%f' '%p'",
                                recovery_target_name="before_operator_error",
                                recovery_target_action="promote")
                (standby / "recovery.signal").touch()
                start_db(standby, ss)
                for _ in range(100):
                    if sql(standby_url, "SELECT pg_is_in_recovery()") == "f":
                        break
                    time.sleep(.1)
                else:
                    raise TimeoutError("point-in-time recovery did not reach the configured target")
            else:
                assert sql(standby_url,f"SELECT pg_last_wal_replay_lsn()>='{confirmed_wal}'::pg_lsn")=="t"
                assert sql(standby_url,"SELECT pg_promote(true, 10)")=="t"
            assert sql(standby_url,"SELECT pg_is_in_recovery()")=="f"
            start_api(standby_url)
            recovered=request("/v1/holds",owner,journey)
            assert recovered["state"]=="CONFIRMED" and recovered["id"]==held["id"]
            try:request("/v1/holds",rival,journey)
            except urllib.error.HTTPError as error:assert error.code==409
            else:raise AssertionError("seat reallocated")
            assert sql(standby_url,"SELECT count(*) FROM seat_segment_claims")=="2"
            assert sql(standby_url,"SELECT count(*) FROM outbox_events")=="2"
            assert sql(standby_url,"SELECT count(*) FROM payments WHERE state='PAID'")=="1"
            new_hold = request("/v1/holds", rival, dict(run_id=other_run, from_stop=0, to_stop=2, passengers=1))
            assert new_hold["state"] == "HELD"
            recovery_elapsed = round(time.monotonic() - began, 3)
            run(API, "chart-tatkal", run_id, "3A", env=dict(os.environ, DATABASE_URL=standby_url))
            try:
                request("/v1/holds", rival, journey, key="after-chart")
            except urllib.error.HTTPError as error:
                assert error.code == 409 and json.load(error)["code"] == "quota_closed"
            else:
                raise AssertionError("Tatkal request succeeded after charting on the recovered primary")
            assert sql(standby_url, f"SELECT count(*) FROM seat_segment_claims WHERE booking_id='{held['id']}'") == "2"
            result = dict(topology="host-and-linux-guest" if args.vm_standby else "local-processes",
                          physical_hosts=1, confirmed_before=1, confirmed_recovered=1, claims_recovered=2,
                          paid_recovered=1, outbox_recovered=2, acknowledged_flush_lsn=confirmed_wal,
                          old_primary_stopped=True, new_hold_accepted=True, quota="TATKAL",
                          chart_release_after_recovery=True,
                          elapsed_to_verified_recovery_seconds=recovery_elapsed)
            if args.vm_standby:
                postmaster_started = sql(standby_url, "SELECT pg_postmaster_start_time()")
                reboot_started = time.monotonic()
                vm.close()
                boot_standby()
                assert sql(standby_url, "SELECT pg_postmaster_start_time()") != postmaster_started
                assert sql(standby_url, "SELECT pg_is_in_recovery()") == "f"
                recovered_after_reboot = request(booking, owner)
                new_hold_after_reboot = request("/v1/bookings/" + new_hold["id"], rival)
                assert recovered_after_reboot["state"] == "CONFIRMED"
                assert new_hold_after_reboot["state"] == "HELD"
                assert sql(standby_url, "SELECT count(*) FROM seat_segment_claims") == "4"
                assert sql(standby_url, "SELECT count(*) FROM payments WHERE state='PAID'") == "1"
                assert sql(standby_url, "SELECT count(*) FROM tatkal_pools WHERE released_at IS NOT NULL") == "1"
                result["persistent_disk_reboot_verified"] = True
                result["elapsed_to_verified_reboot_seconds"] = round(time.monotonic() - reboot_started, 3)
            if args.pitr:
                result["recovery"] = "archived-wal-to-before_operator_error"
            if args.archive_full:
                result["archive_full_mib"] = 96
                result["archive_failure_observed"] = True
                result["confirmed_while_archive_full"] = True
            if args.output:
                args.output.write_text(json.dumps(result,indent=2)+"\n")
            print(json.dumps(result))
        finally:
            for proc in processes:
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=10)
            for data in (standby,primary):
                if (data/"postmaster.pid").exists():run("pg_ctl","-D",data,"-m","immediate","stop")

if __name__=="__main__":main()
