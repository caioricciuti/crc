# Sourced by scripts/selftest.sh, which sets up $T, $BIN, $fail and the
# expect helpers; run it alone with scripts/selftest.sh completion-html-css.

# ---- completion in HTML and CSS, which have no server ----------------------
# An empty page: `<bu` offers the element, Tab takes it, and the `>` typed
# after it brings one closing tag, not two. An attribute comes with its
# quotes and the caret between them, where the values of `type` are offered.
mkdir -p "$T/dictproj"
: > "$T/dictproj/index.html"
printf 'main {\n  \n}\n' > "$T/dictproj/garden.css"
cat > "$T/dict-html.script" <<SCRIPT
wait 800
wait 800
text <bu
wait 300
wait 300
dump $T/dict-element.out
key 48
wait 200
dump $T/dict-element-accepted.out
text >
dump $T/dict-element-closed.out
key 124 cmd
key 36
text <input ty
wait 300
wait 300
dump $T/dict-attribute.out
key 48
wait 300
wait 300
dump $T/dict-attribute-accepted.out
text ch
wait 300
wait 300
key 48
wait 200
dump $T/dict-value-accepted.out
quit
SCRIPT
CRC_SELFTEST="$T/dict-html.script" "$BIN" "$T/dictproj/index.html" 2> "$T/dict-html.err" || {
    echo "FAIL: the app died playing the html completion script (exit $?)"
    fail=1
}
grep -q '^completion: button\(|\|$\)' "$T/dict-element.out" \
    || failed "dict-element.out: $(grep '^completion:' "$T/dict-element.out")"
expect "$T/dict-element.out" completion_why "HTML element"
expect_line "$T/dict-element-accepted.out" 1 "<button"
expect "$T/dict-element-accepted.out" completion ""
expect_line "$T/dict-element-closed.out" 1 "<button></button>"
expect "$T/dict-element-closed.out" cursor "1:9"
expect "$T/dict-attribute.out" completion "type"
expect "$T/dict-attribute.out" completion_why "attribute of <input>"
expect_line "$T/dict-attribute-accepted.out" 2 '<input type=""'
expect "$T/dict-attribute-accepted.out" cursor "2:14"
grep -q '^completion: .*checkbox' "$T/dict-attribute-accepted.out" \
    || failed "dict-attribute-accepted.out: $(grep '^completion:' "$T/dict-attribute-accepted.out")"
# `button` leads them: it was picked a moment ago, as the element.
grep -q '^completion_why: .*value of type$' "$T/dict-attribute-accepted.out" \
    || failed "dict-attribute-accepted.out: $(grep '^completion_why:' "$T/dict-attribute-accepted.out")"
expect_line "$T/dict-value-accepted.out" 1 "<button></button>"
expect_line "$T/dict-value-accepted.out" 2 '<input type="checkbox"'

# A rule in a stylesheet: the property comes with its colon, and its
# keywords follow.
cat > "$T/dict-css.script" <<SCRIPT
wait 800
wait 800
key 125
key 124 cmd
text dis
wait 300
wait 300
dump $T/dict-property.out
key 48
wait 300
wait 300
dump $T/dict-property-accepted.out
text fl
wait 300
wait 300
key 48
wait 200
dump $T/dict-keyword-accepted.out
quit
SCRIPT
CRC_SELFTEST="$T/dict-css.script" "$BIN" "$T/dictproj/garden.css" 2> "$T/dict-css.err" || {
    echo "FAIL: the app died playing the css completion script (exit $?)"
    fail=1
}
expect "$T/dict-property.out" completion "display"
expect "$T/dict-property.out" completion_why "CSS property"
expect_line "$T/dict-property-accepted.out" 2 "  display: "
grep -q '^completion: .*inline-flex' "$T/dict-property-accepted.out" \
    || failed "dict-property-accepted.out: $(grep '^completion:' "$T/dict-property-accepted.out")"
expect_line "$T/dict-keyword-accepted.out" 2 "  display: flex"
expect_line "$T/dict-keyword-accepted.out" 3 "}"
