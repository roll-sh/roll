set -uo pipefail
K=moby/buildkit:buildx-stable-1@sha256:806a47f64ca083ba5729962932a9a5221cce2caf09948e20e671161835091f0c; for i in 1 2 3 4; do docker pull -q $K && break; sleep 15; done
docker run -d -p 5000:5000 --name reg registry:2 >/dev/null 2>&1; sleep 2; BASES=()
while IFS== read -r name image; do i=${image##*/}; for n in 1 2 3 4; do docker buildx imagetools create -t localhost:5000/${i%%:*}:base docker.io/library/$i >/dev/null 2>/tmp/e && break; tail -1 /tmp/e; sleep 15; done; BASES+=(--build-arg "$name=localhost:5000/${i%%:*}@sha256:${image##*:}"); done < <(sed -n 's/^ARG \([A-Z]*_IMAGE\)=/\1=/p' deploy/cloud/Dockerfile)
echo "ROW bases: ${BASES[*]}" | cut -c1-240
mkdir -p deploy/cloud/.prebuilt; printf '#!/bin/sh\n' > deploy/cloud/.prebuilt/rolld; cp deploy/cloud/.prebuilt/rolld deploy/cloud/.prebuilt/roll-fetch; chmod +x deploy/cloud/.prebuilt/*
{ echo '# syntax=docker/dockerfile:1'; cat deploy/cloud/Dockerfile; } > /tmp/with; cp deploy/cloud/Dockerfile.dockerignore /tmp/with.dockerignore; cp deploy/cloud/Dockerfile /tmp/without; cp deploy/cloud/Dockerfile.dockerignore /tmp/without.dockerignore
new() { docker buildx create --name $1 --driver docker-container --driver-opt image=$K --driver-opt network=host --bootstrap >/dev/null 2>&1; echo "ROW builder $1: $(docker buildx inspect $1 | grep -i 'buildkit version' | xargs)"; }
b() { local who=$1 f=$2 t=$3; shift 3; docker buildx build --progress plain --builder $who -f $f "${BASES[@]}" --build-arg ROLLD_STAGE=rolld-prebuilt ${t:+--target $t} "$@" . > /tmp/said 2>&1; echo "ROW $who, $f, ${t:-the image}: rc $?; $(grep -cE '^#[0-9]+ CACHED' /tmp/said) cached, $(grep -cE '^#[0-9]+ DONE [1-9][0-9]*\.' /tmp/said) steps over a second; frontend from Docker Hub: $(grep -c 'docker.io/docker/dockerfile' /tmp/said)"; grep -E "^ERROR|^#.*ERROR" /tmp/said | head -3 | sed 's/^/ROW   /'; }
new one
for t in fetch dashboard-assets ""; do b one /tmp/with "$t" --output "type=oci,dest=/tmp/w-${t:-image}.tar"; done
for t in fetch dashboard-assets ""; do b one /tmp/without "$t" --output "type=oci,dest=/tmp/o-${t:-image}.tar"; grep -E '^#[0-9]+ \[' /tmp/said | cut -d' ' -f1 | sort -u > /tmp/steps; echo "ROW   its steps: $(wc -l < /tmp/steps), of them not cached: $(for s in $(cat /tmp/steps); do grep -q "^$s CACHED" /tmp/said || grep "^$s \[" /tmp/said | head -1; done | cut -c1-90 | tr '\n' ';')"; done
python3 - <<'P'
import tarfile,json
def of(p):
    t=tarfile.open(p); r=lambda d: json.load(t.extractfile("blobs/sha256/"+d.split(":")[1])); m=json.load(t.extractfile("index.json"))["manifests"][0]
    x=r(m["digest"])
    while "manifests" in x: x=r([y for y in x["manifests"] if y["platform"]["os"]!="unknown"][0]["digest"])
    c=r(x["config"]["digest"]); return [l["digest"] for l in x["layers"]], c["config"], [h.get("created_by") for h in c["history"]]
for n in ("fetch","dashboard-assets","image"):
    a,b=of(f"/tmp/w-{n}.tar"),of(f"/tmp/o-{n}.tar"); print(f"ROW {n}: {len(a[0])} layers, the same: {a[0]==b[0]}; settings the same: {a[1]==b[1]}; history the same: {a[2]==b[2]}")
P
echo "127.0.0.1 registry-1.docker.io auth.docker.io docker.io index.docker.io" | sudo tee -a /etc/hosts >/dev/null
docker image inspect $K >/dev/null && new two
b two /tmp/with fetch --output type=cacheonly; b two /tmp/without fetch --output type=cacheonly; b two /tmp/without "" --output type=cacheonly
