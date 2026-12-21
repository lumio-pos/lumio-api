#!/usr/bin/env bash
# Restore drill on a throwaway PostgreSQL 18.7 container: migrate, seed two tenants, back up with
# pgBackRest, write more, wipe the cluster, restore, and compare the row counts of every tenant.
# Needs Docker. It touches no container but its own.
set -euo pipefail

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
name=lumio-drill-$$

docker build --quiet --tag lumio-drill "$repo/deploy/drill"
trap 'docker rm --force --volumes "$name" >/dev/null 2>&1 || true' EXIT
docker run --rm --name "$name" --user postgres --entrypoint bash \
	--volume "$repo:/src:ro" lumio-drill /src/deploy/drill/drill.sh
