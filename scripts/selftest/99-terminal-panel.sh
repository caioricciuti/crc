# Sourced by scripts/selftest.sh, which sets up $T, $BIN, $fail and the
# expect helpers; run it alone with scripts/selftest.sh terminal-panel.

# ---- the editor's terminal panel: open, size, maximize, remembered -----------
# In Editor mode the panel is hidden until asked for. Ctrl-` shows it with
# the keyboard and a shell; its top edge drags it taller. Maximize Panel
# (the button before Hide Panel, and the View menu's command) gives it all
# the editor can give up, and the height it had comes back with the same
# button or with a drag of the edge. Ctrl-Shift-` starts another terminal,
# showing the panel when it is hidden. The next window has the panel as it
# was left: showing or hidden, at its own height (never the maximized one),
# with the sessions the helpers kept. A remembered "showing" with no session
# to take back starts no shell, and a remembered height too tall for the
# window is cut to what a drag would allow. A real quit (Cmd-Q) ends each
# launch that is followed by another, as the script's own writes nothing.
PANEL="$T/plot"
mkdir -p "$PANEL" "$T/home/panel" "$T/home/panel-empty/Library/Application Support/crc"
printf 'rows\n' > "$PANEL/rows.txt"
panel_run() {
    HOME="$1" CRC_TERMINAL_SHELL=/bin/sh CRC_SELFTEST="$2" "$BIN" "$PANEL" 2> "$3"
}
cat > "$T/panel.script" <<SCRIPT
resize 1100 760
wait 500
dump $T/panel-start.out
key 50 ctrl \`
wait 700
wait 700
dump $T/panel-open.out
down @terminal.divider
dragby 0 -60
upby 0 -60
wait 200
dump $T/panel-dragged.out
click @terminal.maximize
wait 300
dump $T/panel-max.out
click @terminal.maximize
wait 300
dump $T/panel-restored.out
action toggleTerminalMaximized:
wait 300
dump $T/panel-max-menu.out
down @terminal.divider
dragby 0 100
upby 0 100
wait 200
dump $T/panel-max-dragged.out
key 50 ctrl,shift ~
wait 700
wait 700
dump $T/panel-second.out
key 50 ctrl \`
wait 300
dump $T/panel-hidden.out
key 50 ctrl,shift ~
wait 700
wait 700
dump $T/panel-third.out
click @terminal.maximize
wait 300
dump $T/panel-max-quit.out
key 12 cmd q
wait 300
quit
SCRIPT
panel_run "$T/home/panel" "$T/panel.script" "$T/panel.err"
expect_terminal "$T/panel-start.out" "open=false focus=false height=320 tabs= "
expect_terminal "$T/panel-start.out" " maximized=false shown=0"
expect_terminal "$T/panel-open.out" "open=true focus=true height=320 tabs=sh "
expect_terminal "$T/panel-open.out" " maximized=false shown=320"
expect_terminal "$T/panel-dragged.out" "open=true focus=true height=380 tabs=sh "
expect_terminal "$T/panel-dragged.out" " maximized=false shown=380"
# All of the column but the editor's tab bar, breadcrumbs and a few lines:
# Window minus toolbar, status, tabs, breadcrumbs and editor reserve.
panel_max=$((760 - 48 - 28 - 36 - 28 - 80))
panel_dragged=$((panel_max - 100))
# Its own height is kept for when it is given back.
expect_terminal "$T/panel-max.out" "open=true focus=true height=380 tabs=sh "
expect_terminal "$T/panel-max.out" " maximized=true shown=$panel_max"
expect_terminal "$T/panel-restored.out" "height=380 tabs=sh "
expect_terminal "$T/panel-restored.out" " maximized=false shown=380"
expect_terminal "$T/panel-max-menu.out" " maximized=true shown=$panel_max"
# The edge of a maximized panel, dragged down a hundred points: a height
# of its own again, where the pointer left it.
expect_terminal "$T/panel-max-dragged.out" "height=$panel_dragged tabs=sh "
expect_terminal "$T/panel-max-dragged.out" " maximized=false shown=$panel_dragged"
# Ctrl-Shift-`: a second terminal, with the keyboard; and with the panel
# hidden, a third, the panel showing again.
expect_terminal "$T/panel-second.out" "open=true focus=true height=$panel_dragged tabs=sh|sh "
expect "$T/panel-second.out" terminal_tabs "sh,*sh panes=- scrolled=no drag=-"
expect_terminal "$T/panel-hidden.out" "open=false focus=false height=$panel_dragged tabs=sh|sh "
expect_terminal "$T/panel-third.out" "open=true focus=true height=$panel_dragged tabs=sh|sh|sh "
expect "$T/panel-third.out" terminal_tabs "sh,sh,*sh panes=- scrolled=no drag=-"
expect_terminal "$T/panel-max-quit.out" " maximized=true shown=$panel_max"

# The next window: the panel showing, at its own height and not the
# maximized one it was quit at, with the three sessions and no fourth.
# Hidden there and quit, the window after that has it hidden, the
# sessions still held: Ctrl-` shows them, and starts none. In Agents mode
# Ctrl-Shift-` is a new terminal as well.
cat > "$T/panel-2.script" <<SCRIPT
wait 900
dump $T/panel-back.out
click @terminal.hide
wait 300
dump $T/panel-back-hidden.out
wait 1500
key 12 cmd q
wait 300
quit
SCRIPT
panel_run "$T/home/panel" "$T/panel-2.script" "$T/panel-2.err"
expect_terminal "$T/panel-back.out" "open=true focus=false height=$panel_dragged tabs=sh|sh|sh "
expect_terminal "$T/panel-back.out" " maximized=false shown=$panel_dragged"
expect "$T/panel-back.out" terminal_tabs "sh,sh,*sh panes=- scrolled=no drag=-"
expect_terminal "$T/panel-back-hidden.out" "open=false focus=false height=$panel_dragged tabs=sh|sh|sh "
cat > "$T/panel-3.script" <<SCRIPT
wait 900
dump $T/panel-kept-hidden.out
key 50 ctrl \`
wait 500
dump $T/panel-shown-again.out
key 0 cmd,shift A
wait 900
key 50 ctrl,shift ~
wait 700
wait 700
dump $T/panel-agents.out
quit
SCRIPT
panel_run "$T/home/panel" "$T/panel-3.script" "$T/panel-3.err"
expect_terminal "$T/panel-kept-hidden.out" "open=false focus=false height=$panel_dragged tabs=sh|sh|sh "
expect_terminal "$T/panel-kept-hidden.out" " maximized=false shown=0"
expect_terminal "$T/panel-shown-again.out" "open=true focus=true height=$panel_dragged tabs=sh|sh|sh "
expect_terminal "$T/panel-agents.out" "open=true focus=true height=$panel_dragged tabs=sh|sh|sh|sh "

# A session that says the panel was showing, at a height no window has,
# and no session held: the panel stays hidden, no shell is started, and
# the height is the tallest a drag gives in this window (the column's 684
# less the editor's 200).
printf 'terminal=1\nterminal_height=5000\n' \
    > "$T/home/panel-empty/Library/Application Support/crc/session"
cat > "$T/panel-4.script" <<SCRIPT
wait 900
dump $T/panel-empty.out
quit
SCRIPT
panel_run "$T/home/panel-empty" "$T/panel-4.script" "$T/panel-4.err"
expect_terminal "$T/panel-empty.out" "open=false focus=false height=484 tabs= "
expect_terminal "$T/panel-empty.out" " maximized=false shown=0"
