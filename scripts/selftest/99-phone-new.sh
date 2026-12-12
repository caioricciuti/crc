# Sourced by scripts/selftest.sh, which sets up $T, $BIN, $fail and the
# expect helpers; run it alone with scripts/selftest.sh phone-new.

# ---- A session started for the phone takes nothing from the computer ------
# Two workspaces on one folder (gardenproj and gardenproj 2), each with a
# shell, the second selected and with the keyboard. `phone-new N` asks for
# an agent session as the phone server's client does, in the Nth workspace
# of the list; a test instance has no server, so the step is its path. The
# agent is a stand-in that says where it is and waits.
# In the workspace that is not selected: it gets a tab there, and the
# selected workspace, the session with the keyboard and what its screen
# shows stay as they were. In the selected one, split in two panes: a tab
# more in its strip, and both panes keep their sessions and the keyboard
# its pane. Back in the editor with the panel shut: the session starts and
# the panel stays shut.
P="$T/gardenproj"
mkdir -p "$P" "$T/home/phone-home"
printf 'beds\n' > "$P/beds.txt"
cat > "$T/phone-agent.sh" <<'AGENT'
#!/bin/sh
echo "agent in $(basename "$PWD")"
sleep 30
AGENT
chmod +x "$T/phone-agent.sh"
cat > "$T/phone.script" <<SCRIPT
wait 500
key 0 cmd,shift A
wait 900
key 45 cmd n
wait 200
text gardenproj
key 36
wait 700
text echo at-the-computer
key 36
wait 400
dump $T/phone-before.out
phone-new 1
wait 700
dump $T/phone-other.out
key 42 cmd \\
wait 700
dump $T/phone-split.out
phone-new 2
wait 700
dump $T/phone-same.out
key 0 cmd,shift A
wait 400
dump $T/phone-editor-before.out
phone-new 1
wait 700
dump $T/phone-editor.out
quit
SCRIPT
HOME="$T/home/phone-home" CRC_TERMINAL_SHELL=/bin/sh CRC_CLAUDE_COMMAND="$T/phone-agent.sh" \
    CRC_SELFTEST="$T/phone.script" "$BIN" "$P" 2> "$T/phone.err"
expect "$T/phone-before.out" agents "on tasks=gardenproj,gardenproj 2 selected=gardenproj 2 sessions=gardenproj,*gardenproj 2 claude=0 panes=- op=-"
expect_terminal "$T/phone-before.out" "at-the-computer"
# The other workspace has the agent; nothing here moved.
expect "$T/phone-other.out" message "phone: started"
expect "$T/phone-other.out" agents "on tasks=gardenproj,gardenproj 2 selected=gardenproj 2 sessions=gardenproj,*gardenproj 2,gardenproj claude=1 panes=- op=-"
expect_terminal "$T/phone-other.out" "open=true focus=true"
expect_terminal "$T/phone-other.out" "at-the-computer"
if grep -m1 '^terminal: ' "$T/phone-other.out" | grep -qF "agent in"; then
    failed "phone-other.out: the agent's screen took the place of the shell's"
fi
# In the selected workspace, with two panes: both keep their sessions.
expect "$T/phone-split.out" agents "on tasks=gardenproj,gardenproj 2 selected=gardenproj 2 sessions=gardenproj,gardenproj 2,gardenproj,*gardenproj 2 claude=1 panes=h(0.5,1,*3) op=-"
expect "$T/phone-same.out" message "phone: started"
expect "$T/phone-same.out" agents "on tasks=gardenproj,gardenproj 2 selected=gardenproj 2 sessions=gardenproj,gardenproj 2,gardenproj,*gardenproj 2,gardenproj 2 claude=2 panes=h(0.5,1,*3) op=-"
if grep -m1 '^terminal: ' "$T/phone-same.out" | grep -qF "agent in"; then
    failed "phone-same.out: the agent's screen took a pane"
fi
# In the editor, the panel shut: it stays shut.
expect_terminal "$T/phone-editor-before.out" "open=false focus=false"
expect "$T/phone-editor.out" message "phone: started"
expect_terminal "$T/phone-editor.out" "open=false focus=false"
grep -q '^agents: off .* claude=3 ' "$T/phone-editor.out" \
    || failed "phone-editor.out: $(grep -m1 '^agents:' "$T/phone-editor.out")"
