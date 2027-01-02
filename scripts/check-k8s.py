#!/usr/bin/env python3
"""Render both deployment paths offline and reject unsafe sizing or release drift."""

import argparse
import re
import subprocess
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]


def render(path):
    output = subprocess.check_output(["kubectl", "kustomize", path], cwd=ROOT)
    return {(item["kind"], item["metadata"]["name"]): item["spec"]
            for item in yaml.safe_load_all(output)}


def check(ok, message):
    if not ok:
        sys.exit(message)


def verify(path, max_connections, reserve):
    resources = render(path)
    api = resources["Deployment", "railway-api"]
    relay = resources["Deployment", "railway-relay"]
    projector = resources["Deployment", "railway-projector"]
    check(resources["Service", "railway-api"]["selector"] == api["selector"]["matchLabels"],
          "Service does not target the API")
    check(resources["PodDisruptionBudget", "railway-api"]["selector"] == api["selector"],
          "Disruption budget misses the API")
    check(api["strategy"]["rollingUpdate"] == {"maxSurge": 1, "maxUnavailable": 0},
          "Unsafe API rollout")
    for deployment in (api, relay, projector):
        spec = deployment["template"]["spec"]
        check(spec["automountServiceAccountToken"] is False, "Unexpected service account access")
        check(spec["containers"][0]["securityContext"]["allowPrivilegeEscalation"] is False,
              "Unexpected privilege escalation")
    if path.endswith("keda"):
        check("replicas" not in api and "replicas" not in projector, "HPA ownership conflict")
        schedule = resources["ScaledObject", "railway-api"]
        max_api = schedule["maxReplicaCount"]
        cron = schedule["triggers"][0]["metadata"]
        check(schedule["scaleTargetRef"]["name"] == "railway-api"
              and 2 <= schedule["minReplicaCount"] <= int(cron["desiredReplicas"]) <= max_api
              and cron["start"] != cron["end"], "Invalid sale pre-scaling limits")
        scaler = resources["ScaledObject", "railway-projector"]
        trigger = scaler["triggers"][0]["metadata"]
        env = {v["name"]: v["valueFrom"]["secretKeyRef"]
               for v in projector["template"]["spec"]["containers"][0]["env"]}
        check(scaler["scaleTargetRef"]["name"] == "railway-projector"
              and scaler["minReplicaCount"] >= 1 and trigger["offsetResetPolicy"] == "earliest",
              "Projector scaler target, minimum or offset policy drift")
        for field in ("consumerGroupFromEnv", "bootstrapServersFromEnv", "topicFromEnv"):
            check(not env[trigger[field]].get("optional"), f"{field} must be provided")
    else:
        max_api = api["replicas"]
        check(max_api >= 2, "At least two API replicas required")
    # The API server sizes its main pool from DATABASE_POOL_SIZE (default 12); the
    # queue pool is fixed, and the relay and one-off commands keep the default.
    # Projector never opens a SQL pool. Manifests leave the variable unset.
    source = (ROOT / "crates/api/src/main.rs").read_text()
    check("database_pool_size()" in source, "API main pool should read DATABASE_POOL_SIZE")
    fixed = [int(n) for n in re.findall(r"database_pool\((\d+)\)", source)]
    check(len(fixed) == 1, "Review SQLx pool accounting after startup changes")
    queue = fixed[0]
    settings = (ROOT / "crates/api/src/settings.rs").read_text()
    api_main = int(re.search(r"NotPresent\) => Ok\((\d+)\)", settings).group(1))
    steady = max_api * (api_main + queue) + relay["replicas"] * api_main
    overlap = 2 * steady  # old revision still draining during one full replacement
    check(reserve >= 1 and overlap + reserve <= max_connections,
          f"{path}: need >= {overlap + reserve} PostgreSQL slots including reserve")
    print(f"{path}: {steady} steady peak, {overlap} overlapping, {reserve} reserved")


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--max-connections", type=int, default=200)
parser.add_argument("--reserve", type=int, default=40)
args = parser.parse_args()
for path in ("ops/k8s", "ops/k8s/keda"):
    verify(path, args.max_connections, args.reserve)
image = "registry.example.org/railway@sha256:" + "b" * 64
command = [sys.executable, "ops/gitops/release.py", "a" * 40]
app = yaml.safe_load(subprocess.check_output([*command, image], cwd=ROOT))
source = app["spec"]["source"]
check(source["targetRevision"] == command[-1]
      and source["kustomize"]["images"] == [f"railway-api={image}"], "Release pins missing")
check(subprocess.run([*command, "railway-api:latest"], cwd=ROOT, capture_output=True).returncode,
      "Mutable release image accepted")
print("Release pins checked")
