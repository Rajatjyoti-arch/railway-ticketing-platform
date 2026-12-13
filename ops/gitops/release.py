#!/usr/bin/env python3
"""Render an Argo CD Application from immutable Git and image references."""

import argparse
import re

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("revision", help="40-character Git commit SHA")
parser.add_argument("image", help="registry/repository@sha256:<64 hex digits>")
args = parser.parse_args()
if not re.fullmatch("[a-f0-9]{40}", args.revision):
    parser.error("revision must be a full lowercase Git commit SHA")
if not re.fullmatch(r"[a-z0-9.-]+(?::[0-9]+)?/[a-z0-9._/-]+@sha256:[a-f0-9]{64}", args.image):
    parser.error("image must be a registry-qualified digest, without a tag")

print(f"""apiVersion: argoproj.io/v1alpha1
kind: Application
metadata:
  name: railway
  namespace: argocd
spec:
  project: railway
  source:
    repoURL: https://github.com/Rajatjyoti-arch/railway-ticketing-platform.git
    targetRevision: "{args.revision}"
    path: ops/k8s/keda
    kustomize:
      images:
        - railway-api={args.image}
  destination:
    server: https://kubernetes.default.svc
    namespace: railway
  ignoreDifferences:
    - group: apps
      kind: Deployment
      name: railway-api
      jsonPointers: [/spec/replicas]
    - group: apps
      kind: Deployment
      name: railway-projector
      jsonPointers: [/spec/replicas]
  syncPolicy:
    syncOptions: [RespectIgnoreDifferences=true]""")
