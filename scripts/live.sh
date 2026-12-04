#!/usr/bin/env bash
# Update the rkos live dashboard (.live/state.json + activity log).
# usage:
#   scripts/live.sh set phase="Kernel-Boot" progress=30 status=running
#   scripts/live.sh log "message"
#   scripts/live.sh task <id> <pending|running|done|blocked|failed> [agent] [title]
#   scripts/live.sh tasks-json '[{"id":"t1","title":"...","state":"running","agent":"A"}]'
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .live
case "${1:-}" in
  set)
    shift
    args=()
    for kv in "$@"; do args+=("$kv"); done
    if [ ${#args[@]} -gt 0 ]; then
      python3 - "$@" <<'PY'
import json,sys,time,pathlib
p=pathlib.Path(".live/state.json")
st=json.loads(p.read_text()) if p.exists() else {}
for kv in sys.argv[1:]:
    k,_,v=kv.partition("=")
    if k=="progress":
        try: v=int(float(v))
        except: pass
    if k in ("tasks","artifacts"):
        try: v=json.loads(v)
        except: pass
    st[k]=v
st["updated"]=time.time()
p.write_text(json.dumps(st,indent=1))
PY
    fi
    ;;
  log)
    shift
    printf '%s %s\n' "$(date +%H:%M:%S)" "$*" >> .live/activity.log
    ;;
  task)
    id="$2"; state="$3"; agent="${4:-}"; title="${5:-}"
    python3 - "$id" "$state" "$agent" "$title" <<'PY'
import json,sys,pathlib,time
p=pathlib.Path(".live/state.json")
st=json.loads(p.read_text()) if p.exists() else {}
tasks=st.setdefault("tasks",[])
found=False
for t in tasks:
    if t.get("id")==sys.argv[1]:
        t["state"]=sys.argv[2]
        if sys.argv[3]: t["agent"]=sys.argv[3]
        if sys.argv[4]: t["title"]=sys.argv[4]
        found=True
if not found:
    tasks.append({"id":sys.argv[1],"title":sys.argv[4] or sys.argv[1],"state":sys.argv[2],"agent":sys.argv[3]})
st["updated"]=time.time()
p.write_text(json.dumps(st,indent=1))
PY
    ;;
  tasks-json)
    python3 - "$2" <<'PY'
import json,sys,pathlib,time
p=pathlib.Path(".live/state.json")
st=json.loads(p.read_text()) if p.exists() else {}
st["tasks"]=json.loads(sys.argv[1])
st["updated"]=time.time()
p.write_text(json.dumps(st,indent=1))
PY
    ;;
  *) echo "usage: live.sh set|log|task|tasks-json ..." >&2; exit 2 ;;
esac
