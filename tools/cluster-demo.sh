#!/usr/bin/env bash
# A RoomLog cluster on one machine: a control service, two nodes and a router,
# with a directory standing in for object storage. Checks routing, moving a
# church, a node dying, and the control service going away.
#
#   cargo build --release && tools/cluster-demo.sh [target/release/roomlog]
#
# Everything lives in a temporary directory, removed at the end (set KEEP=1 to keep it).
set -uo pipefail

BIN=$(realpath "${1:-target/release/roomlog}")
WORK=$(mktemp -d)
FAILED=0
PIDS=()

free_port() { python3 -c 'import socket;s=socket.socket();s.bind(("127.0.0.1",0));print(s.getsockname()[1])'; }
CPORT=$(free_port) APORT=$(free_port) BPORT=$(free_port) RPORT=$(free_port)

export CLUSTER_SECRET=demo-secret-0123456789abcdef
export CONTROL_URL=http://127.0.0.1:$CPORT
export REPLICA_URL=file://$WORK/replicas
export BASE_DOMAIN=rooms.test
# Plain HTTP here; hosted servers send Secure cookies by default.
export COOKIE_SECURE=0
export RUST_LOG=${RUST_LOG:-info}
unset DATABASE_PATH DATA_DIR

cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null; done
  wait 2>/dev/null
  if [ "${KEEP:-}" = 1 ]; then echo "Kept $WORK"; else rm -rf "$WORK"; fi
}
trap cleanup EXIT

start_control() { DATA_DIR=$WORK/control BIND=127.0.0.1:$CPORT "$BIN" control >>"$WORK/control.log" 2>&1 & CONTROL=$!; PIDS+=($CONTROL); }
start_node() { # id port
  NODE_ID=$1 NODE_ADDR=http://127.0.0.1:$2 DATA_DIR=$WORK/$1 BIND=127.0.0.1:$2 "$BIN" node >>"$WORK/$1.log" 2>&1 &
  PIDS+=($!); eval "NODE_$1=$!"
}

ok() { echo "  ok    $*"; }
bad() { echo "  FAIL  $*"; FAILED=1; }
check() { # description, command...
  local what=$1; shift
  if "$@"; then ok "$what"; else bad "$what"; fi
}

# A request to a church (or the main domain) through the router.
req() { # host method path [json]
  curl -s -m 20 -H "Host: $1" -H 'Content-Type: application/json' -b "$WORK/cookies-$1" -c "$WORK/cookies-$1" \
    -X "$2" ${4:+-d "$4"} -w '\n%{http_code}' "http://127.0.0.1:$RPORT$3"
}
status() { req "$@" | tail -1; }
body() { req "$@" | sed '$d'; }
where() { "$BIN" cluster list 2>/dev/null | awk -v s="$1" '$1 == s { print $2 " " $4 }'; }  # node epoch
wait_until() { # seconds, command...
  local deadline=$((SECONDS + $1)); shift
  until "$@"; do [ $SECONDS -ge $deadline ] && return 1; sleep 0.5; done
}

# The checks run in subshells.
export -f req status body
export WORK RPORT

