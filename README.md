<!--
SPDX-FileCopyrightText: 2026 GateIron, LLC
SPDX-License-Identifier: GPL-3.0-or-later
-->

# SaferUpdate for CachyOS

Keeps CachyOS updating without installing the update that stops it from
starting. New kernels and graphics drivers wait until they have been out long
enough to collect reports and have no open report that they fail to boot. The
parts of the desktop that can only update together wait for a new series to
settle. Everything else updates as usual.

An independent project, not made or endorsed by the CachyOS team.

Not yet released.

## Use

```
saferupdate check                 what an update would install now, and what waits
saferupdate update [--skip-wait]  install it; --skip-wait lets new packages in early
saferupdate schedule on [HH:MM]   update every night, at 03:00 unless given
saferupdate schedule off
```

A service, started when asked, does the work; polkit asks for an
administrator's password where it is needed. Every night it checks for
updates and ranks the mirrors, and once a month it tests them by day; to
stop either, mask its timer (`systemctl mask saferupdate-check.timer`,
`saferupdate-mirrors.timer`). Once a schedule is on, anyone signed in has
30 seconds to postpone the update when it starts. A night missed while the
machine was off is made up only once the last update is three days old.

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
