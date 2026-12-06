#!/bin/bash
# Phase A: cold power-up, camera left unopened for WAIT s, then connect and read the
# sensor with no cooler command. Every switch and camera call goes through Alpaca.
set -u
D=/tmp/claude-1981/devbox; WT=<worktree>
G=http://127.0.0.1:11132/api/v1/switch/0; C=http://127.0.0.1:11121/api/v1/camera/0
OFF_S=${OFF_S:-180}; WAIT=${WAIT:-240}; POLL_S=${POLL_S:-300}
ts() { date -u +%H:%M:%S.%3N; }
sw() { curl -s -X PUT -d "Id=$1&State=$2&ClientID=7&ClientTransactionID=1" $G/setswitch | jq -c '{E:.ErrorNumber,M:.ErrorMessage}'; }
amb() { curl -s "$G/getswitchvalue?Id=20&ClientID=7&ClientTransactionID=1" | jq -r .Value; }
get() { curl -s -m 10 "$C/$1?ClientID=7&ClientTransactionID=1" | jq -r 'if .ErrorNumber==0 then .Value else "ERR\(.ErrorNumber)" end'; }
echo "$(ts) amb=$(amb) cut USB A (DC3 already off): $(sw 5 false)"
sleep "$OFF_S"
echo "$(ts) amb=$(amb) DC3 on: $(sw 2 true)"; sleep 2
echo "$(ts) amb=$(amb) USB A on (T0): $(sw 5 true)"
for i in $(seq 1 $((WAIT/30))); do sleep 30; echo "$(ts) amb=$(amb) waiting unopened; qhy on bus: $(lsusb | grep -c '1618:c179')"; done
cd "$WT" && nohup cargo run -q -p qhy-camera -- --config $D/qhy-camera.json > $D/qhy.log 2>&1 &
echo $! > $D/qhy.pid
for i in $(seq 1 60); do curl -s -m 2 "$C/connected?ClientID=7&ClientTransactionID=1" >/dev/null && break; sleep 1; done
echo "$(ts) qhy-camera serving; connecting camera 0"
echo "$(ts) connect: $(curl -s -m 60 -X PUT -d 'Connected=true&ClientID=7&ClientTransactionID=1' $C/connected | jq -c '{E:.ErrorNumber,M:.ErrorMessage}') (T1)"
end=$((SECONDS+POLL_S)); n=0
while [ $SECONDS -lt $end ]; do
  a=""; [ $((n % 5)) -eq 0 ] && a=" amb=$(amb)"
  echo "$(ts) ccd=$(get ccdtemperature) pwr=$(get coolerpower) on=$(get cooleron)$a"
  n=$((n+1)); sleep 2
done
echo "$(ts) phase A done"
