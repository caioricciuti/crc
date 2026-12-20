# Sourced by scripts/selftest.sh, which sets up $T, $BIN, $fail and the
# expect helpers; run it alone with scripts/selftest.sh flows.

# ---- Flows: the list of runs ------------------------------------------------
# The runs are written by scripts/flows-fixture.py; a python process holding a
# lock stands in for a runner. Nothing here starts a flow.
FL="$T/flowdesk"
mkdir -p "$FL" "$T/home/flows"
printf 'beds and seeds\n' > "$FL/notes.txt"
testgit "$FL" init -q -b main
testgit "$FL" add notes.txt
testgit "$FL" commit -qm 'the desk begins'
flows_seed() { python3 scripts/flows-fixture.py "$@"; }
# flows_play <script name> <file or folder to open> [VAR=value]...
flows_play() {
    local which=$1 open=$2
    shift 2
    env HOME="$T/home/flows" CRC_TERMINAL_SHELL=/bin/sh CRC_SELFTEST="$T/$which.script" "$@" \
        "$BIN" "$open" 2> "$T/$which.err"
}
# expect_flows <file> <text its flows line must contain>
expect_flows() {
    grep -m1 '^flows: ' "$1" 2>/dev/null | grep -qF -- "$2" \
        || failed "$(basename "$1"): flows lacks [$2]: $(grep -m1 '^flows: ' "$1" 2>/dev/null)"
}
flows_reads() { sed -n 's/^flows: .* reads=\([0-9]*\) .*/\1/p' "$1" 2>/dev/null; }

# Every group, the choice by click and by key, the menu, and the document
# behind it out of reach. One run has a runner and one had.
FD="$T/flows-mixed"
flows_seed "$FD" mixed
python3 scripts/flows-fixture.py "$FD" hold run-live &
flows_runner=$!
while [ ! -e "$FD/runs/run-live/runner.lock.held" ]; do sleep 0.05; done
cat > "$T/flows-list.script" <<SCRIPT
resize 1200 800
wait 500
click @toolbar.flows
wait 500
dump $T/flows-list.out
frame $T/flows-list.bmp
click @flows.run.1
wait 100
dump $T/flows-click.out
key 125
key 125
wait 100
dump $T/flows-down.out
key 126
wait 100
dump $T/flows-up.out
text typed behind the list
key 36
key 51
action paste:
menuat @flows.run.0 0.5 0.5
wait 100
dump $T/flows-menu.out
action flowCopyId:
wait 100
dump $T/flows-copied.out
frame $T/flows-run.bmp
resize 640 480
wait 200
dump $T/flows-narrow.out
frame $T/flows-narrow.bmp
resize 560 480
wait 200
frame $T/flows-narrowest.bmp
action showFlows:
resize 1200 800
wait 200
click @toolbar.editor
wait 300
dump $T/flows-back.out
quit
SCRIPT
flows_play flows-list "$FL/notes.txt" CRC_FLOWS_DIR="$FD"
[ -z "${SELFTEST_FRAMES:-}" ] || cp -f "$T"/flows-*.bmp "$SELFTEST_FRAMES/"
flows_long="Move the watering plan off the kitchen table and into the planner, with the beds, the rain of the last week and who is away taken into account"
flows_apples="Colher as maçãs maduras 🍎 e avisar a vizinhança"
flows_ended="nightly-tidy=succeeded@garden | Label the pots=failed@greenhouse-with-quite-a-long-name | Paint the shed=cancelled@garden"
expect "$T/flows-list.out" flows_rows "$flows_long=waiting@garden | $flows_apples=cut off@orchard | 果樹園の地図を描き直す=paused@orchard | Sort the seed packets by month=running@garden | $flows_ended"
expect_flows "$T/flows-list.out" "on list=rows page=none"
expect "$T/flows-click.out" flows_rows "$flows_long=waiting@garden | *$flows_apples=cut off@orchard | 果樹園の地図を描き直す=paused@orchard | Sort the seed packets by month=running@garden | $flows_ended"
expect_flows "$T/flows-click.out" "page=run"
grep -qF '| *Sort the seed packets by month=running' "$T/flows-down.out" || failed "flows: two downs did not go two runs down"
grep -qF '| *果樹園の地図を描き直す=paused' "$T/flows-up.out" || failed "flows: up did not go one run up"
expect "$T/flows-menu.out" message "menu: Copy Run ID"
grep -qF "flows_rows: *$flows_long" "$T/flows-menu.out" || failed "flows: the menu did not choose its run"
expect "$T/flows-copied.out" message "Run ID copied"
expect_flows "$T/flows-narrow.out" "page=run"
expect "$T/flows-back.out" dirty false
expect_line "$T/flows-back.out" 1 "beds and seeds"
expect_flows "$T/flows-back.out" "off "
# Still looked at with Flows out of sight: what starts to wait is counted.
expect_flows "$T/flows-back.out" "watching=true"

