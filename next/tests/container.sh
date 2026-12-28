#!/bin/bash
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
image=${1:-printpartner-next:local}
name="pp-next-test-${tmp##*.}"
cleanup(){
    if [[ -n "${running:-}" ]]; then docker stop --time 5 "$name" >/dev/null; fi
    rm -rf -- "$tmp"
}
trap cleanup EXIT
mkdir "$tmp/workshop"
node -e 'process.stdout.write(crypto.randomUUID())' > "$tmp/first-login"
port=$(node -e 'const s=require("node:net").createServer();s.listen(0,"127.0.0.1",()=>{console.log(s.address().port);s.close()})')
origin="http://127.0.0.1:$port"
launch(){
    docker run --detach --rm --name "$name" --publish "127.0.0.1:$port:8080" --cap-drop ALL --read-only --tmpfs /tmp:rw,nosuid,nodev,noexec,size=512m \
        --user "$(id -u):$(id -g)" --volume "$tmp/workshop:/data" --volume "$tmp/first-login:/bootstrap:ro" \
        --env "PP_NEXT_ORIGIN=$origin" --env PP_NEXT_PASSWORD_FILE=/bootstrap "$1" >/dev/null
    running=yes
    curl --noproxy '*' --max-time 15 --retry-delay 1 --retry 8 --retry-connrefused -fsS "$origin/health" -o "$tmp/health"
    grep -Fxq 'Print Partner ready' "$tmp/health"
}
launch "${PP_PREVIOUS_IMAGE:-$image}"
PP_TEST_REMOTE="$origin" PP_TEST_PASSWORD_FILE="$tmp/first-login" node tests/desktop.cjs
graph(){
PP_TEST_REMOTE="$origin" PP_TEST_PASSWORD_FILE="$tmp/first-login" node <<'JS'
const assert=require('node:assert/strict')
async function verify(){
  const url=process.env.PP_TEST_REMOTE+'/api/'
  const r=await fetch(url+'login',{method:'POST',headers:{'x-print-partner':'1','content-type':'application/json'},body:JSON.stringify({name:'After restart',password:require('node:fs').readFileSync(process.env.PP_TEST_PASSWORD_FILE,'utf8')})})
  assert.equal(r.status,200)
  const cookie=r.headers.get('set-cookie').split(';')[0]
  const get=path=>fetch(url+path,{headers:{cookie}})
  const {state}=await (await get('state')).json()
  const [b]=Object.values(state.builds)
  assert.equal(b.pieces.length,24)
  assert.equal(b.pieces.filter(u=>u.mark==='fitted'||u.mark==='verified').length,8)
  const bytes=Buffer.from(await (await get('backup/full')).arrayBuffer())
  assert.equal(bytes.toString('ascii',0,2),'PK')
  console.log(JSON.stringify([state.builds,state.sources,state.history]))
}
verify().catch(e=>{console.error(e.message);process.exitCode=1})
JS
}
graph > "$tmp/before"
docker stop --time 5 "$name" >/dev/null
running=
if [[ -n ${PP_BINARY:-} ]]; then
  "$PP_BINARY" --data "$tmp/workshop" --prepare-update "$tmp/recovery.ppnext" </dev/null > "$tmp/prepared"
  "$PP_BINARY" --data "$tmp/recovered" --restore "$tmp/recovery.ppnext" >/dev/null
fi
launch "$image"
graph > "$tmp/after"
cmp "$tmp/before" "$tmp/after"
if [[ -n ${PP_BINARY:-} ]]; then
  curl --noproxy '*' -fsS "$origin/health/version" > "$tmp/running"
  "$PP_BINARY" --identity > "$tmp/expected"
  python3 -c 'import json,sys
if json.load(open(sys.argv[1])) != json.load(open(sys.argv[2])): sys.exit("Wrong container version")' "$tmp/running" "$tmp/expected"
fi
echo 'PASS container replacement with preserved volume, authenticated graph, version and full backup'
