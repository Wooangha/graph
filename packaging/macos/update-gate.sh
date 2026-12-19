#!/bin/bash
# The Mac gate for the in-app update (docs/app-update-spec.md 4.3 and 8.18; steps for people in
# docs/app-update-mac-gate.md). Needs only what macOS has: no Xcode, no Rust.
#
# It builds a tiny ad-hoc signed test app, /Applications/WoviGateTest.app, and opens it. The app
# then does what Wovi's update will do to itself:
#   1. copies a prepared new copy to /Applications/.WoviGateTest.app.new-2
#   2. renames its own running bundle to /Applications/.WoviGateTest.app.old-1
#   3. renames the new copy into /Applications/WoviGateTest.app
#   4. (2 or 3 failed) puts everything back
#   5. starts the new copy with `/usr/bin/open -n` and waits 20 s for it to say it started
# and writes each step's result to a log. This script prints that log as a block to paste back.
#
#   bash update-gate.sh run         the test (again after allowing App Management: same command)
#   bash update-gate.sh transloc    optional: is an app opened from Downloads translocated?
#   bash update-gate.sh clean       removes everything this script made, and nothing else
#
# The two copies are built and signed once, kept in ~/Library/Caches/WoviGateTest/kit, and copied
# as they are on every run: signing again would give the app another identity (cdhash), and the
# App Management permission granted to the first one would not count for it. `clean` removes the
# kit too; the next `run` builds a new one (and its permission must be granted again).
#
# Only these are ever created or removed:
#   /Applications/WoviGateTest.app, /Applications/.WoviGateTest.app.new-2,
#   /Applications/.WoviGateTest.app.old-1, ~/Library/Caches/WoviGateTest,
#   ~/Downloads/WoviGateTest-transloc

set -u

NAME="WoviGateTest"
APPS="/Applications"
APP="$APPS/$NAME.app"
NEW="$APPS/.$NAME.app.new-2"
OLD="$APPS/.$NAME.app.old-1"
WORK="$HOME/Library/Caches/$NAME"
TRANSLOC="$HOME/Downloads/$NAME-transloc"
LOG="$WORK/gate.log"
KIT="$WORK/kit"

say() { printf '%s\n' "$*"; }
die() { say "오류: $*" >&2; exit 1; }

[ "$(uname -s)" = "Darwin" ] || die "macOS에서만 돌아요."
[ -n "${HOME:-}" ] && [ -d "$HOME" ] || die "HOME을 알 수 없어요."
for tool in /usr/bin/osacompile /usr/bin/codesign /usr/bin/ditto /usr/bin/open /usr/bin/xattr; do
  [ -x "$tool" ] || die "$tool 이 없어요."
done

