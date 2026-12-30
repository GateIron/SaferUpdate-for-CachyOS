<!--
SPDX-FileCopyrightText: 2026 GateIron, LLC
SPDX-License-Identifier: GPL-3.0-or-later
-->

# SaferUpdate for CachyOS

An update manager for Arch-based Linux distros, including CachyOS, designed to
support the fast continuous update cycle Arch distros are known for, while
preventing the occasional system-breaking updates that have historically come
with it. New kernels and graphics drivers wait until they have been out long
enough to collect reports and have no open report that they fail to boot. The
parts of the desktop that can only update together wait for a new series to
settle. Everything else updates as usual. An open report of a serious
problem, a graphics driver that drops the machine's card, and news that asks
for manual steps hold the update too.

An independent project, not made or endorsed by the CachyOS team.

## Installing

SaferUpdate is new and still in testing. Until it is in the AUR, this line
downloads the newest
[release](https://github.com/GateIron/SaferUpdate-for-CachyOS/releases) and
installs it:

```sh
cd "$(mktemp -d)" && curl -fLO https://github.com/GateIron/SaferUpdate-for-CachyOS/releases/latest/download/saferupdate.pkg.tar.zst && sudo pacman -U saferupdate.pkg.tar.zst
```

Its icon is in the system tray from the next sign-in. Updates install when
you ask, or every night once you turn that on in its window. SaferUpdate
updates itself first, then and whenever its window opens. To uninstall it:
`sudo pacman -Rns saferupdate`.

## Use

```
saferupdate check                 what an update would install now, and what waits
saferupdate update [--skip-wait]  install it; --skip-wait lets new packages in early
saferupdate schedule on [HH:MM]   update every night, at 03:00 unless given
saferupdate schedule off
saferupdate acknowledge           the news the plan shows is read and acted on
saferupdate approve [PACKAGE...]  install now what waits for your approval
saferupdate finish [--discard]    finish an update cut short, as each start does;
                                  --discard gives up on one that cannot be finished
```

A service, started when asked, does the work; polkit asks for an
administrator's password where it is needed. Every night it checks for
updates and ranks the mirrors, and once a month it tests them by day; to
stop either, mask its timer (`systemctl mask saferupdate-check.timer`,
`saferupdate-mirrors.timer`). Once a schedule is on, anyone signed in has
30 seconds to postpone the update when it starts. A night missed while the
machine was off is made up only once the last update is three days old.

The window lists every update with a box beside it: what is ready, checked;
what waits, by the risk in it; and what cannot install. Any that waits can
be checked too, and one that is ready left out. Install Validated installs
what is checked and ready, and Install Selected all that is checked, with an
administrator's password for one that waits. What an
update needs is checked with it. Packages that only work at one
version of each other are one choice: those built from one source, a pacman
group that updates at once, a kernel with its modules and the graphics driver
they fit. Where several versions of one update wait, they are listed together,
and checking one clears the others.

Validated means an update has passed SaferUpdate's checks. Kernels, graphics
drivers, core components, and AUR packages that are new here or have changed
maintainers have waited long enough for problems to be reported. No open
report says that a kernel or NVIDIA driver fails to boot, or that any package
has a serious problem. Most other updates have no waiting period. <ins>*Validated does not mean that an update is known
to be safe.*</ins>

While packages install, the window and the tray say to leave the
computer on until it finishes. An update cut short then, by a power cut
or the service killed, leaves a record of what it was installing in
`/var/lib/saferupdate/installing.json`, written before the first package
changes and removed after the last hook; an install that fails partway,
and so skips the hooks, keeps it too. It sits beside pacman's database,
so a snapshot put back puts back the record that goes with it. At the
next start `saferupdate-finish.service` finds it with nothing holding
pacman's lock, and sign-in waits, half an hour at most, while it installs
again from pacman's cache all that update was
installing, as the Arch wiki says to recover by hand: the hooks that
follow an install run with it, the boot images among them. A package
whose database entry libalpm was writing is taken as not installed, and
the files it left that no other package owns are written over, but for a
configuration file changed since, which stays, the package's beside it
as `.pacnew`, as pacman does. The
window and a notification then say what was finished. An update cut
short before it changed anything is only forgotten. Should what is
installed be at a version that update neither had nor installed, should
a package it needs have left pacman's cache, or should another program
hold pacman's lock, nothing is guessed: it is said plainly, and the
snapshot to start from in the boot menu is named, which
`sudo limine-snapper-restore` then keeps. One that cannot be finished is
tried again at the next start, and no update runs meanwhile; once the
system is set right by other means, `saferupdate finish --discard` lets
them run.

A repository's packages are built against one another, and one can need a
newer library than an update leaves installed without saying so. So
before anything installs, the programs and libraries downloaded are read,
and those of the packages that wait: when one would lack a library, a
symbol or the version of a language it is for, it waits with what it
needs, or that library waits with it, and the rest installs. What was
found is kept, so that the next plan knows it.

An installed package can be in the way of an upgrade: what installs
conflicts with it, and does not say it replaces it. pacman asks what to
do; SaferUpdate removes it, saying so in the plan and in the last run,
when it was installed only as a dependency, nothing needs it once the
update is done, and it holds nothing but libraries, what is built
against them, documentation and translations. So it does with one that
neither the repositories nor the AUR have any more and that needs what
the update replaces. When the machine may have a use for the package,
the upgrade waits, and the window says why; checking it there installs
it, which removes the package, with an administrator's password: it was
installed for itself, it holds any other file (a program, a plugin, a
font, a service), another package can use it, a package built elsewhere
may link to it, or pacman's configuration keeps it (`HoldPkg`,
`IgnorePkg`). One that is still needed stays, and the upgrade waits.

