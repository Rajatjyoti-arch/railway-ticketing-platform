"""Exercise checkout across a process restart on a dedicated local/CI database."""
import http.client
import json
import os
import socket
import subprocess
import threading
import time
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

from vm_lab import free_port

API = os.environ.get("RAILWAY_BIN", "target/debug/railway-api")
RECOVERY_API = os.environ.get("RAILWAY_ROLLBACK_BIN", API)
ADDRESS = f"127.0.0.1:{free_port()}"
BASE = f"http://{ADDRESS}"
OWNER = str(uuid.uuid4())


def start(binary):
    process = subprocess.Popen([binary], env=dict(os.environ, BIND_ADDR=ADDRESS, REQUIRE_TRAVELLERS="false",
                                              CANCELLATION_RULES="full-refund", CHART_HOURS="0"), stdout=subprocess.DEVNULL)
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


class DropResponseHandler(BaseHTTPRequestHandler):
    """Forward one checkout, observe the committed response, then close the client socket."""

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length)
        headers = {key: value for key, value in self.headers.items()
                   if key.lower() not in {"host", "connection", "content-length"}}
        upstream = http.client.HTTPConnection(ADDRESS, timeout=5)
        upstream.request("POST", self.path, body, headers)
        response = upstream.getresponse()
        self.server.upstream_status = response.status
        self.server.upstream_body = response.read()
        upstream.close()
        self.server.release_response.wait(timeout=8)
        self.close_connection = True

    def log_message(self, format, *args):
        pass


