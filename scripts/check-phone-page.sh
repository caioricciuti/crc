#!/bin/sh
# The page crc serves to a phone, src/phone/page.html, is built from
# web/phone and committed, so that building crc needs no Node. This fails
# when the committed page is not what the sources build.
#
# The packages must already be there: this installs nothing. Without them
# it says so and leaves, with 0, since most work on crc never touches the
# page.
set -eu
cd "$(dirname "$0")/../web/phone"

if [ ! -x node_modules/.bin/vite ]; then
    echo "check-phone-page: web/phone/node_modules is not there, not checked"
    exit 0
fi

before=$(shasum -a 256 ../../src/phone/page.html | cut -d' ' -f1)
node_modules/.bin/svelte-check --tsconfig ./tsconfig.json >/dev/null
node_modules/.bin/vite build >/dev/null 2>&1
node inline.mjs >/dev/null
after=$(shasum -a 256 ../../src/phone/page.html | cut -d' ' -f1)

if [ "$before" != "$after" ]; then
    echo "check-phone-page: src/phone/page.html was stale and has been rebuilt; commit it"
    exit 1
fi
echo "check-phone-page: the committed page is what web/phone builds"
