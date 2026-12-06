#!/bin/bash
# Phase C: positive control — what the TEC looks like when it runs. Target 0 °C for
# 40 s, then CoolerOn(false) for 40 s. Then DC3's own share of the current.
set -u
G=http://127.0.0.1:11132/api/v1/switch/0; C=http://127.0.0.1:11121/api/v1/camera/0
ts() { date -u +%H:%M:%S; }
gv() { curl -s "$G/getswitchvalue?Id=$1&ClientID=7&ClientTransactionID=1" | jq -r .Value; }
get() { curl -s -m 10 "$C/$1?ClientID=7&ClientTransactionID=1" | jq -r 'if .ErrorNumber==0 then .Value else "ERR\(.ErrorNumber)" end'; }
put() { curl -s -X PUT -d "$2&ClientID=7&ClientTransactionID=1" $C/$1 | jq -c '{E:.ErrorNumber,M:.ErrorMessage}'; }
row() { echo "$(ts) $1 ccd=$(get ccdtemperature) pwr=$(get coolerpower) on=$(get cooleron) I=$(gv 18)A amb=$(gv 20)"; }
echo "$(ts) SetCCDTemperature(0): $(put setccdtemperature SetCCDTemperature=0) CoolerOn(true): $(put cooleron CoolerOn=true)"
for i in $(seq 1 5); do sleep 8; row "driven"; done
echo "$(ts) CoolerOn(false): $(put cooleron CoolerOn=false)"
for i in $(seq 1 5); do sleep 8; row "off"; done
echo "$(ts) phase C done"