Packages from the AUR update after the rest, and only once it has
installed. Each is cloned from the AUR's git, over https, and built by
makepkg as `saferupdate-build`, a system account the package makes that
signs nobody in and has no rights to install or to use sudo, so that a
build never runs with superuser rights. Each build
starts in an empty directory of its own, with its own home and keyring.
It runs in a systemd sandbox that hides `/home`, the system bus and other
processes, gives it its own `/tmp`, keeps the rest of the system
read-only, takes every capability, and limits its memory, its processes
and its time (`[aur]` in the rules). systemd cannot limit the disk it
writes, which it shares with `/var`. What it needs from the repositories installs
first, with the rest of the update, and what only building needed, from
the repositories or the AUR, is removed after, as pamac does. The service then checks that each package built is the name
and version planned and installs it through libalpm, as it installs the
rest. A key a source is signed with is fetched from the keyservers by its
full fingerprint, as paru does; any other kind of key fails the build.
A build whose `.SRCINFO` does not agree with its PKGBUILD waits.

To show how much an update downloads, a check reads its `.SRCINFO` and asks
the server of each source it names, over https, how large the file is: once
for each build, as the same account in the same sandbox.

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
it says so, or is warned of; so is one built again that still needs it.

What an update needs that no repository has comes from the AUR, and in
turn what that needs, each built before what needs it and installed as a
dependency. A name no AUR package has is looked for among what AUR
packages provide. When several provide it, the one most voted for is
taken, then the most popular, then the first by name, and why it waits
names the others: to have one of those instead, install it, and the next
check finds the name provided. No more than 50 packages new to
the machine are taken in one update, and no chain longer than 10; past
either, what needs the rest waits, with a warning. Should the AUR not
answer partway, what needed it waits for the next check.

Malware has reached the AUR as an orphaned package adopted by a new
account, or as a new package that looks ordinary, and has usually been
found and removed within days. So a package new to the machine, and one
whose maintainer or co-maintainers have changed since the version
installed, or that no one maintains, waits 14 days (`wait_days` under
`[aur]` in the rules) from when that was first seen, and everything else
installs. It then installs by itself if the AUR still has it, it is not
flagged there, and it has not changed hands again, which starts its wait
afresh; one the AUR deleted meanwhile never installs. A maintainer can
clear the flag on their own package, so it is only a hint: the wait, and
the AUR deleting what it finds, are the defence. Its build waits as
long from when it was pushed, and for 90 days after (`probation_days`)
so does each new build, so that an account that took a package over
cannot wait out the first wait and push its payload after. The window says the
day each wait ends, and checking one there installs it sooner, asking each
time for an administrator's password, as `saferupdate approve` does.
`saferupdate update --skip-wait` does not: it gives up a guard against updates
that break, this one against what a build may do. An approval holds for the version and
reason shown: should either change, it is asked again. The AUR keeps no
history of its maintainers,
so SaferUpdate keeps its own, in `/var/lib/saferupdate/aur-maintainers.json`:
each package's maintainers as first seen, and as of each update, and
since when each change and each new package has waited. A package first
seen, at the first check or after the record was deleted, may have just
changed hands, so it is on probation from then; its build installs if it
was pushed longer ago than the wait. Should the record not be read, every
package waits afresh, with a warning, rather than none.

