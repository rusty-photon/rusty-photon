#!/bin/bash
# The Alpaca reads of the record, as run against the service on loopback:
# reads before a connect, Connected=true, reads, ParkMatchesPowerUpPose,
# Connected=false. Output appended to alpaca-reads.txt.
B=http://127.0.0.1:11133/api/v1/telescope/0
for p in connected name driverversion interfaceversion atpark tracking slewing rightascension declination altitude azimuth sideofpier siderealtime sitelatitude sitelongitude utcdate canpark canunpark canslewasync cansync canpulseguide guideraterightascension guideratedeclination supportedactions; do printf '%s: ' $p; curl -s "$B/$p?ClientID=1&ClientTransactionID=1" | python3 -I -c 'import json,sys; d=json.load(sys.stdin); print(d.get("Value"), d.get("ErrorNumber"), d.get("ErrorMessage") or "")'; done 2>&1 | tee /tmp/claude-a5/alpaca-reads.txt
curl -s -X PUT "$B/connected" -d 'Connected=true&ClientID=1&ClientTransactionID=2'; echo; sleep 2
for p in connected atpark tracking slewing rightascension declination altitude azimuth sideofpier siderealtime sitelatitude sitelongitude siteelevation utcdate trackingrate guideraterightascension guideratedeclination; do printf '%s: ' $p; curl -s "$B/$p?ClientID=1&ClientTransactionID=3" | python3 -I -c 'import json,sys; d=json.load(sys.stdin); print(d.get("Value"), d.get("ErrorNumber"), d.get("ErrorMessage") or "")'; done 2>&1 | tee -a /tmp/claude-a5/alpaca-reads.txt
printf 'action ParkMatchesPowerUpPose: '; curl -s -X PUT "$B/action" -d 'Action=ParkMatchesPowerUpPose&Parameters=&ClientID=1&ClientTransactionID=4' | tee -a /tmp/claude-a5/alpaca-reads.txt; echo
curl -s -X PUT "$B/connected" -d 'Connected=false&ClientID=1&ClientTransactionID=5'; echo
