#!/usr/bin/env bash
# Build, start and stop the Stemma server.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="$ROOT/target/release/stemma"
PID_FILE="$ROOT/target/stemma.pid"
LOG_FILE="$ROOT/target/stemma.log"

usage() {
  cat <<EOF
Usage: $(basename "$0") [-h] <command> [serve args...]

Commands:
  build      Build the release binary (cargo build --release)
  start      Start the server in the background (builds first if needed)
  stop       Stop the server
  restart    Stop, then start
  status     Show whether the server is running
  logs       Follow the server log

Client commands (run on the computer that owns the folders), passed straight to 'stemma':
  login logout whoami projects (alias: ls) link unlink links sync purge watch

Node commands (run on the computer that holds the data; use STEMMA_DATA_DIR), passed straight to 'stemma':
  project   archive | restore | delete | list | share | ... (e.g. project archive <name>)
  verify    check every object in the store
  gc        free unreachable files (dry run unless --delete; stop the server first)

Anything after 'start' / 'restart' is passed to 'stemma serve', e.g.
  $(basename "$0") start --bind 127.0.0.1:9000
  $(basename "$0") start --allow-remote --bind 0.0.0.0:8080

  $(basename "$0") login http://alexthemacmini.local:9000 --user <name>
  $(basename "$0") link <project> --dir <folder> --create
  $(basename "$0") sync

Erase files from a project's history on the server (permanent; dry run unless --yes):
  $(basename "$0") purge <project> "Samples/old" bounce.wav          # preview
  $(basename "$0") purge <project> "Samples/old" --yes               # do it
  $(basename "$0") sync <project> --hard [--yes]                     # hard push: also erase what this sync left out

Soft and hard syncing (--hard previews unless --yes is given):
  $(basename "$0") sync                         # soft push: deletions become a new version, history keeps the files
  $(basename "$0") sync --hard [--yes]          # hard push: ...and erase them from every version on the server
  $(basename "$0") sync --down                  # soft pull: bring newer work down onto a clean folder
  $(basename "$0") sync --down --hard [--yes]   # hard pull: make the folder match the server exactly (extras go to .stemma-trash/)

Hide a project but keep its history (reversible), or delete it for good:
  $(basename "$0") project archive <name>
  $(basename "$0") project restore <name>
  $(basename "$0") project delete <name> [--yes]

Environment:
  STEMMA_DATA_DIR   Data directory (or set data_dir in ~/.config/stemma/config.toml)
  Caffeinate is used on macOS to keep the machine awake while serving.

Files:
  PID: $PID_FILE
  Log: $LOG_FILE
EOF
}

is_running() {
  [[ -f "$PID_FILE" ]] && kill -0 "$(cat "$PID_FILE")" 2>/dev/null
}

do_build() {
  (cd "$ROOT" && cargo build --release)
}

do_start() {
  if is_running; then
    echo "Already running (pid $(cat "$PID_FILE"))."
    return 0
  fi
  [[ -x "$BIN" ]] || do_build
  mkdir -p "$ROOT/target"
  local cmd=("$BIN" serve "$@")
  if [[ "$(uname)" == "Darwin" ]] && command -v caffeinate >/dev/null; then
    cmd=(caffeinate -s "${cmd[@]}")
  fi
  nohup "${cmd[@]}" >>"$LOG_FILE" 2>&1 &
  echo $! >"$PID_FILE"
  sleep 1
  if is_running; then
    echo "Started (pid $(cat "$PID_FILE")). Log: $LOG_FILE"
  else
    rm -f "$PID_FILE"
    echo "Failed to start. Last log lines:" >&2
    tail -n 15 "$LOG_FILE" >&2
    exit 1
  fi
}

do_stop() {
  if ! is_running; then
    rm -f "$PID_FILE"
    echo "Not running."
    return 0
  fi
  local pid
  pid="$(cat "$PID_FILE")"
  kill "$pid"
  for _ in $(seq 1 20); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.5
  done
  if kill -0 "$pid" 2>/dev/null; then
    echo "Still running after 10s; not forcing it (a kill -9 could interrupt a write). pid $pid" >&2
    exit 1
  fi
  rm -f "$PID_FILE"
  echo "Stopped."
}

do_status() {
  if is_running; then
    echo "Running (pid $(cat "$PID_FILE"))."
  else
    echo "Not running."
    return 1
  fi
}

case "${1:-}" in
  -h|--help|help|"") usage ;;
  build)   do_build ;;
  start)   shift; do_start "$@" ;;
  stop)    do_stop ;;
  restart) shift; do_stop; do_start "$@" ;;
  status)  do_status ;;
  logs)    tail -n 50 -f "$LOG_FILE" ;;
  login|logout|whoami|projects|link|unlink|links|sync|purge|watch|project|verify|gc)
    [[ -x "$BIN" ]] || do_build
    exec "$BIN" "$@" ;;
  ls)
    [[ -x "$BIN" ]] || do_build
    shift; exec "$BIN" projects "$@" ;;
  *) echo "Unknown command: $1" >&2; echo >&2; usage >&2; exit 2 ;;
esac
