#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PP_BINARY=${PP_BINARY:-"${CARGO_TARGET_DIR:-target}/release/printpartner-next"}
export PP_SLICER_BINARY=${PP_SLICER_BINARY:-"${CARGO_TARGET_DIR:-target}/release/pp-slicer"}
test -x "$PP_BINARY"
if [[ -n ${PP_EVIDENCE:-} ]]; then mkdir -p "$PP_EVIDENCE"; fi
for scenario in browser planning quantity parts-list objects brief revisions restore legacy folders making presets devices farm discovery setup workshop daily operations cameras signals recognition filename profiles services matches assistant desktop notes screens connectivity; do
    echo "Running $scenario"
    node "tests/$scenario.cjs"
done
PP_TEST_CONNECTED=1 node tests/desktop.cjs
if [[ $(uname -s) == Linux ]]; then PP_TEST_LIFECYCLE=1 node tests/desktop.cjs; fi
if [[ -n ${PP_PREVIOUS_BINARY:-} ]]; then
    node tests/upgrade.cjs
else
    echo 'SKIP upgrade. Set PP_PREVIOUS_BINARY to the previous released binary.'
fi
if [[ -n ${PP_CAD_PREFIX:-} ]]; then
    PP_NEXT_CAD="$PP_CAD_PREFIX" node tests/cad.cjs
else
    echo 'SKIP STEP meshing. Set PP_CAD_PREFIX to an Open CASCADE prefix.'
fi
if [[ -n ${PP_PRUSA:-} ]]; then
    PP_TEST_ADAPTER=1 node tests/slicing.cjs
else
    echo 'SKIP slicing. Set PP_PRUSA to a PrusaSlicer executable.'
fi
