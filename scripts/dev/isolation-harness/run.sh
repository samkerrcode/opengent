#!/bin/zsh
# Canvas isolation harness (#117), macOS. One automated run; see README.md.
#
# usage: scripts/dev/isolation-harness/run.sh <name> [release|dev|<path to app binary>]
#   env: OPENGENT_HARNESS_MODE=full|status|resilience   (default full)
#        OPENGENT_HARNESS_MISSING=<selector or class>     pretend an SPI is missing (item 8)
#        OPENGENT_HARNESS_MAC_PROXY=deadend|listener      macOS 14+ proxyConfigurations experiment
# Exit code 2: the preflight failed (listener or canary not live) and no case ran.
# Start the listener first:
#   python3 -I scripts/dev/isolation-harness/listener.py harness-runs/listener.jsonl --port 80
set -u
ROOT=${0:A:h:h:h:h}
OUT=$ROOT/harness-runs
name=$1 target=${2:-release}
mkdir -p $OUT
# A fresh scratch data root per run: the run creates chats, and nothing touches ~/.opengent.
rm -rf $OUT/data-$name
export OPENGENT_DATA_DIR=$OUT/data-$name OPENGENT_HARNESS_AUTORUN=1 OPENGENT_HARNESS_EXIT=1 \
  OPENGENT_HARNESS_REPORT=$OUT/$name.json OPENGENT_HARNESS_LISTENER_LOG=$OUT/listener.jsonl
rm -f $OPENGENT_HARNESS_REPORT
cd $ROOT
case $target in
  dev) cmd=(env VITE_ISOLATION_HARNESS=1 npm run tauri:dev -- --features isolation-harness) ;;
  release) cmd=(./target/release/bundle/macos/*.app/Contents/MacOS/*(N[1]) ./target/release/opengent-desktop(N)); cmd=($cmd[1]) ;;
  *) cmd=($target) ;;
esac
# 20 minutes at most (no coreutils `timeout` on a stock Mac). The watchdog's own output goes
# nowhere and its sleep is killed with it, so nothing holds this script's stdout open.
$cmd > $OUT/$name.out 2>&1 &
app=$!
( sleep 1200; kill $app 2>/dev/null && touch $OUT/$name.timeout ) >/dev/null 2>&1 &
watchdog=$!
rm -f $OUT/$name.timeout
wait $app; code=$?
pkill -P $watchdog 2>/dev/null; kill $watchdog 2>/dev/null
[[ -e $OUT/$name.timeout ]] && echo "TIMEOUT after 20 minutes"
echo "exit=$code report=$(test -f $OPENGENT_HARNESS_REPORT && echo yes || echo NO)"
(( code == 2 )) && echo "PREFLIGHT FAILED: the listener or the canary wasn't live, so no case ran (see the summary)"
echo "summary: python3 -I scripts/dev/isolation-harness/summarize.py $OPENGENT_HARNESS_REPORT"
