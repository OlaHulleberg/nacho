#!/bin/bash
set -eu
[[ "$*" == 'attestation verify SHA256SUMS --bundle bundle.json --repo OlaHulleberg/nacho --source-ref refs/heads/main --signer-workflow OlaHulleberg/nacho/.github/workflows/deploy-cf-worker.yml' ]]
base64 --decode <bundle.json > signature
openssl dgst -sha256 -verify "$HOME/public.pem" -signature signature SHA256SUMS
