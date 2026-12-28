#!/bin/sh
# SPDX-FileCopyrightText: 2026 GateIron, LLC
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the AUR's package, ci/aur/PKGBUILD, from this checkout's last
# commit as an unprivileged user, as makepkg requires, and checks it:
# .SRCINFO is the PKGBUILD's, namcap finds nothing, it installs, its
# programs run, its units are valid, and it removes cleanly. With OUTPUT,
# the package is copied there. Run as root in a clean Arch container with
# base-devel, git, namcap and the build dependencies installed.
set -eu
if [ ! -e /run/.containerenv ] && [ ! -e /.dockerenv ]; then
    echo "check-package.sh adds a user and installs and removes packages: run it in a container" >&2
    exit 1
fi
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)

id builder >/dev/null 2>&1 || useradd -m builder
work=$(runuser -u builder -- mktemp -d)
cp "$here/aur/PKGBUILD" "$work/"
chown builder: "$work/PKGBUILD"
srcinfo=$(cd "$work" && runuser -u builder -- makepkg --printsrcinfo)
if [ "$srcinfo" != "$(cat "$here/aur/.SRCINFO")" ]; then
    echo "ci/aur/.SRCINFO is not the PKGBUILD's: run makepkg --printsrcinfo > .SRCINFO there"
    exit 1
fi

# The PKGBUILD names the last release. It builds this commit instead from
# the tarball GitHub would make of it, which makepkg finds already there.
version=$(sed -n 's/^version = "\([^"]*\)"$/\1/p' "$repo/Cargo.toml")
tarball="$work/saferupdate-$version.tar.gz"
git -C "$repo" archive --format=tar.gz --prefix="SaferUpdate-for-CachyOS-$version/" -o "$tarball" HEAD
sum=$(sha256sum "$tarball" | cut -d ' ' -f 1)
sed -i -e "s/^pkgver=.*/pkgver=$version/" -e "s/^sha256sums=.*/sha256sums=('$sum')/" "$work/PKGBUILD"
chown -R builder: "$work"
(cd "$work" && runuser -u builder -- env HOME=/home/builder makepkg --noconfirm)

# The package itself, not the debug symbols makepkg splits off.
package=$(ls "$work"/saferupdate-[0-9]*.pkg.tar.zst)

# A Rust program names the dynamic loader among its libraries, and namcap
# counts the loader as a library it does not use. The service asks polkit
# over D-Bus, and the window takes the desktop's style by name at run
# time, and runs gpgv by its path, and git and base-devel to build updates
# from the AUR, none of which namcap can see.
findings=$(namcap "$work/PKGBUILD" "$package" |
    grep -vF -e "Unused shared library '/usr/lib64/ld-linux-x86-64.so.2'" \
        -e "Dependency included, but may not be needed ('base-devel')" \
        -e "Dependency included, but may not be needed ('git')" \
        -e "Dependency included, but may not be needed ('gnupg')" \
        -e "Dependency included, but may not be needed ('polkit')" \
        -e "Dependency included, but may not be needed ('qqc2-desktop-style')" || true)
if [ -n "$findings" ]; then
    echo "namcap:"
    echo "$findings"
    exit 1
fi

pacman -U --noconfirm "$package"
saferupdate --version
/usr/lib/saferupdate/saferupdated --version
test -x /usr/bin/saferupdate-tray
test -f /usr/share/applications/com.gateiron.saferupdate-tray.desktop
test -f /usr/share/metainfo/com.gateiron.saferupdate-tray.metainfo.xml
test -f /etc/xdg/autostart/com.gateiron.saferupdate-tray.desktop
test -f /usr/share/knotifications6/saferupdate-tray.notifyrc
test -f /usr/share/dbus-1/interfaces/com.gateiron.SaferUpdate1.xml
# Not on the disk: the container's pacman leaves documentation out.
bsdtar -tf "$package" | grep -qx usr/share/doc/saferupdate/rules.toml
# Up to 0.8.6 the service reads its rules here, and would read these, which it
# does not understand, just after it installs this package.
test ! -e /usr/share/saferupdate/rules.toml
test -f /usr/share/dbus-1/system-services/com.gateiron.SaferUpdate1.service
test -f /usr/share/dbus-1/system.d/com.gateiron.SaferUpdate1.conf
test -f /usr/share/polkit-1/actions/com.gateiron.saferupdate.policy
# pacman's hook makes the build account as the package installs.
getent passwd saferupdate-build | grep -q ':/usr/bin/nologin$'
if id -nG saferupdate-build | grep -qw -e wheel -e root; then exit 1; fi
test -e /usr/lib/systemd/system/timers.target.wants/saferupdate-check.timer
test -e /usr/lib/systemd/system/timers.target.wants/saferupdate-mirrors.timer
test -e /usr/lib/systemd/system/multi-user.target.wants/saferupdate-finish.service
systemd-analyze verify --man=no /usr/lib/systemd/system/saferupdated.service \
    /usr/lib/systemd/system/saferupdate-*.service /usr/lib/systemd/system/saferupdate-*.timer

pacman -R --noconfirm saferupdate
test ! -e /usr/lib/saferupdate
test ! -e /usr/bin/saferupdate-tray
test ! -e /etc/xdg/autostart/com.gateiron.saferupdate-tray.desktop
test ! -e /usr/lib/systemd/system/saferupdated.service
test ! -e /usr/lib/systemd/system/timers.target.wants/saferupdate-check.timer
test ! -e /usr/lib/systemd/system/multi-user.target.wants/saferupdate-finish.service
test ! -e /usr/share/polkit-1/actions/com.gateiron.saferupdate.policy
test ! -e /usr/lib/sysusers.d/saferupdate.conf

echo "package checked: $(basename "$package")"
if [ $# -gt 0 ]; then
    cp "$package" "$1"
fi
