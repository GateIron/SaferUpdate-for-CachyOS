#!/bin/sh
# SPDX-FileCopyrightText: 2027 GateIron, LLC
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs the tests of each tier named, as in: sh ci/test.sh 1 2
#
#   1  what normal work on the program could break: every release
#   2  what is very unlikely to break, but could: every week
#   3  what has no reasonable way to break by accident: before a milestone,
#      such as 1.0
#
# A test is in tier 1 unless it is in a Rust module named tier2 or tier3, or is
# a window test with that label. The window is built in build/, or BUILD_DIR.
# As root in a throwaway container, the tests that install packages run too.
set -eu
cd "$(dirname "$0")/.."

installs=
if [ "$(id -u)" = 0 ] && { [ -e /run/.containerenv ] || [ -e /.dockerenv ]; }; then
    installs=--include-ignored
fi

# run_rust FILTER...
run_rust() {
    cargo test --workspace --locked -- ${installs:+"$installs"} "$@"
}

# run_window LOCALE SELECTION...
run_window() {
    locale=$1
    shift
    LC_ALL=$locale ctest --test-dir "${BUILD_DIR:-build}" -j "$(nproc)" --output-on-failure --no-tests=error "$@"
}

for tier; do
    case $tier in
    1)
        run_rust --skip tier2:: --skip tier3::
        run_window en_US.UTF-8 -LE tier
        ;;
    2)
        run_rust tier2::
        run_window en_US.UTF-8 -L tier2
        run_window C -LE tier
        ;;
    3)
        run_rust tier3::
        run_window en_US.UTF-8 -L tier3 --no-tests=ignore
        ;;
    *)
        echo "there is no tier $tier: 1, 2 or 3" >&2
        exit 2
        ;;
    esac
done
