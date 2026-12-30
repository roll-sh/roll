# Real Docker and BuildKit; AWS's registry unreachable for one, and answering 429 to the other.
set -uo pipefail
K=public.ecr.aws/vend/moby/buildkit:buildx-stable-1@sha256:806a47f64ca083ba5729962932a9a5221cce2caf09948e20e671161835091f0c
echo "ROW both there: $(scripts/ci-pull.sh "$K" 2>&1 | tail -1)"; docker image rm -f $(docker images -q --no-trunc) >/dev/null 2>&1
cat > /tmp/no.py <<'P'
import http.server
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(s):
        b=b'{"errors":[{"code":"TOOMANYREQUESTS","message":"Data limit exceeded"}]}'
        s.send_response(429); s.send_header("Content-Type","application/json"); s.send_header("Content-Length",str(len(b))); s.end_headers(); s.command!="HEAD" and s.wfile.write(b)
    do_HEAD=do_GET
    def log_message(s,f,*a): open("/tmp/asked","a").write(s.path+"\n")
http.server.ThreadingHTTPServer(("",80),H).serve_forever()
P
sudo python3 /tmp/no.py & sleep 1
echo "127.0.0.1 public.ecr.aws" | sudo tee -a /etc/hosts >/dev/null
image=$(scripts/ci-pull.sh "$K" 2>/tmp/err); echo "ROW AWS's away: rc $? came by $image; Docker said: $(head -1 /tmp/err | cut -c1-120)"
printf '[registry."public.ecr.aws"]\n  http = true\n' > /tmp/bk.toml
docker buildx create --name live --use --driver docker-container --driver-opt "image=$image" --driver-opt network=host --buildkitd-config /tmp/bk.toml --bootstrap >/tmp/boot 2>&1; echo "ROW a builder of that name: rc $? $(docker buildx inspect | grep -i 'buildkit version' | xargs)"
mkdir -p deploy/cloud/.prebuilt; printf '#!/bin/sh\n' > deploy/cloud/.prebuilt/rolld; cp deploy/cloud/.prebuilt/rolld deploy/cloud/.prebuilt/roll-fetch; chmod +x deploy/cloud/.prebuilt/*
source deploy/cloud/bases.sh
for target in fetch dashboard-runtime; do rm -f /tmp/said; build_image --builder live -f deploy/cloud/Dockerfile --build-arg ROLLD_STAGE=rolld-prebuilt --target $target --output type=cacheonly . >/tmp/said 2>&1; echo "ROW build of $target: rc $?; $(grep -c 'once more' /tmp/said) times once more"; grep -iE "toomany|429|once more" /tmp/said | sort | uniq -c | cut -c1-230 | sed 's/^/ROW   /' | head -4; grep -E "docker.io/library/(debian|node)" /tmp/said | head -2 | cut -c1-150 | sed 's/^/ROW   /'; done
echo "ROW the 429 was asked $(sort /tmp/asked | uniq -c | tr '\n' ';' | cut -c1-200)"
# The other way round: Docker Hub away.
sudo sed -i '/public.ecr.aws/d' /etc/hosts; echo "127.0.0.1 registry-1.docker.io" | sudo tee -a /etc/hosts >/dev/null
echo "ROW Docker Hub's away: $(scripts/ci-pull.sh "docker.io/library/debian:${1}" 2>/tmp/err)"
