<!--
SPDX-FileCopyrightText: 2026 GateIron, LLC
SPDX-License-Identifier: GPL-3.0-or-later
-->

# SaferUpdate for CachyOS

Keeps CachyOS updating without installing the update that stops it from
starting. New kernels and graphics drivers wait until they have been out long
enough to collect reports and have no open report that they fail to boot. The
parts of the desktop that can only update together wait for a new series to
settle. Everything else updates as usual. A graphics driver that drops
the machine's card, and news that asks for manual steps, hold the update
too.

An independent project, not made or endorsed by the CachyOS team.

Not yet released.

## Use

```
saferupdate check                 what an update would install now, and what waits
saferupdate update [--skip-wait]  install it; --skip-wait lets new packages in early
saferupdate schedule on [HH:MM]   update every night, at 03:00 unless given
saferupdate schedule off
saferupdate acknowledge           the news the plan shows is read and acted on
saferupdate accept PACKAGE...     the new maintainers of these AUR packages are reviewed
```

A service, started when asked, does the work; polkit asks for an
administrator's password where it is needed. Every night it checks for
updates and ranks the mirrors, and once a month it tests them by day; to
stop either, mask its timer (`systemctl mask saferupdate-check.timer`,
`saferupdate-mirrors.timer`). Once a schedule is on, anyone signed in has
30 seconds to postpone the update when it starts. A night missed while the
machine was off is made up only once the last update is three days old.

Packages from the AUR update after the rest, and only once it has
installed. Each is cloned from the AUR's git, over https, and built by
makepkg as `saferupdate-build`, a system account the package makes that
signs nobody in and has no rights to install or to use sudo. Each build
starts in an empty directory of its own, with its own home and keyring.
It runs in a systemd sandbox that hides `/home`, the system bus and other
processes, gives it its own `/tmp`, keeps the rest of the system
read-only, takes every capability, and limits its memory, its processes
and its time (`[aur]` in the rules). systemd cannot limit the disk it
writes, which it shares with `/var`. What it needs from the repositories installs
first, with the rest of the update, and what only building needed is
removed after. The service then checks that each package built is the name
and version planned and installs it through libalpm, as it installs the
rest. A key a source is signed with is fetched from the keyservers by its
full fingerprint, as paru does; any other kind of key fails the build.
A build whose `.SRCINFO` does not agree with its PKGBUILD waits.

This guards your account and the system against a PKGBUILD while it
builds. It does not review what it builds, and what it builds installs as
root: a malicious package is malicious whoever builds it. So nothing
installs whose AUR build changed since it was planned, and what changed in
each build since the last one, read before any of the build's own code
runs, is kept in `/var/lib/saferupdate/aur/` and listed with the last run
for you to review. devtools' clean chroot, which
paru offers with `--chroot`, would also keep a build from what else is
installed, at the cost of a second system to keep up to date; it protects
nothing more.

A package is built again when a library the update installs drops the
soname it needs, when a library it links is already gone, or when it
installs into the directory of a Python, Perl or Ruby version no longer
installed. One the AUR cannot build waits with the library it needs, if
it says so, or is warned of; so is one built again that still needs it. An update that needs another package from the
AUR not installed waits for you to install that one by hand.

An AUR package whose maintainer or co-maintainers have changed since the
version installed, or that no one maintains, waits for you to review it,
then accept the change (`saferupdate accept <package>`, or Accept in the
window) or update it by hand. The AUR keeps no history of its maintainers,
so SaferUpdate keeps its own, in `/var/lib/saferupdate/aur-maintainers.json`:
each package's maintainers as first seen, and as of each update. A change
made before a package was first seen goes unnoticed.

## Configuration

The rules ship in `/usr/share/saferupdate/rules.toml`, which says what each
one waits for and why. To change one, set only that key in
`/etc/saferupdate.conf`, under the same table; a list given there replaces
the shipped one whole. A key the rules do not know is an error, not ignored.
Without the shipped file, as when run from the source tree, the rules built
into the program apply.

## AI Statement

I use AI where it makes sense, directing it to avoid common AI issues and fixing any that remain.

## License

GNU General Public License, version 3 or (at your option) any later version.
See [LICENSE](LICENSE).

<sub>Copyright © 2026 [GateIron, LLC](https://gateiron.com)</sub>
