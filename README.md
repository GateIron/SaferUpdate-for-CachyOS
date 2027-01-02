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
saferupdate acknowledge [--allow | --update]
                                  show the news that holds updates and ask what
                                  to do; --allow lets them install on the next
                                  automatic update, --update now
saferupdate approve [PACKAGE...]  install now what is held for your approval
saferupdate finish [--discard]    finish an update cut short, as each start does;
                                  --discard gives up on one that cannot be finished
```

A service does the work and asks for an administrator's password where one is
needed. Every night it checks for updates and ranks the mirrors, and once a
month it tests them by day. To stop either, mask its timer
(`systemctl mask saferupdate-check.timer`, `saferupdate-mirrors.timer`).

When a scheduled update starts, anyone signed in has 30 seconds to postpone
it. A night missed while the machine was off is made up once the last update
is three days old.

### Choosing What Installs

The window lists every update with a box beside it: what is ready, checked;
what waits, by the risk in it; and what cannot install. Install Validated
installs what is checked and ready. Install Selected installs all that is
checked, with an administrator's password for an update that waits.

What an update needs is checked with it. Packages that only work at one
version of each other are one choice: those built from one source, a pacman
group that updates at once, a kernel with its modules and the graphics driver
they fit. Where several versions of one update wait, they are listed together,
and checking one clears the others.

An update that needs something several packages provide waits for you to choose
one. The window lists them, and the button beside each installs it with the
update.

Two kinds of update have an Install Anyway button instead of a box: one that
pacman's configuration ignores, and a kernel, driver or bootloader reported not
to start. It installs that version once, after a warning and an administrator's
password.

When an update has a file that belongs to another package, both wait and the
rest installs. The window asks which of the two to remove, and removes neither
until you choose.

### Validated

Validated means an update has passed SaferUpdate's checks. Kernels, graphics
drivers, core components, and AUR packages that are new here or have changed
maintainers have waited long enough for problems to be reported. No open
report says that a kernel or NVIDIA driver fails to boot, or that any package
has a serious problem. Most other updates have no waiting period. <ins>*Validated does not mean that an update is known
to be safe.*</ins>

## How Long Updates Wait

- **A kernel or NVIDIA driver:** 14 days, or 7 when it fixes a security flaw
  Arch rates high or critical.
- **A new series of the desktop (KDE, Qt, Mesa), a bootloader or the system's
  foundation (glibc, systemd, mkinitcpio):** 7 days, and 1 day for any other
  new build of them.
- **An AUR package that is new here, has a new maintainer, or has none:** 14
  days. Each new build waits as long, for 90 days after a change of maintainer
  or after SaferUpdate first sees the package. A build pushed after that first
  sight does not wait if its one maintainer has made every change for 90 days
  already.
- **An update with an open report of a serious problem:** until Arch builds the
  package again with a fix, or 7 days after the report closes. The version after
  a reported one waits until it has been out for 7 days. A build CachyOS made
  itself before Arch closed the report waits 7 days more. A report about
  firmware counts on computers that may load it.
- **A package that replaces an installed one:** as long as the one it replaces
  would.
- **What Arch's news asks for manual steps with, and everything while CachyOS's
  asks for some:** until `saferupdate acknowledge`.
- **Any other update:** no wait.

A fix for a flaw in CISA's catalog of those used in attacks installs at once,
unless a problem is reported in that build.

The window's How Long Updates Wait page changes these waits, up to 60 days
each, and its Revert to Defaults button puts back the recommended ones. An
update with an open report of a serious problem waits whatever they are, and a
security fix never waits longer than another kernel or driver.

A wait counts from when the update reached its repository, or for an AUR
package from when the change was first seen and its build was pushed, whichever
is later. It lasts that many days to the second, and the window shows when it
ends.

Kernels, the module packages made for them and NVIDIA drivers that wait are
downloaded each night to `/var/cache/saferupdate/kept`, so that each version
installs as its own wait ends, however many newer ones have come out since. Once
a version installs, the older ones are deleted. A version its packagers built
again, `7.4.0-2` after `7.4.0-1`, takes over the wait of the build before it, and
is itself out for 7 days at least; the build before it no longer installs, unless
the new one was made for another version of the graphics driver or the kernel.

A kernel installs only with the builds of `nvidia-open`, `r8168` and the like
whose modules are for it, once those, the driver they need and its 32-bit
libraries have waited too. One that installs at once for a flaw used in attacks
brings the builds made for it. A downloaded file that is damaged is deleted, and
what installs only with it stays. A kernel that an AUR package has a module for
installs in its newest version only.

Arch's and CachyOS's trackers are read for every package. A report counts for
60 days.

Before anything installs, the programs and libraries downloaded are read. One
that would lack a library, a symbol or a language version it is built for
waits with what it needs, and the rest installs.

## Packages in the Way

An installed package can conflict with an upgrade that does not say it
replaces it, or need what the update replaces when no repository nor the AUR
has it any more. SaferUpdate removes the package, and says so, when it was
installed only as a dependency, no other package needs it, can use it or may
link to it, pacman's configuration does not keep it (`HoldPkg`, `IgnorePkg`,
`IgnoreGroup`), and it holds only libraries, what is built against them,
documentation and translations.

Otherwise the upgrade waits, and the window says why. Checking it there
installs it and removes the package, unless something still needs the package or
the computer runs on it.

Two packages can also have the same file when neither says it conflicts with
the other. Both then wait, and the window asks which to remove. It does not
offer one that an installed package needs, nor one the computer runs on, which
`[essential]` in the rules lists. Nothing is removed unless what was shown
installs with it.

## AUR Packages

AUR packages update after the rest has installed. makepkg builds each one as
`saferupdate-build`, an account that signs nobody in and cannot use sudo, in a
sandbox that hides `/home`, the system bus and other processes, keeps the rest
of the system read-only, and limits memory, processes and time (`[aur]` in the
rules). What only the build needed is removed after. To show how much an update
downloads, a check asks the server of each source how large the file is.

The sandbox guards the system while a package builds. What it builds installs
as root, and a malicious package is still malicious. What changed in each build
since the last one is kept in `/var/lib/saferupdate/aur/` and listed with the
last run for you to review. Nothing installs whose build changed since it was
planned.

- **New maintainers:** a package new to the machine, or with a new maintainer or
  none, waits `wait_days`. For `probation_days` (90) from when that was first
  seen, each new build waits as long from when it was pushed. It waits longer
  while it is flagged in the AUR, never installs if the AUR deleted it, and
  starts its wait again if it changes hands again. To install one sooner, check
  it in the window or use `saferupdate approve`; `--skip-wait` does not.
- **Long-standing maintainers:** the `probation_days` of a package that
  SaferUpdate only first saw end early with the first build pushed after that,
  when it has had one maintainer, who has made every change to it for that long.
  GitHub's mirror of the AUR says when each change was pushed. A change counts as
  the maintainer's when its commit has the email address they first submitted a
  package to the AUR with, that long ago or more. An address that a service such
  as GitHub Actions signs with for many people does not count.
- **Rebuilds:** a package is built again when a library it needs changes its
  soname or is gone, when Python, Perl or Ruby changes its version, and, if it
  has a ready-built module, for a new kernel. It is built before that update
  installs, and the two install together, after the rest. If it cannot be built,
  both wait, and the build is tried again the next day, then once a week. The
  update also waits for a package that the AUR no longer has. To install it
  without the package, check the update in the window. A library or language that
  fixes a flaw used in attacks does not wait for the package. What the build
  needs is not installed, so no install script of it runs.
- **Failed builds:** an update that does not build is reported once, and tried
  again the next day, then once a week. It is tried at the next update once its
  build in the AUR changes, or a package it names as needed has a new version.
- **Kernel modules:** a module that an installed kernel lacks is built at the
  next update. A build that reads the kernel's version from `uname -r` finds the
  old one.
- **Dependencies:** what no repository has comes from the AUR, at most 50 new
  packages in one update. When several packages provide what is needed, the one
  most voted for is taken; to have another, install it first.
- **Keys:** a key a source is signed with is fetched from the keyservers by its
  full fingerprint. Any other kind of key fails the build.

The AUR keeps no history of its maintainers, so SaferUpdate keeps its own in
`/var/lib/saferupdate/aur-maintainers.json`. If that file is deleted, the
`probation_days` of every AUR package start again.

## GateIron's Packages

Until they are on the AUR, SaferUpdate and Logout Screen Plus (`[gateiron]` in
the rules) update from their newest release on GitHub. SaferUpdate installs
before anything else, with no password asked, and its new build does the rest;
a release that needs more than is installed installs with the rest instead.
While pacman waits with the old version of its library, SaferUpdate installs the
release's build for that version, if it has one. A library update that would
keep either package from running waits for a release that runs with it, even one
that fixes a flaw used in attacks.

A release installs only when it is newer and is signed by GateIron's release
key (fingerprint `A4AF 4B18 3171 151D CACE CD64 ABAD 5DE9 E09E 9D42`, until
2029-12-25), which vouches for these packages alone. Where pacman's
`LocalFileSigLevel` accepts only packages signed by a key in its own keyring,
the release waits.

## An Update Cut Short

Leave the computer on while packages install. If a power cut stops an update,
`saferupdate-finish.service` finishes it at the next start from pacman's cache,
before sign-in, which waits half an hour at most. A file damaged there is
downloaded again, from CachyOS's archive if the mirrors no longer have it. A
configuration file you changed stays, with the package's own beside it as
`.pacnew`.

If it cannot be finished, the window names the snapshot to start from in the
boot menu, which `sudo limine-snapper-restore` then keeps. It is tried again at
each start, and no other update runs meanwhile. Once the system is put right by
other means, `saferupdate finish --discard` lets updates run, and names the
packages for which hooks may not have run.

## Configuration

The shipped rules are built into the program;
`/usr/share/doc/saferupdate/rules.toml` is a copy to read, which says what
each one waits for and why. To change one, set only that key in
`/etc/saferupdate.conf`, under the same table; a list given there replaces
the shipped one whole. A key the rules do not know is ignored, with a
warning in each plan. While the file holds a value the rules refuse, or a key
twice, updates and checks are paused, and the window, the tray, the command and
the last run say which and why; the window offers to revert to the shipped
settings, which keeps the file as `saferupdate.conf.old`. The waits set in the
window are written there too, with all else in the file left as it is. The file
is read again at each call, so the next check after it is put right runs.

## Releasing

The version is `version` in `Cargo.toml`, 0.x until 1.0.

1. Set the version there and in `ci/aur/` (`pkgver` in `PKGBUILD`, and
   `.SRCINFO`), commit, and once `sh ci/test.sh 1` passes, tag that commit
   `v<version>` and push both together. The Release workflow fails unless the
   tag names the version, runs the same tests, builds and checks the package in
   a clean Arch container, signs it with GateIron's release key, and drafts a
   release with it as `saferupdate.pkg.tar.zst`. What breaks only by rare
   chance is tested every week instead (`sh ci/test.sh 2`).
2. Read the draft over and publish it:
   `gh release edit v<version> --draft=false`.
3. For the AUR, in `ci/aur/`: run `updpkgsums` (pacman-contrib) and
   `makepkg --printsrcinfo > .SRCINFO`, and commit. Copy `PKGBUILD`,
   `.SRCINFO` and `LICENSE` from there into a clone of `ssh://aur@aur.archlinux.org/saferupdate.git`, commit, and push
   to master; the first push makes the package. Each release is built
   from that PKGBUILD, so it is checked before it is published.

### When Pacman's Library Changes

CI builds on Arch as it was four weeks ago, so four weeks after libalpm's version
changes, as from `libalpm.so.16` to `.17`, releases need the new one. From then
until no supported computer has the old one, each release also carries a build
for that, of the same source:

1. Build it on the Arch Linux Archive's last day with the old libalpm, with the
   last `alpm` crate that supports that, and `pkgrel=0.1` in the `PKGBUILD`: the
   release could not replace a higher one, which SaferUpdate refuses.
2. Attach it as `saferupdate-libalpm16.pkg.tar.zst`, with its `.sig`. Only the
   Release workflow has the key, so build it in `ci.yml` and sign and upload it
   in `release.yml`.
3. Once it is published, check that `saferupdate update` installs it on a
   computer with the old libalpm and the release before.

## AI Statement

I use AI where it makes sense, directing it to avoid common AI issues and fixing any that remain.

## License

GNU General Public License, version 3 or (at your option) any later version.
See [LICENSE](LICENSE).

<sub>Copyright © 2026 [GateIron, LLC](https://gateiron.com)</sub>
