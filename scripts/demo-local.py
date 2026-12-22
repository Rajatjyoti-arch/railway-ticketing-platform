#!/usr/bin/env python3
"""Run the passenger demo on loopback. Ctrl+C removes its private PostgreSQL cluster."""
import argparse
from contextlib import contextmanager
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time
from urllib.parse import urlencode

ROOT = Path(__file__).resolve().parents[1]


@contextmanager
def child(command, env, stop_signal):
    # Separate groups keep terminal Ctrl+C from hitting PostgreSQL before the API drains.
    proc = subprocess.Popen(command, env=env, start_new_session=True)
    try:
        yield proc
    finally:
        if proc.poll() is None:
            proc.send_signal(stop_signal)
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait()


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        epilog="Set RAILWAY_BIN to an existing railway-api executable to skip the Cargo build,\n"
               "and RAILWAY_WEB_DIR to a built site to skip the npm build.",
    )
    parser.add_argument("--port", type=int, default=8080, help="HTTP port on 127.0.0.1 (default 8080)")
    args = parser.parse_args()
    if os.geteuid() == 0:
        parser.error("Run as an ordinary user. PostgreSQL cannot run as root.")
    if not 1024 <= args.port <= 65535:
        parser.error("--port must be between 1024 and 65535")
    binary = os.getenv("RAILWAY_BIN")
    tools = ["initdb", "postgres", "pg_isready"]
    if not binary:
        tools.append("cargo")
    site = ROOT / "web/dist"
    if not os.getenv("RAILWAY_WEB_DIR"):
        tools.append("npm")
    missing = [tool for tool in tools if not shutil.which(tool)]
    if missing:
        parser.error("Missing tools on PATH: " + ", ".join(missing))
    if not binary:
        subprocess.run(["cargo", "build", "--locked", "-p", "railway-api", "--target-dir", "target"],
                       cwd=ROOT, check=True)
        binary = ROOT / "target/debug/railway-api"
    if os.getenv("RAILWAY_WEB_DIR"):
        site = Path(os.environ["RAILWAY_WEB_DIR"]).resolve()
    else:
        for command in (["npm", "ci", "--ignore-scripts"], ["npm", "run", "build"]):
            subprocess.run(command, cwd=ROOT / "web", check=True)
    if not Path(binary).is_file() or not os.access(binary, os.X_OK):
        parser.error("RAILWAY_BIN must point to an executable railway-api binary")

    stopping = False

    def stop(_signal, _frame):
        nonlocal stopping
        stopping = True

    for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, stop)

    with tempfile.TemporaryDirectory(prefix="railway-demo-", dir="/tmp") as tmp:
        # Never inherit a developer's database, proxy, Redis, telemetry or payment settings.
        env = {key: os.environ[key] for key in ("PATH", "LD_LIBRARY_PATH") if key in os.environ}
        env.update(HOME=tmp, TMPDIR=tmp, LANG="C", TZ="UTC")
        data = Path(tmp) / "data"
        subprocess.run(["initdb", "-D", data, "-U", "rail_demo", "--encoding=UTF8", "--no-locale",
                        "--auth-local=trust", "--auth-host=reject"], env=env, check=True,
                       stdout=subprocess.DEVNULL, start_new_session=True)
        if stopping:
            return
        # No TCP listener. Socket trust is scoped to the temporary directory (mode 0700).
        pg = ["postgres", "-D", data, "-k", tmp, "-h", "", "-p", "5432",
              "-c", "jit=off", "-c", "log_min_messages=fatal"]
        with child(pg, env, signal.SIGINT) as db:
            check = ["pg_isready", "-q", "-h", tmp, "-p", "5432", "-U", "rail_demo", "-d", "postgres", "-t", "1"]
            deadline = time.monotonic() + 30
            while subprocess.run(check, env=env).returncode != 0:
                if stopping:
                    return
                if db.poll() is not None or time.monotonic() >= deadline:
                    raise SystemExit("The private PostgreSQL server did not start.")
                time.sleep(.1)

            if stopping:
                return
            url = "postgres://rail_demo@localhost:5432/postgres?" + urlencode({"host": tmp})
            api_env = dict(env, DATABASE_URL=url, BIND_ADDR=f"127.0.0.1:{args.port}", RUST_LOG="warn",
                           WEB_DIR=str(site))
            print("Synthetic demo. Press Ctrl+C to stop and discard this session.", flush=True)
            with child([Path(binary).resolve(), "demo"], api_env, signal.SIGTERM) as api:
                while not stopping:
                    if db.poll() is not None:
                        raise SystemExit("The private PostgreSQL server exited.")
                    if api.poll() is not None:
                        return api.returncode
                    time.sleep(.2)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except subprocess.CalledProcessError as error:
        raise SystemExit(f"{error.cmd[0]} failed (exit {error.returncode}).") from None