def main():
    # The caller supplies a disposable database with migrations and demo inventory.
    token = subprocess.check_output([API, "issue-session", OWNER], text=True).strip()
    subprocess.run(["psql", os.environ["DATABASE_URL"], "-v", "ON_ERROR_STOP=1",
                    "-f", str(Path("scripts/seed-demo.sql"))], check=True)

    def request(path, data=None, base=BASE, timeout=5, key="restart-checkout"):
        headers = {"Authorization": f"Bearer {token}", "Content-Type": "application/json",
                   "Idempotency-Key": key}
        body = None if data is None else json.dumps(data).encode()
        with urllib.request.urlopen(urllib.request.Request(base + path, body, headers), timeout=timeout) as response:
            return json.load(response)

    def scalar(query):
        return subprocess.check_output(
            ["psql", "-XAtq", "-v", "ON_ERROR_STOP=1", os.environ["DATABASE_URL"], "-c", query],
            text=True,
        ).strip()

    process = start(API)
    try:
        # Abort an ordinary hold upload before its complete JSON body reaches
        # the extractor. The same idempotency key remains usable for retry.
        upload_key = "interrupted-upload-" + uuid.uuid4().hex
        hold_payload = {"run_id": "00000000-0000-4000-8000-000000000001",
                        "from_stop": 0, "to_stop": 3, "passengers": 1}
        hold_body = json.dumps(hold_payload).encode()
        headers = (f"POST /v1/holds HTTP/1.1\r\nHost: {ADDRESS}\r\n"
                   f"Authorization: Bearer {token}\r\nContent-Type: application/json\r\n"
                   f"Idempotency-Key: {upload_key}\r\nContent-Length: {len(hold_body)}\r\n"
                   "Connection: close\r\n\r\n").encode()
        with socket.create_connection(("127.0.0.1", int(ADDRESS.rsplit(":", 1)[1])), timeout=5) as client:
            client.sendall(headers + hold_body[:-1])
            client.shutdown(socket.SHUT_WR)
            with client.makefile("rb") as reply:
                status = reply.readline().split()
            assert not status or status[1:2] == [b"400"], status

        interrupted_rows = scalar(
            "SELECT count(*) FROM bookings "
            f"WHERE owner_id='{OWNER}' AND idempotency_key='{upload_key}'"
        )
        assert interrupted_rows == "0", interrupted_rows
        retried_hold = request("/v1/holds", hold_payload, key=upload_key)
        replayed_hold = request("/v1/holds", hold_payload, key=upload_key)
        assert retried_hold["id"] == replayed_hold["id"]
        retry_rows = scalar(
            "SELECT count(*) || ':' || (SELECT count(*) FROM payments p JOIN bookings b "
            "ON b.id=p.booking_id WHERE b.owner_id="
            f"'{OWNER}' AND b.idempotency_key='{upload_key}') FROM bookings "
            f"WHERE owner_id='{OWNER}' AND idempotency_key='{upload_key}'"
        )
        assert retry_rows == "1:0", retry_rows
        assert request("/v1/bookings/" + retried_hold["id"] + "/cancel", {})["state"] == "CANCELLED"

        hold = request("/v1/holds", {"run_id": "00000000-0000-4000-8000-000000000001",
                                    "from_stop": 0, "to_stop": 3, "passengers": 2})
        booking = "/v1/bookings/" + hold["id"]
        # On the first attempt the socket closes. On the second it stays open
        # with no response bytes until the passenger's read deadline passes.
        attempts = []
        for failure in (http.client.RemoteDisconnected, TimeoutError):
            with HTTPServer(("127.0.0.1", 0), DropResponseHandler) as proxy:
                proxy.release_response = threading.Event()
                if failure is http.client.RemoteDisconnected:
                    proxy.release_response.set()
                thread = threading.Thread(target=proxy.handle_request, daemon=True)
                thread.start()
                try:
                    request(booking + "/checkout", {}, base=f"http://127.0.0.1:{proxy.server_port}",
                            timeout=1 if failure is TimeoutError else 5)
                except failure:
                    pass
                else:
                    raise AssertionError("checkout response unexpectedly reached the client")
                finally:
                    proxy.release_response.set()
                    thread.join(timeout=6)
                assert proxy.upstream_status == 200, proxy.upstream_status
                attempts.append(json.loads(proxy.upstream_body)["attempt_id"])
        attempt_id = str(uuid.UUID(attempts[0]))
        assert attempts == [attempt_id, attempt_id], attempts
        replay = request(booking + "/checkout", {})
        assert replay["attempt_id"] == attempt_id
        assert replay["state"] in {"PENDING", "PAID"}
        payment_rows = scalar(
            "SELECT count(*) || ':' || min(attempt_id::text) || ':' || min(amount_minor) "
            f"FROM payments WHERE booking_id='{hold['id']}'"
        )
        assert payment_rows == f"1:{attempt_id}:20000", payment_rows
        process.kill()
        process.wait()
        process = start(RECOVERY_API)
        for expected in ["PAID", "REFUNDED"]:
            for _ in range(300):
                result = request(booking + "/checkout", {})
                assert result["attempt_id"] == attempt_id
                if result["state"] == expected:
                    break
                time.sleep(0.1)
            else:
                raise TimeoutError(expected)
            if expected == "PAID":
                assert request(booking)["state"] == "CONFIRMED"
                ledger = scalar(
                    f"SELECT count(*) || ':' || min(amount_minor) FROM mock_charges "
                    f"WHERE attempt_id='{attempt_id}'"
                )
                assert ledger == "1:20000", ledger
                claims = scalar(
                    f"SELECT count(*) FROM seat_segment_claims WHERE booking_id='{hold['id']}'"
                )
                assert claims == "6", claims
                assert request(booking + "/cancel", {})["state"] == "CANCELLED"
        refunded = scalar(f"SELECT outcome FROM mock_charges WHERE attempt_id='{attempt_id}'")
        assert refunded == "REFUNDED", refunded
        assert scalar(f"SELECT count(*) FROM seat_segment_claims WHERE booking_id='{hold['id']}'") == "0"
        print("Interrupted hold upload made no booking; complete retry created one hold. Lost checkout response and API restart recovered one payment, six claims and a full refund")
    finally:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=10)


if __name__ == "__main__":
    main()
