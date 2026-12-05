# Sourced by scripts/selftest.sh, which sets up $T, $BIN, $fail and the
# expect helpers; run it alone with scripts/selftest.sh gate.

# ---- Flows: the gate -----------------------------------------------------------
# Real runs of a flow of the person's own, in a fixture repository that signs
# nothing, so no commit waits on a key. One run is told by a notification that
# cannot approve it and is rejected with a reason; one is approved by Tab and
# Space, Return having done nothing; a loop out of passes is taken as it is.
G="$T/gate"
mkdir -p "$G/repo" "$G/config/crc/flows" "$T/home/gate"
printf 'beds\n' > "$G/repo/notes.txt"
testgit "$G/repo" init -q -b main
testgit "$G/repo" config user.name Tester
testgit "$G/repo" config user.email t@example.com
testgit "$G/repo" config commit.gpgsign false
testgit "$G/repo" config core.excludesFile /dev/null
testgit "$G/repo" add notes.txt
testgit "$G/repo" commit -qm 'the beds'
# Where the approved commit is pushed from its page: a folder, not GitHub.
testgit "$G" init -q --bare -b main origin.git
testgit "$G/repo" remote add origin "$G/origin.git"
cat > "$G/config/crc/flows/plant.toml" <<'FLOW'
version = 1
name = "plant"
[inputs.task]
required = true
[[step]]
id = "make"
kind = "shell"
worktree = "w"
run = ["/bin/sh", "-c", "printf 'seeds\\n' >> notes.txt"]
[[step]]
id = "check"
kind = "shell"
needs = ["make"]
worktree = "w"
verifies = "tests"
run = ["/bin/sh", "-c", "grep -q seeds notes.txt"]
[[step]]
id = "commit"
kind = "git"
do = "commit"
needs = ["check"]
worktree = "w"
message = "Plant the seeds"
requires_fresh = ["check"]
FLOW
cat > "$G/config/crc/flows/rounds.toml" <<'FLOW'
version = 1
name = "rounds"
[inputs.task]
required = true
[[loop]]
id = "rounds"
max = 1
until = "steps.try.status == 'skipped'"
on_exhausted = "ask"
[[loop.step]]
id = "try"
kind = "shell"
run = ["/bin/sh", "-c", "true"]
[[step]]
id = "after"
kind = "shell"
needs = ["rounds"]
run = ["/bin/sh", "-c", "true"]
FLOW
# The runs are begun from the fixture's folder: $BIN may be relative.
case "$BIN" in
    /*) gate_bin=$BIN ;;
    *) gate_bin="$PWD/$BIN" ;;
esac
# gate_env <command>...: with the flows, worktrees and settings of the fixture.
gate_env() {
    env HOME="$T/home/gate" CRC_FLOWS_DIR="$G/flows" CRC_WORKTREES="$G/worktrees" \
        XDG_CONFIG_HOME="$G/config" CRC_TERMINAL_SHELL=/bin/sh "$@"
}
# gate_begin <flow> <task>: a run begun, its id once it waits on you.
gate_begin() {
    local id said tries=0
    id=$(cd "$G/repo" && gate_env "$gate_bin" --flow run "../config/crc/flows/$1.toml" "task=$2" 2>> "$T/gate-cli.log")
    while :; do
        said=$(cd "$G/repo" && gate_env "$gate_bin" --flow show "$id" 2>> "$T/gate-cli.log" || true)
        case "$said" in *aiting*) break ;; esac
        tries=$((tries + 1))
        [ "$tries" -lt 200 ] || { failed "gate: $2 never waited: $said"; break; }
        sleep 0.1
    done
    echo "$id"
}
gate_play() {
    (cd "$G/repo" && gate_env CRC_SELFTEST="$T/$1.script" "$gate_bin" "$G/repo/notes.txt" 2> "$T/$1.err")
}
gate_kept=$(gate_begin plant 'Keep the seeds')

cat > "$T/gate.script" <<SCRIPT
resize 1200 800
wait 800
dump $T/gate-launch.out
write $T/gate-go x
idle 8000
dump $T/gate-told.out
notify flow 1 yes
wait 1500
dump $T/gate-opened.out
frame $T/gate-opened.bmp
resize 2000 1250
wait 400
dump $T/gate-wide.out
frame $T/gate-wide.bmp
resize 1200 800
wait 400
click @flows.reject
wait 300
dump $T/gate-no-reason.out
click @flows.reason
text not these beds
key 36
wait 300
dump $T/gate-typed.out
click @flows.reject
idle 1500
dump $T/gate-rejecting.out
idle 3500
dump $T/gate-rejected.out
click @flows.run.0
wait 1000
key 48
key 48
key 36
wait 500
dump $T/gate-return.out
frame $T/gate-kept.bmp
key 49
idle 1500
dump $T/gate-approving.out
idle 4500
dump $T/gate-approved.out
click @flows.push
idle 1500
dump $T/gate-push-card.out
frame $T/gate-push-card.bmp
click @flows.confirm
idle 3000
dump $T/gate-pushed.out
quit
SCRIPT
(
    while [ ! -e "$T/gate-go" ]; do sleep 0.1; done
    gate_begin plant 'Turn the soil' > "$T/gate-turned.id"
) &
gate_hand=$!
gate_play gate
kill "$gate_hand" 2>/dev/null || true
wait "$gate_hand" 2>/dev/null || true
[ -z "${SELFTEST_FRAMES:-}" ] || cp -f "$T"/gate-*.bmp "$SELFTEST_FRAMES/"
gate_turned=$(cat "$T/gate-turned.id" 2>/dev/null)
# Waiting at launch: counted, and not told, as it was there before crc.
grep -q '^menubar: 1 ' "$T/gate-launch.out" || failed "gate: the run waiting at launch is not counted: $(grep -m1 '^menubar: ' "$T/gate-launch.out")"
expect "$T/gate-launch.out" notified "posted=0 withdrawn=0"
# One that starts to wait with Flows out of sight: counted and told.
grep -q '^menubar: 2 ' "$T/gate-told.out" || failed "gate: a run that began to wait is not counted: $(grep -m1 '^menubar: ' "$T/gate-told.out")"
expect "$T/gate-told.out" notified "posted=1 withdrawn=0"
grep -q "^flows: off " "$T/gate-told.out" || failed "gate: Flows opened by itself"
# The notification opens its gate, and its reply decides nothing.
grep -q "^flows: on list=rows page=run" "$T/gate-opened.out" || failed "gate: the notification did not open Flows"
grep -q '^flows_rows: \*Turn the soil=waiting' "$T/gate-opened.out" || failed "gate: the notification did not open its run: $(grep -m1 '^flows_rows: ' "$T/gate-opened.out")"
grep -qF ' gate=step:commit checks=check:here findings=0 files=1/' "$T/gate-opened.out" \
    || failed "gate: the gate lacks its parts: $(grep -m1 '^flows_page: ' "$T/gate-opened.out")"
grep -qF 'buttons=reject:off,approve:on focus=-' "$T/gate-opened.out" \
    || failed "gate: the buttons are not as they rest: $(grep -m1 '^flows_page: ' "$T/gate-opened.out")"
# Wide: the decision in the head, what it lets in beside the steps.
grep -q '^flows: on .* columns=2 ' "$T/gate-wide.out" || failed "gate: the wide page is not two columns: $(grep -m1 '^flows: ' "$T/gate-wide.out")"
grep -qF ' decision keys=' "$T/gate-wide.out" || failed "gate: the decision is not shown beside the steps: $(grep -m1 '^flows_page: ' "$T/gate-wide.out")"
grep -qF 'buttons=reject:off,approve:on focus=-' "$T/gate-wide.out" \
    || failed "gate: the wide page's buttons: $(grep -m1 '^flows_page: ' "$T/gate-wide.out")"
# Reject wants why; Return in the field rejects nothing.
grep -qF 'buttons=reject:off,approve:on focus=reject' "$T/gate-no-reason.out" \
    || failed "gate: Reject acted with no reason: $(grep -m1 '^flows_page: ' "$T/gate-no-reason.out")"
grep -qF 'buttons=reject:on,approve:on focus=reason' "$T/gate-typed.out" \
    || failed "gate: the reason was not typed: $(grep -m1 '^flows_page: ' "$T/gate-typed.out")"
grep -q '^flows_rows: \*Turn the soil=waiting' "$T/gate-typed.out" || failed "gate: Return decided"
expect "$T/gate-rejecting.out" message "commit rejected"
grep -q 'Turn the soil=failed' "$T/gate-rejected.out" || failed "gate: the rejected run did not end: $(grep -m1 '^flows_rows: ' "$T/gate-rejected.out")"
grep -q '^menubar: 1 ' "$T/gate-rejected.out" || failed "gate: the rejected run is still counted"
expect "$T/gate-rejected.out" notified "posted=1 withdrawn=1"
# Tab past the Reject that cannot act to Approve; Return does not press it,
# Space does.
grep -qF 'buttons=reject:off,approve:on focus=approve' "$T/gate-return.out" \
    || failed "gate: Tab did not reach Approve: $(grep -m1 '^flows_page: ' "$T/gate-return.out")"
grep -q '^flows_rows: \*Keep the seeds=waiting' "$T/gate-return.out" || failed "gate: Return approved"
expect "$T/gate-approving.out" message "commit approved"
grep -qF '*Keep the seeds=succeeded' "$T/gate-approved.out" || failed "gate: the approved run did not end well: $(grep -m1 '^flows_rows: ' "$T/gate-approved.out")"
grep -q '^menubar: 0 ' "$T/gate-approved.out" || failed "gate: nothing waits, yet it is counted"
# Both runs would commit on a branch named by the message and the run: the
# approved one did, the rejected one did not.
gate_branches=$(testgit "$G/repo" for-each-ref --format='%(refname:short)' 'refs/heads/flow/')
case "$gate_branches" in
    flow/plant-the-seeds-??????) ;;
    '') failed "gate: the approved commit has no branch" ;;
    *) failed "gate: the branches are not one of the approved run: $gate_branches" ;;
esac
[ -n "$gate_turned" ] || failed "gate: the rejected run was not begun"
[ "$(testgit "$G/repo" log -1 --format=%s "$gate_branches" 2>/dev/null)" = "Plant the seeds" ] \
    || failed "gate: the commit is not what the gate said"
# Pushed only once asked, and only by the yes on the card that says what.
grep -qF ' published=committed offer=push' "$T/gate-approved.out" \
    || failed "gate: the committed run offers no push: $(grep -m1 '^flows_page: ' "$T/gate-approved.out")"
grep -qF ' published=committed offer=push sending=push:shown' "$T/gate-push-card.out" \
    || failed "gate: Push did not show what it does: $(grep -m1 '^flows_page: ' "$T/gate-push-card.out")"
grep -qF ' published=pushed offer=-' "$T/gate-pushed.out" \
    || failed "gate: the run was not pushed: $(grep -m1 '^flows_page: ' "$T/gate-pushed.out")"
expect "$T/gate-pushed.out" message "Pushed to origin/$gate_branches"
[ "$(testgit "$G/origin.git" rev-parse -q --verify "refs/heads/$gate_branches" 2>/dev/null)" \
    = "$(testgit "$G/repo" rev-parse -q --verify "$gate_branches" 2>/dev/null)" ] \
    || failed "gate: what was pushed is not the commit"

# A loop out of passes: one more, take it, or end with a reason.
gate_rounds=$(gate_begin rounds 'Go round once')
cat > "$T/gate-loop.script" <<SCRIPT
resize 1200 800
wait 800
click @toolbar.flows
wait 500
click @flows.run.0
wait 1000
dump $T/gate-loop.out
frame $T/gate-loop.bmp
click @flows.take
idle 1500
dump $T/gate-taking.out
idle 3500
dump $T/gate-taken.out
quit
SCRIPT
gate_play gate-loop
[ -z "${SELFTEST_FRAMES:-}" ] || cp -f "$T"/gate-*.bmp "$SELFTEST_FRAMES/"
grep -qF ' gate=loop:rounds ' "$T/gate-loop.out" || failed "gate: the loop's gate: $(grep -m1 '^flows_page: ' "$T/gate-loop.out")"
grep -qF 'buttons=end:off,take:on,more:on' "$T/gate-loop.out" || failed "gate: the loop's buttons: $(grep -m1 '^flows_page: ' "$T/gate-loop.out")"
expect "$T/gate-taking.out" message "rounds taken as it is"
grep -q '^flows_rows: \*Go round once=succeeded' "$T/gate-taken.out" || failed "gate: the loop taken did not go on: $(grep -m1 '^flows_rows: ' "$T/gate-taken.out")"
[ -n "$gate_rounds" ] || failed "gate: the loop's run did not begin"
[ ! -s "$T/gate-cli.log" ] || failed "gate: the command line said: $(head -3 "$T/gate-cli.log")"
