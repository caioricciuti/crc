# Sourced by scripts/selftest.sh, which sets up $T, $BIN, $fail and the
# expect helpers; run it alone with scripts/selftest.sh html-typing.

# ---- typing a small page ---------------------------------------------------
# A `>` that completes an opening tag brings its closing tag, Return between
# the two opens an indented line, a void element and a self-closing tag get
# nothing, an apostrophe is not paired, Tab and Return indent by the same two
# spaces, Cmd-/ wraps the line in a comment and takes it off again, and `</`
# ends the tag that is still open.
mkdir -p "$T/htmltyping"
printf '<body>\n' > "$T/htmltyping/index.html"
cat > "$T/htmltyping.script" <<SCRIPT
wait 300
key 125 cmd
text <main>
dump $T/htmltyping-tag.out
key 36
dump $T/htmltyping-split.out
text <h1 class="top">Seeds
key 124 cmd
key 36
text <br>
key 36
text <p>'tis
key 124 cmd
key 36
key 48
text <img src="a.png" />
dump $T/htmltyping-page.out
key 44 cmd /
dump $T/htmltyping-comment.out
key 44 cmd /
key 125 cmd
key 36
text </
dump $T/htmltyping.out
quit
SCRIPT
CRC_SELFTEST="$T/htmltyping.script" "$BIN" "$T/htmltyping/index.html" 2> "$T/htmltyping.err" || {
    echo "FAIL: the app died playing the html typing script (exit $?)"
    fail=1
}
expect_line "$T/htmltyping-tag.out" 2 "<main></main>"
expect "$T/htmltyping-tag.out" cursor "2:7"
expect_line "$T/htmltyping-split.out" 2 "<main>"
expect_line "$T/htmltyping-split.out" 3 "  "
expect_line "$T/htmltyping-split.out" 4 "</main>"
expect "$T/htmltyping-split.out" cursor "3:3"
expect_line "$T/htmltyping-page.out" 6 '    <img src="a.png" />'
expect_line "$T/htmltyping-comment.out" 6 '    <!-- <img src="a.png" /> -->'
expect_line "$T/htmltyping.out" 1 "<body>"
expect_line "$T/htmltyping.out" 2 "<main>"
expect_line "$T/htmltyping.out" 3 '  <h1 class="top">Seeds</h1>'
expect_line "$T/htmltyping.out" 4 "  <br>"
expect_line "$T/htmltyping.out" 5 "  <p>'tis</p>"
expect_line "$T/htmltyping.out" 6 '    <img src="a.png" />'
expect_line "$T/htmltyping.out" 7 "</main>"
expect_line "$T/htmltyping.out" 8 "</body>"
expect "$T/htmltyping.out" cursor "8:8"
