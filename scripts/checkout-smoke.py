"""Exercise checkout across a process restart on a dedicated local/CI database."""
import json
import os
import subprocess
import time
import urllib.request
import uuid
from pathlib import Path

API = os.environ.get("RAILWAY_BIN", "target/debug/railway-api")
RECOVERY_API = os.environ.get("RAILWAY_ROLLBACK_BIN", API)
BASE = "http://127.0.0.1:8080"
OWNER = str(uuid.uuid4())


def start(binary):
    process = subprocess.Popen([binary], stdout=subprocess.DEVNULL)
    try:
        for _ in range(100):
            if process.poll() is not None:
                raise RuntimeError("API exited before readiness")
            try:
                with urllib.request.urlopen(BASE + "/health/ready", timeout=1) as result:
                    if result.status == 200:
                        return process
            except OSError:
                time.sleep(0.1)
        raise TimeoutError("API readiness")
    except BaseException:
        process.kill()
        process.wait()
        raise


def main():
    # The caller supplies a disposable database with migrations and demo inventory.
    token = subprocess.check_output([API, "issue-session", OWNER], text=True).strip()
    subprocess.run(["psql", os.environ["DATABASE_URL"], "-v", "ON_ERROR_STOP=1",
                    "-f", str(Path("scripts/seed-demo.sql"))], check=True)

    def request(path, data=None):
        headers = {"Authorization": f"Bearer {token}", "Content-Type": "application/json",
                   "Idempotency-Key": "restart-checkout"}
        body = None if data is None else json.dumps(data).encode()
        with urllib.request.urlopen(urllib.request.Request(BASE + path, body, headers), timeout=5) as response:
            return json.load(response)

    process = start(API)
    try:
        hold = request("/v1/holds", {"run_id": "00000000-0000-4000-8000-000000000001",
                                    "from_stop": 0, "to_stop": 3, "passengers": 2})
        booking = "/v1/bookings/" + hold["id"]
        first = request(booking + "/checkout", {})
        process.kill()
        process.wait()
        process = start(RECOVERY_API)
        for expected in ["PAID", "REFUNDED"]:
            for _ in range(50):
                result = request(booking + "/checkout", {})
                assert result["attempt_id"] == first["attempt_id"]
                if result["state"] == expected:
                    break
                time.sleep(0.1)
            else:
                raise TimeoutError(expected)
            if expected == "PAID":
                assert request(booking)["state"] == "CONFIRMED"
                assert request(booking + "/cancel", {})["state"] == "CANCELLED"
        print("Restart, payment replay, confirmation and refund passed")
    finally:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=10)


if __name__ == "__main__":
    main()
