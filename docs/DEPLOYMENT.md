# Kubernetes release and recovery

Use a disposable cluster first. The manifests expose a private ClusterIP and keep local sessions and mock payments. Neither profile creates cloud infrastructure, a public endpoint or a database.

| Profile | API pods | Outbox relay | Availability projector | Peak PostgreSQL connections |
| --- | --- | --- | --- | --- |
| [Fixed](../ops/k8s) | 2 | 1 | 1 | 46 steady, 92 with both revisions |
| [KEDA](../ops/k8s/keda) | 2–4 | 1 | 1–4 | 80 steady, 160 with both revisions |

## Verify before applying

With Python 3, PyYAML and kubectl on PATH, run these checks without contacting a cluster.

```sh
python3 scripts/check-k8s.py --max-connections 200 --reserve 40
kubectl kustomize ops/k8s/keda
```

Each API shares 12 booking and worker connections and a separate five-connection queue pool. The relay has 12. The projector has zero. At the scheduled peak this gives `4 × (12 + 5) + 12 = 80`. Budget for a full draining revision because [terminating pods can outlive the rolling surge limit](https://kubernetes.io/docs/concepts/workloads/controllers/deployment/#rolling-update-deployment). The check requires room for 160 plus 40 example slots for administration, migration, incident access and other users. Verify actual database and pooler limits, reserve requirements and measured CPU and memory before enabling this profile. Serialize rollouts and wait for old pods to exit. Overlapping upgrades, extra clients or stuck pods can exceed the model.

## Start a private test release

1. Use the [fixed profile procedure](OPERATIONS.md#kubernetes) for the kind image and local dependencies. Shared clusters need a registry image pinned by digest. A selector on each container reads its required keys from the namespace's `railway-connections` Secret. The API reads `DATABASE_URL`, `REDIS_URL` and optional `MOCK_WEBHOOK_KEY`. The relay reads `DATABASE_URL`, `KAFKA_BROKERS` and optional `KAFKA_TOPIC`. The projector reads `REDIS_URL`, `KAFKA_BROKERS` and optional `KAFKA_TOPIC`, `KAFKA_GROUP` and `KAFKA_DEAD_LETTER_TOPIC`. Add other runtime settings explicitly in your overlay. Restart pods after rotating environment-backed secrets.
2. For the scaled profile install [KEDA](https://keda.sh/docs/2.21/deploy/) on the test cluster. The [kind workflow](../.github/workflows/cluster.yml) pins the release manifest and checks its SHA-256. Provide **explicit** `KAFKA_TOPIC` and `KAFKA_GROUP` values, for example `railway.booking.v1` and `railway-availability-v1`. Create at least four partitions for four useful consumers. Ensure every advertised broker address resolves from both the application and KEDA namespaces. This fixture assumes a private plaintext test broker. Configure authenticated encrypted connections for both clients before using a hosted broker.
3. On a fresh test namespace with secrets and dependencies ready, select one profile. Keep traffic closed until all API replicas are ready.

```sh
kubectl apply --dry-run=server -k ops/k8s/keda
kubectl apply -k ops/k8s/keda
kubectl wait --for=condition=Ready scaledobject/railway-api scaledobject/railway-projector --timeout=120s
kubectl rollout status deployment/railway-api --timeout=180s
kubectl get hpa,scaledobject,pdb
```

The API [cron trigger](https://keda.sh/docs/2.21/scalers/cron/) requests four replicas daily from 09:50 to 11:20 Asia/Kolkata. Outside that window it returns toward two with a five-minute stabilization window and at most one decrease per minute. The admission budget remains shared in PostgreSQL. The [Kafka trigger](https://keda.sh/docs/2.21/scalers/apache-kafka/) targets 250 lagging messages per projector with a floor of one. Lag on a single hot partition can remain high even at four replicas. Check Redis health and partition skew before raising limits. The schedule and threshold are initial policies pending workload measurements.

Avoid applying a fixed replica count over active HPAs. During a migration from a fixed deployment, prepare the topic and group first and add the two ScaledObjects before handing replica ownership to the HPAs. Removing a previously applied replica count can transiently reset the API to one. Change controllers during a drained window. The API uses zero planned unavailability, a one-pod surge and five seconds of minimum readiness. The disruption budget limits voluntary evictions to one unavailable API. Soft hostname spread allows a single-node lab.

## Promote and roll back

The optional [Argo CD renderer](../ops/gitops/release.py) requires a full Git SHA and immutable image digest. Supply the digest produced by your registry build for that exact revision. Pre-create the `railway` namespace and an Argo CD project named `railway` limited to this repository, namespace and required namespaced resource kinds.

```sh
python3 ops/gitops/release.py "$(git rev-parse HEAD)" "$IMAGE_WITH_DIGEST" > /tmp/railway-release.yaml
```

Review and commit the generated Application in the cluster configuration repository. Sync manually after checking the rendered diff, migration compatibility and readiness. [RespectIgnoreDifferences](https://argo-cd.readthedocs.io/en/stable/user-guide/sync-options/#respect-ignore-differences-configs) keeps the two HPA-managed replica fields out of subsequent syncs. Revert the Git and image pins together for a compatible rollback. On a manually managed lab, `kubectl rollout undo deployment/railway-api` followed by `kubectl rollout status deployment/railway-api` restores the preceding pod template. Database migrations persist. Follow the [migration maintenance procedure](OPERATIONS.md#upgrade-across-migrations-0014-and-0015) when versions cannot overlap safely.

## Exercise the release

The manual **Kubernetes smoke** workflow builds the app, replaces a pod, stops Redis and confirms two seats through the API. It rolls out a changed queue limit, restores the previous pod template and checks the same paid booking and seat numbers. It then temporarily opens the cron window and lowers the lag threshold to one event, requires four available API replicas and at least two projectors, restores Redis and checks the projected event. The [drill](../scripts/check-k8s-kind.sh) is restricted to the disposable CI kind context. A successful run demonstrates local controller behavior with one binary and test thresholds. It leaves cross-version compatibility, hosted networking, separate failure domains, peak sizing and Argo CD reconciliation for staging.