# Looked at by itself: a run begun elsewhere shows, and the runs are looked
# at on a timer only while one is under way. Its runner ends, and it is cut
# off; from then on nothing is read until something is written.
cat > "$T/flows-live.script" <<SCRIPT
wait 500
click @toolbar.flows
idle 3500
dump $T/flows-live.out
write $T/flows-go-runner x
idle 3500
dump $T/flows-cut.out
idle 4000
dump $T/flows-still.out
write $T/flows-go-add x
idle 2500
dump $T/flows-added.out
front off
front on
idle 500
dump $T/flows-front.out
click @toolbar.editor
idle 300
write $T/flows-go-more x
idle 2000
dump $T/flows-away.out
quit
SCRIPT
(
    while [ ! -e "$T/flows-go-runner" ]; do sleep 0.1; done
    kill "$flows_runner"
    while [ ! -e "$T/flows-go-add" ]; do sleep 0.1; done
    flows_seed "$FD" add run-new waiting 'Order new labels'
    while [ ! -e "$T/flows-go-more" ]; do sleep 0.1; done
    flows_seed "$FD" add run-more waiting 'Order twine'
) &
flows_hand=$!
flows_play flows-live "$FL/notes.txt" CRC_FLOWS_DIR="$FD"
kill "$flows_hand" "$flows_runner" 2>/dev/null || true
wait "$flows_hand" "$flows_runner" 2>/dev/null || true
expect_flows "$T/flows-live.out" "ticking=true watching=true"
[ "$(flows_reads "$T/flows-live.out")" -ge 3 ] 2>/dev/null \
    || failed "flows: a run under way was not looked at again: $(flows_reads "$T/flows-live.out") reads"
grep -qF 'Sort the seed packets by month=cut off' "$T/flows-cut.out" || failed "flows: a run whose runner ended is not cut off"
expect_flows "$T/flows-cut.out" "ticking=false"
[ "$(flows_reads "$T/flows-cut.out")" = "$(flows_reads "$T/flows-still.out")" ] \
    || failed "flows: read with nothing under way: $(flows_reads "$T/flows-cut.out") then $(flows_reads "$T/flows-still.out")"
grep -q '^flows_rows: Order new labels=waiting@garden' "$T/flows-added.out" || failed "flows: a run begun elsewhere did not show by itself"
[ "$(flows_reads "$T/flows-front.out")" -gt "$(flows_reads "$T/flows-added.out")" ] \
    || failed "flows: not read on coming to the front"
[ "$(flows_reads "$T/flows-away.out")" -gt "$(flows_reads "$T/flows-front.out")" ] \
    || failed "flows: not read while the editor shows"
grep -q '^flows_rows: Order twine=waiting@garden' "$T/flows-away.out" || failed "flows: a run that began to wait in the editor was not read"
grep -q '^menubar: 3 ' "$T/flows-away.out" || failed "flows: the runs waiting are not counted: $(grep -m1 '^menubar: ' "$T/flows-away.out")"

# No runs: nothing is made by looking, and the first one ever shows by
# itself, its folder too.
FE="$T/flows-none/flows"
mkdir -p "$T/flows-none"
cat > "$T/flows-empty.script" <<SCRIPT
wait 500
click @toolbar.flows
idle 500
dump $T/flows-empty.out
frame $T/flows-empty.bmp
click @flows.guide
wait 100
dump $T/flows-guide.out
click @flows.try-review
wait 100
dump $T/flows-example.out
write $T/flows-go-first x
idle 3000
dump $T/flows-first.out
quit
SCRIPT
(
    while [ ! -e "$T/flows-go-first" ]; do sleep 0.1; done
    [ ! -e "$FE" ] || echo made > "$T/flows-made"
    flows_seed "$FE" add run-first waiting 'Dig the first bed'
) &
flows_hand=$!
flows_play flows-empty "$FL/notes.txt" CRC_FLOWS_DIR="$FE"
kill "$flows_hand" 2>/dev/null || true
wait "$flows_hand" 2>/dev/null || true
expect_flows "$T/flows-empty.out" "on list=empty page=empty"
# The page has a new flow; a test instance runs none of the person's agents,
# so it finds none. The guide opens nothing in a test.
grep -qF 'flows_new: kind=change task="" check="" repo=flowdesk:ok agents=claude:missing,codex:missing builder=- reviewer=- focus=-' "$T/flows-empty.out" \
    || failed "flows: the new flow at rest: $(grep -m1 '^flows_new: ' "$T/flows-empty.out")"
expect_flows "$T/flows-guide.out" "on list=empty page=empty"
grep -qF 'flows_new: kind=review task="Review the most recent changes' "$T/flows-example.out" \
    && grep -qF ' starting=false ' "$T/flows-example.out" \
    || failed "flows: Try a review should fill the task without starting a run"
[ ! -e "$T/flows-made" ] || failed "flows: looking made the folder"
expect "$T/flows-first.out" flows_rows "Dig the first bed=waiting@garden"

# A new flow begun from the page: the agents found on PATH (stand-ins that
# answer as Claude and Codex signed in, and do the work through
# scripts/fake-agent.py), Return in a field with no keys starting nothing, a
# review with no check, the yes to working in the repository asked first and
# a no keeping the task, then a yes: the run begins, is chosen, and waits at
# its commit. Its own settings, flows and worktrees; nothing signs.
C="$T/compose"
mkdir -p "$C/repo" "$C/config" "$C/bin"
printf 'one\n' > "$C/repo/file"
testgit "$C/repo" init -q -b main
testgit "$C/repo" config user.name Tester
testgit "$C/repo" config user.email t@example.com
testgit "$C/repo" config commit.gpgsign false
testgit "$C/repo" config core.excludesFile /dev/null
testgit "$C/repo" add file
testgit "$C/repo" commit -qm 'one'
# A copy beside them: a step's sandbox does not let it read the checkout.
command cp -f scripts/fake-agent.py "$C/bin/fake-agent.py"
compose_fake="$C/bin/fake-agent.py"
cat > "$C/bin/claude" <<STUB
#!/bin/sh
case "\$1 \$2" in
    "--version ") echo "2.1.3 (Claude Code)" ;;
    "auth status") echo '{"loggedIn": true, "email": "sample@example.com"}' ;;
    *) exec python3 "$compose_fake" "\$@" ;;
