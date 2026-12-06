#!/bin/bash
# Phase B: is the TEC drawing current with nothing commanded? Log the hub's output
# current and the sensor for 60 s, then CoolerOn(false) (manual PWM 0) and log 180 s.
set -u
G=http://127.0.0.1:11132/api/v1/switch/0; C=http://127.0.0.1:11121/api/v1/camera/0
ts() { date -u +%H:%M:%S; }
gv() { curl -s "$G/getswitchvalue?Id=$1&ClientID=7&ClientTransactionID=1" | jq -r .Value; }
get() { curl -s -m 10 "$C/$1?ClientID=7&ClientTransactionID=1" | jq -r 'if .ErrorNumber==0 then .Value else "ERR\(.ErrorNumber)" end'; }
row() { echo "$(ts) $1 ccd=$(get ccdtemperature) pwr=$(get coolerpower) on=$(get cooleron) I=$(gv 18)A P=$(gv 19)W amb=$(gv 20)"; }
for i in $(seq 1 6); do row "untouched"; sleep 10; done
echo "$(ts) CoolerOn(false): $(curl -s -X PUT -d 'CoolerOn=false&ClientID=7&ClientTransactionID=1' $C/cooleron | jq -c '{E:.ErrorNumber,M:.ErrorMessage}')"
for i in $(seq 1 18); do row "after-off"; sleep 10; done
echo "$(ts) phase B done"
