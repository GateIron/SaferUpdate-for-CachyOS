#!/bin/sh
# SPDX-FileCopyrightText: 2026 GateIron, LLC
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Fails unless TAG names the version in Cargo.toml, as v0.1.0 names 0.1.0: a
# tag left on a commit that still names the last version would release the
# old version under the new number.
set -eu
if [ $# -ne 1 ]; then
    echo "usage: check-tag.sh TAG" >&2
    exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' "$here/../Cargo.toml")
if [ "$1" != "v$version" ]; then
    echo "::error::The tag is $1, but Cargo.toml's version is $version"
    exit 1
fi
