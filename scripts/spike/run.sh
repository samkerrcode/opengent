#!/bin/zsh
# Spike #54 runner (macOS). Throwaway.
# usage: scripts/spike/run.sh <name> <guard: log|enforce> <rtc: default|off> <dev|release> [extra tauri dev args...]
#   env SPIKE_STORE=custom   build `main` in code with allowsServerPreconnect=NO (needs a build
#                            with --config '{"app":{"windows":[]}}', dev or release)
# Start the listener first: python3 -I scripts/spike/listener.py spike-runs/listener.jsonl
set -u
ROOT=${0:A:h:h:h}
OUT=$ROOT/spike-runs
mkdir -p $OUT/data
name=$1 guard=$2 rtc=$3 mode=$4; shift 4
export OPENGENT_DATA_DIR=$OUT/data SPIKE_AUTORUN=1 SPIKE_EXIT=1 SPIKE_NAV_GUARD=$guard SPIKE_RTC=$rtc \
  SPIKE_REPORT=$OUT/$name.json SPIKE_LISTENER_LOG=$OUT/listener.jsonl
cd $ROOT
if [[ $mode == dev ]]; then
  timeout 900 npm run tauri:dev -- "$@" > $OUT/$name.out 2>&1
else
  timeout 900 ./target/release/opengent-desktop > $OUT/$name.out 2>&1
fi
echo "exit=$? report=$(test -f $OUT/$name.json && echo yes || echo NO)"
echo "summary: python3 -I scripts/spike/summarize.py $OUT/$name.json"
