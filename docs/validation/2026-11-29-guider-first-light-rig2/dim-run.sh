#!/bin/bash
# dim-run.sh LABEL: guide at gain 90 on a fresh selection, dim to gain 0 for 65 s, restore 90.
label=$1
r() { ssh rig2 "powershell -NoProfile -ExecutionPolicy Bypass -File C:\\Users\\<user>\\Downloads\\$1" 2>&1 | tr -d '\r'; }
ts() { date -u +%H:%M:%S; }
echo "[$label] $(ts) gain 90: $(r 'guidecam-gain.ps1 -Set 90' | head -1)"
sleep 6
echo "[$label] $(ts) guiding/start ..."
r 'guider.ps1 -Method POST -Path /api/v1/guiding/start -MaxTime 300' | tail -c 400; echo
echo "[$label] $(ts) settled; guiding 60 s"
sleep 60
echo "[$label] $(ts) DIM gain 0: $(r 'guidecam-gain.ps1 -Set 0' | head -1)"
sleep 65
echo "[$label] $(ts) RESTORE gain 90: $(r 'guidecam-gain.ps1 -Set 90' | head -1)"
sleep 60
echo "[$label] $(ts) end"
r 'guider.ps1 -Path /api/v1/guiding/stats' | tail -c 700; echo