Until they are on the AUR, GateIron's own packages (`[gateiron]` in the
rules; SaferUpdate and Logout Screen Plus) update from their newest release on
GitHub, found by where `releases/latest/download/` redirects rather than
through GitHub's API. A release installs only when it is newer, holds the
package it names, and has a detached signature (`<file>.sig` beside it) by
a key the rules give. gpgv checks it against those keys alone, so they
vouch for these packages and nothing else, where a key added to pacman's
keyring would vouch for any. A key stops counting when it expires, or once
its revocation certificate is in the rules. pacman then loads the file as
`pacman -U` does; where `LocalFileSigLevel` accepts only packages signed by
a key in pacman's own keyring, the release waits instead. A release that
runs on what is installed installs whatever else waits; one that needs more
installs with it, in the same transaction. SaferUpdate's own installs alone
before anything else, with no password asked of whoever is at the computer,
and the new build does the rest, its window open again if it was. It installs
with the rest instead where it needs more than is installed. The rules ship GateIron's release
key (fingerprint `A4AF 4B18 3171 151D CACE CD64 ABAD 5DE9 E09E 9D42`,
until 2029-12-25); should a configuration give none, these packages
wait, and nothing is downloaded.

A wait counts from when the update reached the repository it comes from, as
that repository's database dates it, or, should it give no date, from when
this machine first saw it. It ends as the day it ends on begins, local time,
which is the day the window shows.

Each night the kernels and graphics drivers that wait are downloaded to
`/var/cache/saferupdate/kept`, so that each version installs as its own wait
ends, however many newer ones have come out since. Once a version installs, the
older ones are deleted. A version its packagers built again, `7.4.0-2` after
`7.4.0-1`, takes over the wait of the build before it, and is itself out for 7
days at least; the build before it no longer installs, unless the new one was
made for another version of the graphics driver.

Arch's and CachyOS's trackers are read for every package. An update with an
open report of a serious problem in its version waits until the report closes
or Arch builds the package again with a fix. The version after a reported one
waits until it has been out for 7 days. A report counts for 60 days.

A kernel or graphics driver that fixes a security flaw Arch rates high or
critical waits 7 days in place of 14. An update that fixes a flaw in CISA's
catalog of those used in attacks installs at once, and the window says so. A
report of a problem in that build holds either one.

## Configuration

The shipped rules are built into the program;
`/usr/share/doc/saferupdate/rules.toml` is a copy to read, which says what
each one waits for and why. To change one, set only that key in
`/etc/saferupdate.conf`, under the same table; a list given there replaces
the shipped one whole. A key the rules do not know is ignored, with a
warning in each plan. While the file holds a value the rules refuse, or a key
twice, updates and checks are paused, and the window, the tray, the command and
the last run say which and why; the window offers to revert to the shipped
settings, which keeps the file as `saferupdate.conf.old`. The file is read again
at each call, so the next check after it is put right runs.

## Releasing

The version is `version` in `Cargo.toml`, 0.x until 1.0.

1. Set the version there and in `ci/aur/` (`pkgver` in `PKGBUILD`, and
   `.SRCINFO`), commit, and once CI is green, tag that commit `v<version>`
   and push the tag. The Release workflow fails unless the tag names the
   version, builds and checks the package in a clean Arch container, signs
   it with GateIron's release key, and drafts a release with it as
   `saferupdate.pkg.tar.zst`.
2. Read the draft over and publish it:
   `gh release edit v<version> --draft=false`.
3. For the AUR, in `ci/aur/`: run `updpkgsums` (pacman-contrib) and
   `makepkg --printsrcinfo > .SRCINFO`, and commit. Copy `PKGBUILD`, `.SRCINFO` and `LICENSE` from there into a
   clone of `ssh://aur@aur.archlinux.org/saferupdate.git`, commit, and push
   to master; the first push makes the package. CI builds that PKGBUILD
   from every commit, so it is checked before it is published.

## AI Statement

I use AI where it makes sense, directing it to avoid common AI issues and fixing any that remain.

## License

GNU General Public License, version 3 or (at your option) any later version.
See [LICENSE](LICENSE).

<sub>Copyright © 2026 [GateIron, LLC](https://gateiron.com)</sub>
