#!/bin/sh
# SPDX-FileCopyrightText: 2026 GateIron, LLC
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the package from this checkout's last commit as an unprivileged
# user, as makepkg requires, and checks it: namcap finds nothing, it
# installs, its programs run, and it removes cleanly. Run as root in a
# clean Arch container with base-devel, git, namcap and the build
# dependencies installed.
set -eu
if [ ! -e /run/.containerenv ] && [ ! -e /.dockerenv ]; then
    echo "check-package.sh adds a user and installs and removes packages: run it in a container" >&2
    exit 1
fi
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)

id builder >/dev/null 2>&1 || useradd -m builder
work=$(runuser -u builder -- mktemp -d)
cp "$here/PKGBUILD" "$work/"
git -C "$repo" archive --format=tar --prefix=saferupdate/ -o "$work/saferupdate.tar" HEAD
chown -R builder: "$work"
(cd "$work" && runuser -u builder -- env HOME=/home/builder makepkg --noconfirm)

# The package itself, not the debug symbols makepkg splits off.
package=$(ls "$work"/saferupdate-[0-9]*.pkg.tar.zst)

# A Rust program names the dynamic loader among its libraries, and namcap
# counts the loader as a library it does not use.
findings=$(namcap "$work/PKGBUILD" "$package" |
    grep -vF "Unused shared library '/usr/lib64/ld-linux-x86-64.so.2'" || true)
if [ -n "$findings" ]; then
    echo "namcap:"
    echo "$findings"
    exit 1
fi

pacman -U --noconfirm "$package"
saferupdate --version
/usr/lib/saferupdate/saferupdated --version
test -x /usr/bin/saferupdate-tray
test -f /usr/share/dbus-1/interfaces/com.gateiron.SaferUpdate1.xml
test -f /usr/share/saferupdate/rules.toml

pacman -R --noconfirm saferupdate
test ! -e /usr/lib/saferupdate
test ! -e /usr/bin/saferupdate-tray
test ! -e /usr/share/saferupdate

echo "package checked: $(basename "$package")"
