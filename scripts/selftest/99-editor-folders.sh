# The project menu works on a direct launch into Editor, before any Git
# scan. Two workspaces on the same folder get one entry.
ef_home="$T/home/editor-folders"
ef_agents="$ef_home/Library/Application Support/crc/agents"
mkdir -p "$ef_agents" "$T/ef/garden" "$T/ef/notes"
printf 'draft\n' > "$T/ef/garden/seed.txt"
printf 'notes\n' > "$T/ef/notes/plan.md"
printf 'first\t%s/ef/garden\nsecond\t%s/ef/garden\nideas\t%s/ef/notes\n' "$T" "$T" "$T" > "$ef_agents/workspaces"
cat > "$T/editor-folders.script" <<SCRIPT
wait 500
text unsaved
menuat @toolbar.project 0.5 0.5
dump $T/editor-menu.out
project-folder 2
wait 600
dump $T/editor-picked.out
quit
SCRIPT
HOME="$ef_home" CRC_SELFTEST="$T/editor-folders.script" "$BIN" "$T/ef/garden/seed.txt" 2> "$T/editor-folders.err"
grep -q '^message: menu: .*garden|notes|New File' "$T/editor-menu.out" || failed "Missing Agents folders in the project menu"
grep -q '^tree_rows: .*plan.md' "$T/editor-picked.out" || failed "Explorer did not switch folders"
grep -q '^agents: off .* selected=ideas ' "$T/editor-picked.out" || failed "Agents did not follow the project menu"
expect_line "$T/editor-picked.out" 1 "unsaveddraft"