esac
STUB
cat > "$C/bin/codex" <<STUB
#!/bin/sh
case "\$1 \$2" in
    "--version ") echo "codex-cli 0.60.0" ;;
    "login status") echo "Logged in using ChatGPT" ;;
    *) exec python3 "$compose_fake" "\$@" ;;
esac
STUB
chmod +x "$C/bin/claude" "$C/bin/codex"
case "$BIN" in
    /*) compose_bin=$BIN ;;
    *) compose_bin="$PWD/$BIN" ;;
esac
compose_env() {
    env HOME="$T/home/flows" PATH="$C/bin:$PATH" CRC_FLOW_DETECT=1 CRC_FLOWS_DIR="$C/flows" \
        CRC_WORKTREES="$C/worktrees" XDG_CONFIG_HOME="$C/config" CRC_TERMINAL_SHELL=/bin/sh "$@"
}
cat > "$T/flows-compose.script" <<SCRIPT
resize 1400 900
wait 500
click @toolbar.flows
wait 1500
dump $T/flows-compose-ready.out
frame $T/flows-compose-ready.bmp
key 36
wait 100
dump $T/flows-compose-return.out
click @flows.task
text FAKE change
click @flows.kind.review
wait 100
dump $T/flows-compose-review.out
click @flows.kind.change
key 48
text true
key 48
wait 100
dump $T/flows-compose-typed.out
key 36
wait 1000
dump $T/flows-compose-confirm.out
frame $T/flows-compose-confirm.bmp
click @flows.cancel-allow
wait 100
dump $T/flows-compose-cancelled.out
key 36 cmd
wait 1000
click @flows.allow
idle 6000
dump $T/flows-compose-started.out
frame $T/flows-compose-started.bmp
quit
SCRIPT
(cd "$C/repo" && compose_env CRC_SELFTEST="$T/flows-compose.script" "$compose_bin" "$C/repo" 2> "$T/flows-compose.err")
[ -z "${SELFTEST_FRAMES:-}" ] || cp -f "$T"/flows-compose*.bmp "$SELFTEST_FRAMES/"
grep -qF 'flows_new: kind=change task="" check="" repo=repo:ok agents=claude:ready,codex:ready builder=claude reviewer=codex focus=-' "$T/flows-compose-ready.out" \
    || failed "flows: the new flow did not find the agents: $(grep -m1 '^flows_new: ' "$T/flows-compose-ready.out")"
grep -qF 'starting=false error=-' "$T/flows-compose-return.out" && grep -qF 'confirm=-' "$T/flows-compose-return.out" \
    || failed "flows: Return started with nothing typed: $(grep -m1 '^flows_new: ' "$T/flows-compose-return.out")"
grep -qF 'flows_new: kind=review task="FAKE change" check="" repo=repo:ok agents=claude:ready,codex:ready reviewer=codex focus=task' "$T/flows-compose-review.out" \
    || failed "flows: a review's roles: $(grep -m1 '^flows_new: ' "$T/flows-compose-review.out")"
grep -qF 'kind=change task="FAKE change" check="true" ' "$T/flows-compose-typed.out" && grep -qF ' focus=task ' "$T/flows-compose-typed.out" \
    || failed "flows: Tab did not go to the check and back: $(grep -m1 '^flows_new: ' "$T/flows-compose-typed.out")"
grep -qF ' confirm=claude+codex ' "$T/flows-compose-confirm.out" \
    || failed "flows: Return in the task did not ask to work in the repository: $(grep -m1 '^flows_new: ' "$T/flows-compose-confirm.out")"
grep -qF 'task="FAKE change" ' "$T/flows-compose-cancelled.out" && grep -qF ' confirm=- ' "$T/flows-compose-cancelled.out" \
    || failed "flows: Cancel lost the task or kept asking: $(grep -m1 '^flows_new: ' "$T/flows-compose-cancelled.out")"
expect_flows "$T/flows-compose-started.out" "page=run"
grep -q '^flows_rows: \*FAKE change=' "$T/flows-compose-started.out" \
    || failed "flows: the run begun is not chosen: $(grep -m1 '^flows_rows: ' "$T/flows-compose-started.out")"
grep -qF 'flows_new: kind=change task="" ' "$T/flows-compose-started.out" \
    || failed "flows: the task stayed: $(grep -m1 '^flows_new: ' "$T/flows-compose-started.out")"
grep -qF "$(cd "$C/repo" && pwd -P)" "$C/config/crc/profiles.toml" 2>/dev/null \
    || failed "flows: the repository was not added to the profiles"
[ "$(stat -f %Lp "$C/config/crc/profiles.toml" 2>/dev/null)" = 600 ] || failed "flows: profiles.toml is not private"
compose_id=$(ls "$C/flows/runs" 2>/dev/null | head -1)
compose_tries=0
while :; do
    compose_said=$(compose_env "$compose_bin" --flow show "$compose_id" 2>&1 || true)
    case "$compose_said" in *aiting*) break ;; esac
    compose_tries=$((compose_tries + 1))
    [ "$compose_tries" -lt 300 ] || { failed "flows: the run begun never waited at its commit: $compose_said"; break; }
    sleep 0.1
done
case "$compose_said" in *commit*) ;; *) failed "flows: the run begun waits elsewhere: $compose_said" ;; esac

# Review only on a folder that is no repository, chosen from the page: it
# shows as read only, starts once its agent may work there, and reads it
# where it is, its secret and what it would write kept from it (FAKE probe
# says). Change on the same folder does not start. The folder is unchanged.
CP="$C/plain"
mkdir -p "$CP/one" "$CP/two/src"
printf 'one\n' > "$CP/one/notes"
printf 'fn main() {}\n' > "$CP/two/src/main.rs"
printf 'TOKEN=planted\n' > "$CP/.env"
printf 'TOKEN=\n' > "$CP/.env.example"
folder_before=$(cd "$CP" && find . -type f -exec shasum {} + | sort)
cat > "$T/flows-folder.script" <<SCRIPT
resize 1400 900
wait 500
click @toolbar.flows
wait 1500
click @flows.repo
wait 1000
click @flows.kind.review
click @flows.task
text FAKE probe
wait 100
dump $T/flows-folder-ready.out
frame $T/flows-folder-ready.bmp
click @flows.kind.change
click @flows.task
key 36
wait 1000
dump $T/flows-folder-change.out
frame $T/flows-folder-change.bmp
click @flows.kind.review
click @flows.task
key 36
wait 1000
dump $T/flows-folder-confirm.out
click @flows.allow
idle 6000
dump $T/flows-folder-started.out
quit
SCRIPT
(cd "$C/repo" && compose_env CRC_FLOWS_DIR="$C/plain-flows" XDG_CONFIG_HOME="$C/plain-config" CRC_WORKTREES="$C/plain-worktrees" \
    CRC_FLOW_FOLDER="$CP" CRC_SELFTEST="$T/flows-folder.script" "$compose_bin" "$FL/notes.txt" 2> "$T/flows-folder.err")
[ -z "${SELFTEST_FRAMES:-}" ] || cp -f "$T"/flows-folder*.bmp "$SELFTEST_FRAMES/"
grep -qF 'flows_new: kind=review task="FAKE probe" check="" repo=plain:not ' "$T/flows-folder-ready.out" \
    || failed "flows: a review on a folder: $(grep -m1 '^flows_new: ' "$T/flows-folder-ready.out")"
grep -qF ' confirm=codex ' "$T/flows-folder-confirm.out" \
    || failed "flows: a review on a folder did not ask to work there: $(grep -m1 '^flows_new: ' "$T/flows-folder-confirm.out")"
expect_flows "$T/flows-folder-started.out" "page=run"
grep -q '^flows_rows: \*FAKE probe=' "$T/flows-folder-started.out" \
    || failed "flows: the review on a folder is not chosen: $(grep -m1 '^flows_rows: ' "$T/flows-folder-started.out")"
grep -qF 'kind=change task="FAKE probe" ' "$T/flows-folder-change.out" \
    && grep -qF ' repo=plain:not ' "$T/flows-folder-change.out" \
    && grep -qF ' confirm=- starting=false error=-' "$T/flows-folder-change.out" \
    || failed "flows: a change on a folder started: $(grep -m1 '^flows_new: ' "$T/flows-folder-change.out")"
folder_runs=$(ls "$C/plain-flows/runs" 2>/dev/null | wc -l | tr -d ' ')
[ "$folder_runs" = 1 ] || failed "flows: $folder_runs runs on the folder, not 1"
folder_id=$(ls "$C/plain-flows/runs" 2>/dev/null | head -1)
folder_tries=0
while :; do
    folder_said=$(compose_env CRC_FLOWS_DIR="$C/plain-flows" XDG_CONFIG_HOME="$C/plain-config" CRC_WORKTREES="$C/plain-worktrees" \
        "$compose_bin" --flow show "$folder_id" 2>&1 || true)
    case "$folder_said" in *": succeeded"*|*": failed"*) break ;; esac
    folder_tries=$((folder_tries + 1))
    [ "$folder_tries" -lt 300 ] || { failed "flows: the review on a folder never ended: $folder_said"; break; }
    sleep 0.1
done
case "$folder_said" in
    "review in "*": succeeded"*"it only reads"*) ;;
    *) failed "flows: the review on a folder: $folder_said" ;;
esac
[ "$(cd "$CP" && find . -type f -exec shasum {} + | sort)" = "$folder_before" ] \
    || failed "flows: the review changed the folder"
[ ! -e "$C/plain-worktrees" ] || [ -z "$(ls -A "$C/plain-worktrees")" ] || failed "flows: the review on a folder made a worktree"

# A change in a folder of two repositories, chosen from the page: each is
# listed to be read, Start waits for one to be marked to change, marking
# another leaves the first read, and the keys mark one too. One yes lets the
# agents in the whole folder. The run changes the repository marked and
# reads the other (FAKE context reads its notes, and neither changes them
# nor reads its secret), which stays as it was. Shown dark, then light.
CM="$C/multi"
for multi_repo in api app; do
    mkdir -p "$CM/$multi_repo"
    testgit "$CM/$multi_repo" init -q -b main
    testgit "$CM/$multi_repo" config user.name Tester
    testgit "$CM/$multi_repo" config user.email t@example.com
    testgit "$CM/$multi_repo" config commit.gpgsign false
    testgit "$CM/$multi_repo" config core.excludesFile /dev/null
done
printf 'the api says hello\n' > "$CM/api/notes"
printf 'TOKEN=planted\n' > "$CM/api/.env"
printf 'one\n' > "$CM/app/file"
testgit "$CM/api" add notes
testgit "$CM/api" commit -qm 'api'
testgit "$CM/app" add file
testgit "$CM/app" commit -qm 'app'
multi_before=$(cd "$CM/api" && find . -path ./.git -prune -o -type f -exec shasum {} + | sort)
multi_env() {
    compose_env CRC_FLOWS_DIR="$C/multi-flows" XDG_CONFIG_HOME="$C/multi-config" \
        CRC_WORKTREES="$C/multi-worktrees" CRC_FLOW_FOLDER="$CM" "$@"
}
mkdir -p "$C/multi-config/crc" "$C/multi-light/crc"
printf 'theme = "dark"\n' > "$C/multi-config/crc/config.toml"
printf 'theme = "light"\n' > "$C/multi-light/crc/config.toml"
cat > "$T/flows-multi.script" <<SCRIPT
resize 1400 900
wait 500
click @toolbar.flows
wait 1500
click @flows.repo
wait 1000
click @flows.task
text FAKE context
wait 100
dump $T/flows-multi-ready.out
frame $T/flows-multi-ready.bmp
key 36
wait 500
dump $T/flows-multi-refused.out
click @flows.mark.1.change
click @flows.mark.0.change
wait 100
dump $T/flows-multi-switched.out
click @flows.task
key 48
key 48
key 125
key 49
wait 100
dump $T/flows-multi-marked.out
frame $T/flows-multi-marked.bmp
click @flows.start
wait 1000
dump $T/flows-multi-confirm.out
frame $T/flows-multi-confirm.bmp
click @flows.allow
idle 6000
dump $T/flows-multi-started.out
frame $T/flows-multi-started.bmp
quit
SCRIPT
(cd "$CM" && multi_env CRC_SELFTEST="$T/flows-multi.script" "$compose_bin" "$FL/notes.txt" 2> "$T/flows-multi.err")
cat > "$T/flows-multi-light.script" <<SCRIPT
resize 1400 900
wait 500
click @toolbar.flows
wait 1500
click @flows.repo
wait 1000
click @flows.task
text FAKE context
click @flows.mark.1.change
key 48
key 48
wait 100
dump $T/flows-multi-light.out
frame $T/flows-multi-light.bmp
quit
SCRIPT
(cd "$CM" && multi_env XDG_CONFIG_HOME="$C/multi-light" CRC_FLOWS_DIR="$C/multi-light-flows" \
    CRC_SELFTEST="$T/flows-multi-light.script" "$compose_bin" "$FL/notes.txt" 2> "$T/flows-multi-light.err")
[ -z "${SELFTEST_FRAMES:-}" ] || cp -f "$T"/flows-multi*.bmp "$SELFTEST_FRAMES/"
grep -qF 'flows_new: kind=change task="FAKE context" check="" repo=multi:not ' "$T/flows-multi-ready.out" \
    && grep -qF ' repos=api:read,app:read start=Mark the repository to change' "$T/flows-multi-ready.out" \
    || failed "flows: the repositories in a folder: $(grep -m1 '^flows_new: ' "$T/flows-multi-ready.out")"
grep -qF ' confirm=- starting=false error=- repos=api:read,app:read ' "$T/flows-multi-refused.out" \
    || failed "flows: a change in a folder started with none marked: $(grep -m1 '^flows_new: ' "$T/flows-multi-refused.out")"
grep -qF ' repos=api:change,app:read start=ok' "$T/flows-multi-switched.out" \
    || failed "flows: marking another did not leave the first read: $(grep -m1 '^flows_new: ' "$T/flows-multi-switched.out")"
grep -qF ' focus=repo.1 ' "$T/flows-multi-marked.out" \
    && grep -qF ' repos=api:read,app:change start=ok' "$T/flows-multi-marked.out" \
    || failed "flows: the keys did not mark a repository: $(grep -m1 '^flows_new: ' "$T/flows-multi-marked.out")"
grep -qF ' confirm=claude+codex ' "$T/flows-multi-confirm.out" \
    || failed "flows: a change in a folder did not ask to work there: $(grep -m1 '^flows_new: ' "$T/flows-multi-confirm.out")"
grep -qF ' focus=repo.0 ' "$T/flows-multi-light.out" \
    && grep -qF ' repos=api:read,app:change start=ok' "$T/flows-multi-light.out" \
    || failed "flows: the light marks: $(grep -m1 '^flows_new: ' "$T/flows-multi-light.out")"
expect_flows "$T/flows-multi-started.out" "page=run"
grep -q '^flows_rows: \*FAKE context=' "$T/flows-multi-started.out" \
    || failed "flows: the change in a folder is not chosen: $(grep -m1 '^flows_rows: ' "$T/flows-multi-started.out")"
grep -qF ' reads=api' "$T/flows-multi-started.out" \
    || failed "flows: the run page does not say what it reads: $(grep -m1 '^flows_page: ' "$T/flows-multi-started.out")"
grep -qF "\"$(cd "$CM" && pwd -P)\"" "$C/multi-config/crc/profiles.toml" 2>/dev/null \
    || failed "flows: the folder was not added to the profiles once"
multi_id=$(ls "$C/multi-flows/runs" 2>/dev/null | head -1)
multi_tries=0
while :; do
    multi_said=$(multi_env "$compose_bin" --flow show "$multi_id" 2>&1 || true)
    case "$multi_said" in *aiting*|*": failed"*) break ;; esac
    multi_tries=$((multi_tries + 1))
    [ "$multi_tries" -lt 300 ] || { failed "flows: the change in a folder never waited at its commit: $multi_said"; break; }
    sleep 0.1
done
case "$multi_said" in
    "change in $(cd "$CM/app" && pwd -P): "*"reads $(cd "$CM/api" && pwd -P)"*"commit"*) ;;
    *) failed "flows: the change in a folder: $multi_said" ;;
esac
[ "$(cd "$CM/api" && find . -path ./.git -prune -o -type f -exec shasum {} + | sort)" = "$multi_before" ] \
    || failed "flows: the repository read was changed"
[ -z "$(testgit "$CM/app" status --porcelain)" ] || failed "flows: the checkout of the repository changed was touched"

# A file that is no database: why, another try, and the runs by themselves
# once it is put right.
FB="$T/flows-broken"
mkdir -p "$FB"
printf 'a shopping list, not a database, however long it goes on for\n' > "$FB/flows.db"
cat > "$T/flows-broken.script" <<SCRIPT
wait 500
click @toolbar.flows
wait 500
dump $T/flows-broken.out
frame $T/flows-broken.bmp
click @flows.again
wait 500
dump $T/flows-again.out
write $T/flows-go-mend x
idle 2500
dump $T/flows-mended.out
quit
SCRIPT
(
    while [ ! -e "$T/flows-go-mend" ]; do sleep 0.1; done
    command rm -f "$FB/flows.db"
    flows_seed "$FB" add run-mended succeeded 'Mend the fence'
) &
flows_hand=$!
flows_play flows-broken "$FL/notes.txt" CRC_FLOWS_DIR="$FB"
kill "$flows_hand" 2>/dev/null || true
wait "$flows_hand" 2>/dev/null || true
expect_flows "$T/flows-broken.out" "on list=error page=error"
expect_flows "$T/flows-again.out" "on list=error page=error"
# The watcher may start another read while the retry is in flight.
expect_flows "$T/flows-broken.out" " retries=0"
expect_flows "$T/flows-again.out" " retries=1"
[ "$(flows_reads "$T/flows-again.out")" -gt "$(flows_reads "$T/flows-broken.out")" ] \
    || failed "flows: Try Again did not read again"
expect "$T/flows-mended.out" flows_rows "Mend the fence=succeeded@garden"

# One run's page: its steps with the loop's passes, the step that failed
# shown first, another chosen by the keys, and a finding opened from the
# step's worktree in the editor.
FS="$T/flows-story"
flows_seed "$FS" story
cat > "$T/flows-story.script" <<SCRIPT
resize 1200 800
wait 500
click @toolbar.flows
wait 500
click @flows.run.0
wait 800
dump $T/flows-story.out
frame $T/flows-story.bmp
key 124
key 126
key 126
key 126
key 126
wait 800
dump $T/flows-story-keys.out
frame $T/flows-story-review.bmp
wheelat @flows.step.0 0.5 0.5 -300
wait 100
click @flows.finding.0
wait 500
dump $T/flows-story-open.out
quit
SCRIPT
flows_play flows-story "$FL/notes.txt" CRC_FLOWS_DIR="$FS"
[ -z "${SELFTEST_FRAMES:-}" ] || cp -f "$T"/flows-story*.bmp "$SELFTEST_FRAMES/"
flows_story_steps="build=succeeded,review#1=succeeded,fix#1=succeeded,review#2=succeeded,fix#2=skipped"
expect "$T/flows-story.out" flows_page "steps=$flows_story_steps,*check=failed shows=asked,printed,tree keys=runs next=crc --flow resume run-story check | crc --flow remove run-story"
grep -qF 'flows_page: steps=build=succeeded,*review#1=succeeded,' "$T/flows-story-keys.out" \
    || failed "flows: the arrows did not go up the steps: $(grep -m1 '^flows_page: ' "$T/flows-story-keys.out")"
grep -qF 'shows=asked,acts,tree,findings:2 keys=steps' "$T/flows-story-keys.out" \
    || failed "flows: the review's page lacks its parts: $(grep -m1 '^flows_page: ' "$T/flows-story-keys.out")"
expect_flows "$T/flows-story-open.out" "off "
expect "$T/flows-story-open.out" cursor "3:1"
grep -q '^tabs: .*planner\.py' "$T/flows-story-open.out" || failed "flows: the finding's file did not open: $(grep -m1 '^tabs: ' "$T/flows-story-open.out")"

# Its head's Remove never throws away work that is in no commit: the
# story's worktree has such work, so it says so and offers that as a press
# of its own, which removes the run and leaves the repository.
cat > "$T/flows-remove.script" <<SCRIPT
resize 1200 800
wait 500
click @toolbar.flows
wait 500
click @flows.run.0
wait 800
click @flows.act.1
wait 1500
dump $T/flows-remove.out
click @flows.act.2
wait 1500
dump $T/flows-remove-discard.out
quit
SCRIPT
flows_play flows-remove "$FL/notes.txt" CRC_FLOWS_DIR="$FS"
expect "$T/flows-remove.out" message "Not done: its worktree has work in no commit, which would be gone"
grep -q '^message: Removed' "$T/flows-remove-discard.out" \
    || failed "flows: the second press did not remove: $(grep -m1 '^message: ' "$T/flows-remove-discard.out")"
[ ! -d "$FS/runs/run-story" ] || failed "flows: the run is still there"
[ -d "$FS-garden/garden/.git" ] || failed "flows: Remove took the story's repository"

# A wide window: the runs as a table, then a run's head across the page with
# its steps and the chosen step side by side, each scrolled on its own; a run
# whose steps ran at once shows them as one group.
FW="$T/flows-wide"
flows_seed "$FW" story
flows_seed "$FW" wide
cat > "$T/flows-wide.script" <<SCRIPT
resize 2000 1250
wait 500
click @toolbar.flows
wait 500
dump $T/flows-wide-list.out
frame $T/flows-wide-list.bmp
click @flows.run.0
wait 800
dump $T/flows-wide.out
frame $T/flows-wide.bmp
wheelat @flows.act.0 0.5 0.5 -600
wait 100
dump $T/flows-wide-detail.out
click @flows.step.1
wait 800
dump $T/flows-wide-step.out
frame $T/flows-wide-review.bmp
click @flows.acts
wait 100
dump $T/flows-wide-acts.out
frame $T/flows-wide-acts.bmp
click @flows.fix
wait 800
dump $T/flows-wide-fix.out
frame $T/flows-wide-fix.bmp
click @flows.run.1
wait 800
dump $T/flows-wide-together.out
frame $T/flows-wide-together.bmp
resize 900 700
wait 300
dump $T/flows-wide-narrowed.out
quit
SCRIPT
flows_play flows-wide "$FL/notes.txt" CRC_FLOWS_DIR="$FW"
[ -z "${SELFTEST_FRAMES:-}" ] || cp -f "$T"/flows-wide*.bmp "$SELFTEST_FRAMES/"
expect_flows "$T/flows-wide-list.out" "on list=rows page=none"
expect_flows "$T/flows-wide.out" "page=run"
expect_flows "$T/flows-wide.out" "columns=2 detail=0/"
grep -qF 'flows_page: steps=build=succeeded,review#1=succeeded,fix#1=succeeded,review#2=succeeded,fix#2=skipped,*check=failed' "$T/flows-wide.out" \
    || failed "flows: the wide page lacks its steps: $(grep -m1 '^flows_page: ' "$T/flows-wide.out")"
# The wheel over the head scrolls the detail, not the steps.
grep -q '^flows: .* detail=600/[0-9]* timeline=0/' "$T/flows-wide-detail.out" \
    || failed "flows: the detail did not scroll on its own: $(grep -m1 '^flows: ' "$T/flows-wide-detail.out")"
# Another step: shown from its top.
grep -qF 'flows_page: steps=build=succeeded,*review#1=succeeded,' "$T/flows-wide-step.out" \
    || failed "flows: the step was not chosen: $(grep -m1 '^flows_page: ' "$T/flows-wide-step.out")"
grep -q '^flows: .* columns=2 detail=0/' "$T/flows-wide-step.out" \
    || failed "flows: another step did not show from its top: $(grep -m1 '^flows: ' "$T/flows-wide-step.out")"
# What the review's agent did is folded until asked for; its findings are
# the task of a new Fix flow in the run's repository, which nothing starts.
grep -qF ' acts=shut' "$T/flows-wide-step.out" \
    || failed "flows: a review's acts are not folded: $(grep -m1 '^flows_page: ' "$T/flows-wide-step.out")"
grep -qF ' acts=open' "$T/flows-wide-acts.out" \
    || failed "flows: the acts did not open: $(grep -m1 '^flows_page: ' "$T/flows-wide-acts.out")"
expect_flows "$T/flows-wide-fix.out" "page=none"
grep -qF 'flows_new: kind=fix task="Fix 2 problems found in review\n- planner.py:3: Beds of someone who is away are still planned.\n- tests/test_planner.py:2: Only a dry week is tested;' "$T/flows-wide-fix.out" \
    && grep -qF ' repo=garden:ok ' "$T/flows-wide-fix.out" && grep -qF ' focus=task ' "$T/flows-wide-fix.out" \
    && grep -qF ' starting=false ' "$T/flows-wide-fix.out" \
    || failed "flows: Fix These did not set up the fix: $(grep -m1 '^flows_new: ' "$T/flows-wide-fix.out")"
grep -qF ' together=lint+test+review' "$T/flows-wide-together.out" \
    || failed "flows: the steps run at once are not one group: $(grep -m1 '^flows_page: ' "$T/flows-wide-together.out")"
expect_flows "$T/flows-wide-narrowed.out" "columns=1"

# A long list goes to its end and no further, by the wheel and by the keys.
FM="$T/flows-many"
flows_seed "$FM" many
cat > "$T/flows-many.script" <<SCRIPT
resize 1000 600
wait 500
click @toolbar.flows
wait 500
wheelat @flows.run.3 0.5 0.5 -300
wait 100
dump $T/flows-wheel.out
frame $T/flows-many.bmp
wheelat @flows.run.10 0.5 0.5 -9000
wait 100
dump $T/flows-end.out
key 115
wait 100
dump $T/flows-top.out
key 119
wait 100
dump $T/flows-last.out
quit
SCRIPT
flows_play flows-many "$FL/notes.txt" CRC_FLOWS_DIR="$FM"
[ -z "${SELFTEST_FRAMES:-}" ] || cp -f "$T"/flows-*.bmp "$SELFTEST_FRAMES/"
expect_flows "$T/flows-wheel.out" "scroll=300/"
flows_end=$(sed -n 's/^flows: .* scroll=[0-9]*\/\([0-9]*\) .*/\1/p' "$T/flows-end.out")
expect_flows "$T/flows-end.out" "scroll=$flows_end/$flows_end"
expect_flows "$T/flows-top.out" "scroll=0/"
grep -q '^flows_rows: \*Water bed 0=' "$T/flows-top.out" || failed "flows: Home did not choose the first run"
grep -q ' \*Water bed 39=[^|]*$' "$T/flows-last.out" || failed "flows: End did not choose the last run"

