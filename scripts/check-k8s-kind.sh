#!/usr/bin/env bash
# Destructive to the disposable CI fixtures only. Never run against shared data.
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && $(kubectl config current-context) == kind-railway ]] || exit 2
api=http://127.0.0.1:18080
run=00000000-0000-4000-8000-000000000001
db() { kubectl exec -i deployment/postgres -- psql -U railway -d railway -v ON_ERROR_STOP=1 -At "$@"; }
forward() {
    kubectl port-forward svc/railway-api 18080:8080 >/tmp/railway-port-forward.log 2>&1 &
    forward_pid=$!
    curl -fsS --retry 8 --retry-delay 1 --retry-all-errors "$api/health/ready"
    curl -fsS "$api/metrics" | grep railway_http_duration_seconds_count
}
stop_forward() {
    kill "$forward_pid" 2>/dev/null || true
    wait "$forward_pid" || true
}
booking() { curl -fsS -H "$auth" "$api/v1/bookings/$id"; }

# Stall the read model so the real booking events below build up Kafka lag.
kubectl scale deployment/redis --replicas=0
kubectl wait --for=delete pod -l app=redis --timeout=90s
db < scripts/seed-demo.sql
token=$(kubectl exec deployment/railway-api -- railway-api issue-session 00000000-0000-4000-8000-000000000002)
echo "::add-mask::$token"
auth="Authorization: Bearer $token"
forward
id=$(curl -fsS -H "$auth" -H 'Idempotency-Key: kind-rollback' -H 'Content-Type: application/json' \
    -d "{\"run_id\":\"$run\",\"from_stop\":0,\"to_stop\":3,\"passengers\":2}" "$api/v1/holds" | jq -er .id)
curl -fsS -X PUT -H "$auth" -H 'Content-Type: application/json' \
    -d '{"travellers":[{"name":"Test One","age":30},{"name":"Test Two","age":31}]}' "$api/v1/bookings/$id/travellers"
curl -fsS -X POST -H "$auth" "$api/v1/bookings/$id/checkout"
for _ in {1..30}; do
    if booking | jq -e '.state == "CONFIRMED"' >/dev/null; then break; fi
    sleep 1
done
seats=$(booking | jq -ec 'select(.state=="CONFIRMED") | .seat_numbers | unique | select(length==2)')
stop_forward

# A real pod-template change, then undo to the exact original configuration.
original=$(kubectl get deployment railway-api -o json | jq -cS .spec.template)
kubectl set env deployment/railway-api QUEUE_MAX_STREAMS=96
kubectl rollout status deployment/railway-api --timeout=120s
kubectl get deployment railway-api -o json | jq -e '.spec.template.spec.containers[0].env | any(.name=="QUEUE_MAX_STREAMS" and .value=="96")'
kubectl rollout undo deployment/railway-api
kubectl rollout status deployment/railway-api --timeout=120s
[[ $(kubectl get deployment railway-api -o json | jq -cS .spec.template) == "$original" ]]
forward
booking | jq -e --argjson seats "$seats" '.state=="CONFIRMED" and (.seat_numbers | unique)==$seats'
stop_forward

# Keep the live replica count while switching controllers. Force an active window
# and reduce the lag threshold solely for this isolated, very small workload.
kubectl apply --dry-run=server -k ops/k8s/keda
start=$(TZ=Asia/Kolkata date -d '5 minutes ago' '+%-M %-H * * *')
end=$(TZ=Asia/Kolkata date -d '+1 hour' '+%-M %-H * * *')
sed -e "s|start: .*|start: \"$start\"|" -e "s|end: .*|end: \"$end\"|" \
    -e 's/lagThreshold: "250"/lagThreshold: "1"/' ops/k8s/keda/scalers.yaml | kubectl apply -f -
kubectl wait --for=condition=Ready scaledobject --all --timeout=90s
kubectl wait --for=jsonpath='{.status.availableReplicas}'=4 deploy/railway-api --timeout=180s
kubectl wait --for=condition=Active scaledobject/railway-projector --timeout=120s
for _ in {1..45}; do
    replicas=$(kubectl get deploy railway-projector -o jsonpath='{.status.availableReplicas}')
    if (( replicas >= 2 )); then break; fi
    sleep 2
done
(( replicas >= 2 && replicas <= 4 ))
kubectl get hpa
kubectl scale deployment/redis --replicas=1
kubectl rollout status deployment/redis --timeout=90s
event=$(db -c "SELECT event_id FROM outbox_events WHERE published_at IS NOT NULL ORDER BY aggregate_version DESC LIMIT 1")
test -n "$event"
for _ in {1..60}; do
    if [[ $(kubectl exec deploy/redis -- redis-cli exists "rail:event:{$run}:$event") == 1 ]]; then
        echo "Confirmed booking survived rollout and rollback. Projection resumed after Redis recovery."
        exit 0
    fi
    sleep 2
done
echo "Projector did not acknowledge the event in Redis" >&2
exit 1
