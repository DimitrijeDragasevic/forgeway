#!/bin/bash
# Stage B's Neon setup, after setup-b.sh, run as root while the route out is open:
# Docker, slice 1's Neon stack (copied in by run.sh to /opt/mf/s1/neon) set up for
# PostgreSQL 16 in /opt/mf-neon, its storage image pulled by digest, and its compute
# image built from the PostgreSQL 16 compute pinned by digest. Starts no container.
# A failed step writes its public command to $FAILED and exits 1; stage B then reports
# the Neon pairs as unavailable with that command.
#
#   setup-neon.sh KEY   KEY: run.sh's neon_key, 16 hex digits over this script and slice
#                       1's Neon stack; the marker of a finished setup is named by it
set -uo pipefail
KEY=${1:-}
[[ $KEY =~ ^[0-9a-f]{16}$ ]] || { echo "[setup-neon] the key is not 16 hex digits" >&2; exit 2; }
MARK=/var/lib/mf/setup-b-neon-$KEY
FAILED=/var/lib/mf/setup-neon-failed
[ -e "$MARK" ] && exit 0
mkdir -p "$(dirname "$MARK")"
# A marker of another key stands for another script or stack: the setup starts over.
rm -f /var/lib/mf/setup-b-neon-* "$FAILED"
STORAGE=ghcr.io/neondatabase/neon@sha256:7a4f124917bb929964b2d696d710f19584f80bb9bd51b2af4a6e2425434c761f
COMPUTE16=ghcr.io/neondatabase/compute-node-v16@sha256:b3e151661bd2ee11eb2843c8926001966cb23969227e9673c5f42fc3fbe14249
DIR=/opt/mf-neon

# step LABEL CMD...: runs CMD; on failure records LABEL (a public command) and stops.
step() {
  local label=$1
  shift
  echo "[setup-neon] $label" >&2
  if ! "$@"; then
    echo "$label" > "$FAILED"
    echo "[setup-neon] failed: $label" >&2
    exit 1
  fi
}

export DEBIAN_FRONTEND=noninteractive
step "apt-get update" apt-get update -qq
step "apt-get install docker.io docker-compose-v2" \
  apt-get install -y -qq docker.io docker-compose-v2
step "systemctl enable --now docker" systemctl enable --now docker
step "cp -a /opt/mf/s1/neon /opt/mf-neon" bash -c "rm -rf '$DIR' && cp -a /opt/mf/s1/neon '$DIR'"
# Every compute runs with autovacuum off and huge_pages off (README.md, Database
# conditions): each is added after fsync when the pinned copy lacks it, in the layout of
# the autovacuum entry database-fork's config.json has from its commit 18b566b on; a
# copy that has one is left as it is. And with the shared buffers of the process
# arm's database, initdb's 128MB, in place of slice 1's 1MB (README.md, Stage B's
# sizes); stage B checks the two match (neon_buffers_match).
step "python3 autovacuum huge_pages shared_buffers config.json" python3 - "$DIR/compute_wrapper/var/db/postgres/configs/config.json" <<'EOF'
import json, re, sys
path = sys.argv[1]
BUFFERS = "128MB"
OFF = (("autovacuum", "bool"), ("huge_pages", "enum"))
text = open(path).read()
names = {s["name"] for s in json.loads(text)["spec"]["cluster"]["settings"]}
add = "".join(f'                {{\n                    "name": "{name}",\n                    "value": "off",\n'
              f'                    "vartype": "{vartype}"\n                }},\n' for name, vartype in OFF if name not in names)
if add:
    at = text.index('"name": "fsync",')
    at = text.index("},\n", at) + len("},\n")
    text = text[:at] + add + text[at:]
text = re.sub(r'("name": "shared_buffers",\n\s*"value": )"[^"\n]*"', r'\g<1>"' + BUFFERS + '"', text)
open(path, "w").write(text)
settings = json.loads(open(path).read())["spec"]["cluster"]["settings"]
value = (lambda name: [s["value"] for s in settings if s["name"] == name])
sys.exit(0 if all(value(name) == ["off"] for name, _ in OFF) and value("shared_buffers") == [BUFFERS] else 1)
EOF
# The compute image from PostgreSQL 16's compute (slice 1 builds 17's), and the storage
# on this VM's data disk.
step "sed FROM compute-node-v16 Dockerfile" \
  sed -i -E "s|^FROM ghcr.io/neondatabase/compute-node-v17@sha256:[0-9a-f]{64}$|FROM $COMPUTE16|" \
  "$DIR/compute_wrapper/Dockerfile"
step "grep FROM compute-node-v16 Dockerfile" grep -qx "FROM $COMPUTE16" "$DIR/compute_wrapper/Dockerfile"
# That image is Debian 11, whose packages have moved from deb.debian.org (it still lists
# them, but serves 404) to archive.debian.org; its apt reads from there before the build's
# apt-get runs.
ARCHIVE='RUN sed -i "s|http://deb.debian.org/|http://archive.debian.org/|g" /etc/apt/sources.list'
step "sed archive.debian.org Dockerfile" sed -i "/^USER root\$/a $ARCHIVE" "$DIR/compute_wrapper/Dockerfile"
step "grep archive.debian.org Dockerfile" \
  bash -c "[[ \$(grep -A1 -x 'USER root' '$DIR/compute_wrapper/Dockerfile' | tail -n 1) == '$ARCHIVE' ]]"
# Every mention, its header comment's too, so that no mount is left on the old path.
step "sed /mnt/data/neon /data/neon docker-compose.yml" sed -i 's|/mnt/data/neon|/data/neon|g' "$DIR/docker-compose.yml"
step "grep /data/neon docker-compose.yml" \
  bash -c "! grep -q /mnt/data/neon '$DIR/docker-compose.yml' && grep -q ' - /data/neon/' '$DIR/docker-compose.yml'"
step "docker pull ghcr.io/neondatabase/neon@sha256" docker pull -q "$STORAGE"
step "docker compose build compute1" bash -c "cd '$DIR' && PG_VERSION=16 docker compose -p mfneon build -q compute1"
step "docker image inspect built-compute" docker image inspect built-compute
touch "$MARK"
