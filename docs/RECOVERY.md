# Recover a writer without restarting the API

The [recorded single-host drill](benchmarks/writer-reroute.json) preserved the confirmed booking, the payment attempt and its two seat claims. The same API accepted a fresh hold **0.683 seconds** after the stop began. A replacement synchronous standby held all four claims. The old writer stayed offline.

## Reproduce the drill

Use a non-root Linux shell, Python 3 and PostgreSQL server tools on `PATH`. The recorded run used PostgreSQL 17.12. This creates disposable data directories and private Unix sockets. The API binds to a random loopback port. Expected errors on stderr show the outage reaching the API and its workers.

```sh
cargo build --locked -p railway-api
RAILWAY_BIN=target/debug/railway-api python3 scripts/failover-drill.py \
  --reroute --output /tmp/railway-writer-reroute.json
```

The **local recovery targets** are zero lost confirmed bookings and a fresh successful write within 30 seconds. The timer runs from initiating the stop through the HTTP response for the new hold. The sample comprises one previously acknowledged Tatkal booking and one new General hold. It excludes fault detection and human response.

| Elapsed | Check |
| ---: | --- |
| Before stop | Confirm a two-segment booking using mock checkout and synchronous `remote_apply`. Save the client booking and attempt IDs and sample the writer's WAL flush position. Reject promotion while the primary is alive. |
| 0.103 s | Stop the old postmaster immediately. A retry must return HTTP 503. A deliberately unreachable WAL target must block promotion. |
| 0.269 s | Require a stopped primary, a candidate in recovery and replay through the sampled position before promotion. Verify the new primary is writable. |
| 0.569 s | Take a fresh base backup, start a replacement standby, verify synchronous replication and atomically rename the writer socket directory symlink. The API keeps its original database URL. |
| 0.683 s | Retry the original key and checkout. Require the same IDs, a single captured charge, two events and rejection of an overlapping hold before accepting the new one. Verify the new standby also has both bookings' claims. |

## Failure boundaries and rollback

- The harness controls the only processes that can start these clusters. It checks local `pg_ctl status` and the postmaster PID file. A network timeout on another machine provides no comparable fencing evidence.
- Before promotion, an uncertain fence, missing WAL or unknown writer identity stops the drill. Keep admission closed until one writer and a consistent timeline are proven.
- After promotion, leave the original instance isolated. If a fresh standby cannot synchronize, the harness keeps the endpoint closed. Repair replication from the promoted timeline. Rebuild a former primary as a replica before considering a new, separately fenced switchover.
- The replacement copies a tiny database. A hosted service should have spare replicas in independent failure domains and a writer endpoint controlled by its cluster manager. Exercise loss of the primary host, network partition, stale connections, independent backup restore and emergency access. Measure detection and response too. Keep client receipts outside the database failure domain and reconcile charges, events and bookings before reopening sales.

See [operations](OPERATIONS.md#exercise-primary-loss) for the separate disk-backed reboot and point-in-time restore tests. The [AWS backup vault](../ops/terraform/README.md) covers infrastructure configuration. Off-host upload, restore, hosted routing and independent-host loss still require a deployment exercise.
