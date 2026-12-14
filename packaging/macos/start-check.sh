#!/bin/bash
# Starts the bundled app as Finder would (a bare PATH) with a store of its own, and leaves
# screenshots, logs and report.txt in the output folder. Meant for a CI runner: it clicks and types.
# Usage: packaging/macos/start-check.sh <AI Graph.app> <output folder>
set -uo pipefail

app=$1
mkdir -p "$2"
out=$(cd "$2" && pwd)
work=$(mktemp -d)
report="$out/report.txt"
failed=0

say() { echo "$*" | tee -a "$report"; }
check() { # <what> <command...>
  local what=$1
  shift
  if "$@"; then say "ok    $what"; else say "FAIL  $what"; failed=1; fi
}
shot() { screencapture -x "$out/$1.png" || say "no screenshot $1"; }
keys() { osascript -e "tell application \"System Events\" to $1" >> "$out/osascript.txt" 2>&1 || say "note  keys not sent: $1"; }
field() { plutil -extract "$2" raw -o - "$1/daemon.json" 2> /dev/null; }
api() { # <store> <method> <path> [body]
  [[ -f "$1/daemon.json" ]] || return 1
  curl -fsS --max-time 10 -X "$2" -H "Authorization: Bearer $(field "$1" token)" \
    -H 'Content-Type: application/json' ${4:+-d "$4"} "http://127.0.0.1:$(field "$1" port)$3"
}
app_pid() { pgrep -f "AI Graph.app/Contents/MacOS/ai-graph" | head -n 1; }

limit() { local seconds=$1; shift; perl -e 'alarm shift; exec @ARGV' "$seconds" "$@"; }

# "open" waits for as long as macOS shows a dialog about the app.
start() { # <app> <store> [folder to open]
  limit 30 open -n --env AI_GRAPH_STORE="$2" --env AI_GRAPH_PERF="$2/perf.log" \
    --stdout "$2/app.log" --stderr "$2/app.log" "$1" ${3:+--args "$3"}
}
stop() { # <store>
  pkill -f "AI Graph.app/Contents/MacOS/ai-graph"
  api "$1" POST /api/shutdown '{}' > /dev/null 2>&1
  sleep 3
}
collect() { # <store> <name>
  mkdir -p "$out/$2"
  cp "$1"/*.log "$out/$2/" 2> /dev/null
}

# As a download, with the quarantine mark a browser sets.
download() { # <quarantine flags>
  local mark=$1 store copy daemon
  store="$work/store-$mark"
  copy="$work/$mark"
  mkdir -p "$store" "$copy"
  ditto "$app" "$copy/AI Graph.app"
  xattr -w -r com.apple.quarantine "$mark;$(printf %x "$(date +%s)");Safari;$(uuidgen)" "$copy/AI Graph.app"
  say "--- quarantine $mark"
  start "$copy/AI Graph.app" "$store" >> "$report" 2>&1 &
  sleep 20
  shot "quarantine-$mark"
  say "app process: $(ps -o command= -p "$(app_pid)" 2> /dev/null || echo none)"
  if api "$store" GET /api/ping >> "$report" 2>&1; then say " backend answers"; else say "no backend"; fi
  for daemon in "$store"/daemon-bin/*; do
    [[ -e "$daemon" ]] || continue
    say "daemon copy: $(basename "$daemon"), marks: $(xattr -l "$daemon" 2>&1 | tr '\n' ' ')"
    say "daemon copy signature: $(codesign --verify --strict "$daemon" 2>&1 | tr '\n' ' ')"
  done
  collect "$store" "log-$mark"
  stop "$store"
  killall CoreServicesUIAgent 2> /dev/null
  wait
}

say "macOS $(sw_vers -productVersion) $(uname -m)"
system_profiler SPDisplaysDataType > "$out/displays.txt" 2>&1
spctl --status >> "$report" 2>&1
shot 0-desktop

# 1. Approved with "Open Anyway". First, so that macOS has not seen the same binary yet.
download 00c3

# 2. Without a mark, with an empty store.
store="$work/store"
mkdir -p "$store"
check "open starts the app" start "$app" "$store"
sleep 20
check "the app runs after 20 s" test -n "$(app_pid)"
check "the backend answers" api "$store" GET /api/ping
echo >> "$report"
check "frames were drawn" test -s "$store/perf.log"
shot 1-first-run

# 3. With a graph: agents with Korean names, then the terminal.
project="$work/프로젝트"
mkdir -p "$project"
body=$(cat <<JSON
{"workspace":"$project","name":"확인","project":{"graph":{"workspace":"$project","nodes":[
{"id":1,"name":"기획","description":"할 일을 나눠요","runtime":"ClaudeCli","x":80,"y":120},
{"id":2,"name":"개발 coder","description":"코드를 고쳐요","runtime":"CodexCli","x":420,"y":120}]}}}
JSON
)
check "a graph is created" api "$store" POST /api/store/create_graph "$body"
echo >> "$report"
stop "$store"
check "the app starts again" start "$app" "$store" "$project"
sleep 12
check "the app still runs" test -n "$(app_pid)"
shot 2-graph
keys 'set frontmost of (first process whose name contains "ai-graph" or name contains "AI Graph") to true'
# The runner's screen is smaller than the window, which then starts partly off the screen.
keys 'tell (first process whose name contains "ai-graph" or name contains "AI Graph") to set position of window 1 to {0, 30}'
keys 'tell (first process whose name contains "ai-graph" or name contains "AI Graph") to set size of window 1 to {1020, 660}'
sleep 2
keys 'keystroke "`" using command down'
sleep 4
keys 'keystroke "echo 0123456789 | cat; ls -la /; printf \"%s\\n\" $PATH"'
keys 'key code 36'
sleep 3
shot 3-terminal
collect "$store" log-plain
stop "$store"

# 4. Not approved: macOS must block it. Last, because its dialog can stay on the screen.
download 0083

limit 60 log show --last 10m --style compact --predicate 'process == "syspolicyd"' \
  2> /dev/null | tail -n 2000 > "$out/syspolicyd.txt"

rm -rf "$work"
exit $failed