echo "Starting a control service, nodes a and b, and a router in $WORK"
start_control
start_node a "$APORT"
start_node b "$BPORT"
BIND=127.0.0.1:$RPORT "$BIN" router >>"$WORK/router.log" 2>&1 & PIDS+=($!)
wait_until 15 bash -c "\"$BIN\" cluster nodes 2>/dev/null | grep -c ' up ' | grep -q 2" || { echo "nodes didn't come up"; cat "$WORK"/*.log; exit 1; }

echo "Creating churches"
echo 'grace-password' | "$BIN" cluster create grace "Grace Church" --demo >/dev/null
echo 'hope-password1' | "$BIN" cluster create hope "Hope Chapel" >/dev/null
"$BIN" cluster list
sleep 1.5 # routers pick up the map once a second

echo "Routing"
check "grace answers through the router" bash -c "[[ \$(body grace.$BASE_DOMAIN GET /api/public/info) == *'Grace Church'* ]]"
check "hope answers through the router" bash -c "[[ \$(body hope.$BASE_DOMAIN GET /api/public/info) == *'Hope Chapel'* ]]"
check "an unknown address says so" bash -c "[ \$(status nowhere.$BASE_DOMAIN GET /api/public/info) = 404 ]"
check "the main domain answers" bash -c "[ \$(status $BASE_DOMAIN GET /api/platform/info) = 200 ]"
check "staff can log in at grace" bash -c "[ \$(status grace.$BASE_DOMAIN POST /api/login '{\"username\":\"admin\",\"password\":\"grace-password\"}') = 200 ]"
check "and add a room" bash -c "[ \$(status grace.$BASE_DOMAIN POST /api/rooms '{\"name\":\"Before the move\"}') = 200 ]"
FROM=$(where grace | cut -d' ' -f1)
OTHER=$([ "$FROM" = a ] && echo b || echo a)
check "a node refuses a church that isn't its own (421)" bash -c \
  "[ \$(curl -s -o /dev/null -w '%{http_code}' -H 'Host: grace.$BASE_DOMAIN' http://127.0.0.1:\$( [ $OTHER = a ] && echo $APORT || echo $BPORT )/api/public/info) = 421 ]"

echo "Moving grace from $FROM to $OTHER"
"$BIN" cluster move grace >/dev/null
check "a request during the move waits and succeeds" bash -c "[ \$(status grace.$BASE_DOMAIN GET /api/rooms) = 200 ]"
check "grace is on $OTHER with epoch 2" wait_until 10 bash -c "[ \"\$(\"$BIN\" cluster list 2>/dev/null | awk '\$1==\"grace\"{print \$2\" \"\$4}')\" = '$OTHER 2' ]"
check "its data came along, and the session still works" bash -c "[[ \$(body grace.$BASE_DOMAIN GET /api/rooms) == *'Before the move'* ]]"
check "and it takes changes" bash -c "[ \$(status grace.$BASE_DOMAIN POST /api/rooms '{\"name\":\"After the move\"}') = 200 ]"

echo "A node dies"
HOPE_NODE=$(where hope | cut -d' ' -f1)
check "staff log in at hope" bash -c "[ \$(status hope.$BASE_DOMAIN POST /api/login '{\"username\":\"admin\",\"password\":\"hope-password1\"}') = 200 ]"
check "and add a room" bash -c "[ \$(status hope.$BASE_DOMAIN POST /api/rooms '{\"name\":\"Saved before the crash\"}') = 200 ]"
sleep 3 # copies are made after 2 quiet seconds
eval "VICTIM=\$NODE_$HOPE_NODE"
kill -9 "$VICTIM"
echo "  (killed node $HOPE_NODE with SIGKILL at ${SECONDS}s)"
T0=$SECONDS
check "hope is answered again after failover" wait_until 40 bash -c "[ \$(status hope.$BASE_DOMAIN GET /api/public/info) = 200 ]"
echo "        ...after $((SECONDS - T0)) s"
check "with the room saved before the crash" bash -c "[[ \$(body hope.$BASE_DOMAIN GET /api/rooms) == *'Saved before the crash'* ]]"
check "and on the other node, with a new epoch" bash -c "[ \"\$(\"$BIN\" cluster list 2>/dev/null | awk '\$1==\"hope\"{print \$2}')\" != $HOPE_NODE ]"

echo "The dead node comes back"
start_node "$HOPE_NODE" "$([ "$HOPE_NODE" = a ] && echo "$APORT" || echo "$BPORT")"
check "it checks in" wait_until 15 bash -c "\"$BIN\" cluster nodes 2>/dev/null | grep '^$HOPE_NODE ' | grep -q ' up '"
check "and doesn't serve hope's old copy" bash -c "[[ \$(body hope.$BASE_DOMAIN GET /api/rooms) == *'Saved before the crash'* ]]"

echo "A node freezes (a long pause, or a network split that heals)"
FROZEN=$(where grace | cut -d' ' -f1)
FROZEN_PORT=$([ "$FROZEN" = a ] && echo "$APORT" || echo "$BPORT")
eval "FROZEN_PID=\$NODE_$FROZEN"
kill -STOP "$FROZEN_PID"
check "grace fails over while $FROZEN is frozen" wait_until 40 bash -c "[ \"\$(\"$BIN\" cluster list 2>/dev/null | awk '\$1==\"grace\"{print \$2}')\" != $FROZEN ]"
kill -CONT "$FROZEN_PID"
# Straight to the node that was frozen, as a router with an old map would:
# it must not take changes for a church that isn't its own any more.
CODE=$(curl -s -o /dev/null -w '%{http_code}' -m 10 -H "Host: grace.$BASE_DOMAIN" -H 'Content-Type: application/json' \
  -b "$WORK/cookies-grace.$BASE_DOMAIN" -X POST -d '{"name":"Lost write"}' "http://127.0.0.1:$FROZEN_PORT/api/rooms")
check "the unfrozen node refuses grace at once (got $CODE)" [ "$CODE" != 200 ]
check "and the write didn't happen anywhere" bash -c "[[ \$(body grace.$BASE_DOMAIN GET /api/rooms) != *'Lost write'* ]]"

echo "The control service goes away"
GRACE_EPOCH=$(where grace | cut -d' ' -f2)
kill "$CONTROL"; wait "$CONTROL" 2>/dev/null
check "reads still work" bash -c "[ \$(status grace.$BASE_DOMAIN GET /api/rooms) = 200 ]"
sleep 11 # nodes' leases run out
check "changes are refused once leases run out" bash -c "[ \$(status grace.$BASE_DOMAIN POST /api/rooms '{\"name\":\"x\"}') = 503 ]"
check "reads still work" bash -c "[ \$(status grace.$BASE_DOMAIN GET /api/rooms) = 200 ]"
start_control
check "after it's back, changes work again" wait_until 15 bash -c "[ \$(status grace.$BASE_DOMAIN POST /api/rooms '{\"name\":\"Control is back\"}') = 200 ]"
check "and nothing failed over meanwhile" bash -c "[ \"\$(\"$BIN\" cluster list 2>/dev/null | awk '\$1==\"grace\"{print \$4}')\" = $GRACE_EPOCH ]"

echo
"$BIN" cluster nodes
if [ $FAILED = 0 ]; then echo "All checks passed"; else echo "Some checks FAILED (logs in $WORK; run with KEEP=1 to keep them)"; fi
exit $FAILED