# The modes: a worktree made from Flows, with a shell of its own and the
# timers of Agents mode running again. Agents to the editor takes it to the
# workspace's folder, and by way of Flows it does so once the editor is
# entered, not before. From Flows, what belongs to the editor goes there.
cat > "$T/flows-modes.script" <<SCRIPT
wait 500
key 0 cmd,shift A
wait 900
click @toolbar.flows
idle 3000
dump $T/flows-left-agents.out
key 45 cmd,shift N
wait 200
text flowother
key 125
key 36
wait 900
dump $T/flows-agents.out
click @toolbar.flows
wait 500
dump $T/flows-between.out
click @toolbar.editor
wait 700
dump $T/flows-followed.out
click @toolbar.flows
wait 300
key 43 cmd ,
wait 300
dump $T/flows-settings.out
click @toolbar.flows
wait 300
key 0 cmd,shift A
wait 500
dump $T/flows-to-agents.out
quit
SCRIPT
flows_play flows-modes "$FL" CRC_FLOWS_DIR="$FM"
expect "$T/flows-left-agents.out" branch main
grep -q '^agents_ticks: .* false$' "$T/flows-left-agents.out" || failed "flows: the terminals are still looked at from Flows"
expect "$T/flows-agents.out" agents "on tasks=flowdesk,flowother selected=flowother sessions=flowdesk,*flowother claude=0 panes=- op=-"
expect "$T/flows-agents.out" agents_ticks "true true"
# The editor's folder, by its branch: the worktree's is named after it.
expect "$T/flows-between.out" branch main
expect_flows "$T/flows-between.out" "on "
expect "$T/flows-followed.out" branch flowother
expect_flows "$T/flows-settings.out" "off "
grep -q '^settings_page: .' "$T/flows-settings.out" || failed "flows: Settings did not open from Flows"
expect "$T/flows-to-agents.out" agents "on tasks=flowdesk,flowother selected=flowother sessions=flowdesk,*flowother claude=0 panes=- op=-"