# The script inside the test app. $1: the app's own path. version.txt says which copy it is.
write_inner_script() {
  cat > "$1" <<'INNER'
#!/bin/bash
set -u
SELF="${1%/}"
NAME="WoviGateTest"
APPS="/Applications"
WORK="$HOME/Library/Caches/$NAME"
LOG="$WORK/gate.log"
NEW="$APPS/.$NAME.app.new-2"
OLD="$APPS/.$NAME.app.old-1"
VERSION="$(cat "$SELF/Contents/Resources/version.txt" 2>/dev/null)"
RUN="$(cat "$WORK/run-number" 2>/dev/null)"

log() { printf '%s\n' "$*" >> "$LOG"; }
# Runs a step and logs its exit code and output on one line.
step() {
  local name="$1"; shift
  local out rc
  out="$("$@" 2>&1)"; rc=$?
  out="$(printf '%s' "$out" | tr '\n' ' ')"
  log "  $name: rc=$rc $out"
  return $rc
}

case "$VERSION" in
  2)
    log "  new-copy-started: yes, path=$SELF"
    : > "$WORK/run-$RUN.new-started"
    exit 0
    ;;
  T)
    log "transloc: path=$SELF"
    case "$SELF" in
      */AppTranslocation/*) log "transloc: translocated=yes" ;;
      *) log "transloc: translocated=no" ;;
    esac
    : > "$WORK/transloc.done"
    exit 0
    ;;
esac

log "  running-from: $SELF"
ok=1
step "1-copy-new"   /usr/bin/ditto "$WORK/kit/new/$NAME.app" "$NEW" || ok=0
if [ "$ok" = 1 ]; then
  step "2-rename-self-to-old" /bin/mv "$SELF" "$OLD" || ok=0
  if [ "$ok" = 1 ]; then
    if ! step "3-rename-new-into-place" /bin/mv "$NEW" "$SELF"; then
      ok=0
      step "4-rollback-old-back" /bin/mv "$OLD" "$SELF"
    fi
  fi
fi
if [ "$ok" = 1 ]; then
  log "  swap: done"
  step "5-open-n" /usr/bin/open -n "$SELF" --args --after-update 1
  started=no
  for _ in $(seq 1 100); do
    if [ -e "$WORK/run-$RUN.new-started" ]; then started=yes; break; fi
    sleep 0.2
  done
  log "  new-copy-seen-within-20s: $started"
else
  [ -e "$NEW" ] && step "4-remove-new" /bin/rm -rf "$NEW"
  log "  swap: failed (the app is as before)"
fi
: > "$WORK/run-$RUN.done"
INNER
}

# Builds one copy of the test app into $1 (a folder), marked with version $2.
build_app() {
  local dest="$1" version="$2"
  local app="$dest/$NAME.app"
  rm -rf "$app"
  mkdir -p "$dest" || return 1
  /usr/bin/osacompile -o "$app" \
    -e 'on run' \
    -e '  set selfPath to POSIX path of (path to me)' \
    -e '  set inner to selfPath & "Contents/Resources/gate-run.sh"' \
    -e '  try' \
    -e '    do shell script "/bin/bash " & quoted form of inner & " " & quoted form of selfPath' \
    -e '  end try' \
    -e 'end run' || return 1
  write_inner_script "$app/Contents/Resources/gate-run.sh"
  printf '%s\n' "$version" > "$app/Contents/Resources/version.txt"
  # Ad-hoc, like Wovi.app (bundle.sh).
  /usr/bin/codesign --force --sign - "$app" >/dev/null 2>&1 || return 1
  /usr/bin/codesign --verify --strict "$app" || return 1
}

remove_ours() {
  local p
  for p in "$APP" "$NEW" "$OLD"; do
    if [ -e "$p" ]; then
      if ! rm -rf "$p" 2>/dev/null; then
        say "지우지 못했어요: $p"
        say "  Finder에서 응용 프로그램 폴더를 열고 휴지통으로 옮겨 주세요(숨은 파일은 Cmd+Shift+. 로 보여요)."
      fi
    fi
  done
}

print_block() {
  say ""
  say "===== Wovi 업데이트 관문 결과 (여기부터 복사) ====="
  say "macOS: $(sw_vers -productVersion 2>/dev/null) ($(sw_vers -buildVersion 2>/dev/null)), $(uname -m)"
  if [ -f "$LOG" ]; then cat "$LOG"; else say "(기록 없음)"; fi
  say "now in /Applications: $(cd "$APPS" && ls -d "$NAME.app" ".$NAME.app".* 2>/dev/null | tr '\n' ' ')"
  say "===== 여기까지 ====="
}

# The kit: both copies, built and signed the first time only. A copy that no longer verifies is
# built again (said in the log, since its permission is then a new one).
ensure_kit() {
  if /usr/bin/codesign --verify --strict "$KIT/v1/$NAME.app" >/dev/null 2>&1 \
    && /usr/bin/codesign --verify --strict "$KIT/new/$NAME.app" >/dev/null 2>&1; then
    say "만들어 둔 시험 앱을 다시 써요."
    printf '  kit: reused\n' >> "$LOG"
    return 0
  fi
  local again=""
  [ -e "$KIT" ] && again=yes
  rm -rf "$KIT"
  say "시험 앱을 만드는 중이에요(처음 한 번만)…"
  build_app "$KIT/new" 2 || die "새 복사본을 만들지 못했어요."
  build_app "$KIT/v1" 1 || die "시험 앱을 만들지 못했어요."
  if [ -n "$again" ]; then
    printf '  kit: rebuilt (the old one did not verify; App Management must be allowed again)\n' >> "$LOG"
  else
    printf '  kit: built\n' >> "$LOG"
  fi
}

cmd_run() {
  mkdir -p "$WORK" || die "$WORK 를 만들지 못했어요."
  local run
  run=$(( $(cat "$WORK/run-number" 2>/dev/null || echo 0) + 1 ))
  printf '%s\n' "$run" > "$WORK/run-number"
  # A fresh start each run: only the test app's own names.
  remove_ours
  local p
  for p in "$APP" "$NEW" "$OLD"; do
    [ -e "$p" ] && die "$p 가 남아 있어요. 지운 뒤 다시 돌려 주세요."
  done
  printf 'run %s (%s)\n' "$run" "$(date '+%Y-%m-%d %H:%M:%S')" >> "$LOG"
  ensure_kit
  # `ditto` copies the signed bundle as it is: the same identity every run.
  if ! /usr/bin/ditto "$KIT/v1/$NAME.app" "$APP"; then
    die "$APP 에 넣지 못했어요."
  fi
  printf '  cdhash: %s\n' "$(/usr/bin/codesign -dvvv "$APP" 2>&1 | sed -n 's/^CDHash=//p')" >> "$LOG"
  say "$APP 를 열어요. 화면에 무엇이 뜨는지 봐 두세요(허락 창, 알림, '그래도 열기')."
  /usr/bin/open "$APP" || die "열지 못했어요."
  local i
  for i in $(seq 1 225); do
    [ -e "$WORK/run-$run.done" ] && break
    sleep 0.2
    [ "$i" = 225 ] && printf '  (45초 안에 끝나지 않았어요: 허락 창이 떠 있으면 답한 뒤 이 명령을 다시 돌려 주세요)\n' >> "$LOG"
  done
  print_block
}

cmd_transloc() {
  mkdir -p "$WORK" || die "$WORK 를 만들지 못했어요."
  rm -rf "$TRANSLOC"
  build_app "$TRANSLOC" T || die "시험 앱을 만들지 못했어요."
  # As a browser marks a download, so macOS runs it from a read-only copy.
  /usr/bin/xattr -w com.apple.quarantine "0081;$(printf '%x' "$(date +%s)");Safari;" "$TRANSLOC/$NAME.app"
  rm -f "$WORK/transloc.done"
  say "다운로드 폴더의 시험 앱을 열어요. macOS가 막으면(열 수 없음) 그대로 두고 결과 칸에 '막힘'이라고 적어 주세요."
  /usr/bin/open "$TRANSLOC/$NAME.app"
  local i
  for i in $(seq 1 100); do
    [ -e "$WORK/transloc.done" ] && break
    sleep 0.2
    [ "$i" = 100 ] && printf 'transloc: no answer in 20 s (blocked?)\n' >> "$LOG"
  done
  print_block
}

cmd_clean() {
  remove_ours
  rm -rf "$WORK" "$TRANSLOC"
  say "정리했어요. 남은 것: $(cd "$APPS" && ls -d "$NAME.app" ".$NAME.app".* 2>/dev/null | tr '\n' ' ')"
}

case "${1:-}" in
  run) cmd_run ;;
  transloc) cmd_transloc ;;
  clean) cmd_clean ;;
  *)
    say "쓰는 법: bash update-gate.sh run | transloc | clean"
    exit 2
    ;;
esac