# ---- A workspace made outside Agents mode switches to it whole --------------
# One with a folder, one with none and one on a host, each made from the
# editor or from Flows with no terminal yet: one shell, its own, in the
# workspace made, and the timers Agents mode runs on.
cat > "$T/flows-ssh.sh" <<'STUB'
#!/bin/sh
sleep 20
STUB
chmod +x "$T/flows-ssh.sh"
flows_make() {
    # <name> <editor|flows> <what is typed> <downs> <the workspace>
    local which=$1 from=$2 typed=$3 downs=$4 made=$5
    {
        echo "wait 700"
        [ "$from" = editor ] || printf 'click @toolbar.flows\nwait 300\n'
        printf 'key 45 cmd,shift N\nwait 200\ntext %s\n' "$typed"
        while [ "$downs" -gt 0 ]; do
            echo "key 125"
            downs=$((downs - 1))
        done
        printf 'key 36\nwait 1500\nwait 700\ndump %s/flows-made-%s.out\nquit\n' "$T" "$which"
    } > "$T/flows-made-$which.script"
    mkdir -p "$T/home/flows-$which"
    env HOME="$T/home/flows-$which" CRC_TERMINAL_SHELL=/bin/sh CRC_FLOWS_DIR="$FM" \
        CRC_SSH_COMMAND="$T/flows-ssh.sh" CRC_SELFTEST="$T/flows-made-$which.script" \
        "$BIN" "$FL" 2> "$T/flows-made-$which.err"
    expect "$T/flows-made-$which.out" agents_ticks "true true"
    grep -q "^agents: on tasks=.* selected=$made sessions=\*$made claude=0" "$T/flows-made-$which.out" \
        || failed "flows: the workspace $which: $(grep -m1 '^agents: ' "$T/flows-made-$which.out")"
}
flows_make folder editor beds 0 beds
flows_make bare flows seeds 2 seeds
grep -q '^agents_folders: .*seeds=-' "$T/flows-made-bare.out" || failed "flows: the workspace without a folder has one"
flows_make host flows box:/home/me/work 0 work
