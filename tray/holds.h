// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "packagelist.h"

#include <QJsonObject>

// The packages that wait, in a plan or a run's record, and why, as the
// schemas' HoldReason gives it.
namespace Holds
{
struct Held {
    QString name;
    QString version;
    QJsonObject reason;
};

struct Breakdown {
    // Every package that waits, with why.
    QList<PackageList::Package> all;
    // The core components being validated: each waiting out its own time,
    // or for CachyOS's kernel tracker to be read.
    QList<PackageList::Package> delayed;
    // Those reported not to start the computer.
    QList<PackageList::Package> reported;
    // Those that wait only for one of those.
    QList<PackageList::Package> dependent;
    // Those that wait for any other reason.
    QList<PackageList::Package> other;
    // How many a person's own pacman settings block, among the others.
    int blocked = 0;
    // How many would install with the waiting period skipped.
    int liftedBySkip = 0;
    // What comes from the AUR and waits until it can be trusted, and a
    // person may install before. Each as a map of its name and why it waits.
    QVariantList setAside;
    // The same, as the service takes them back to install: a JSON list of
    // each one's name, version and reason, exactly as shown.
    QString setAsideShown;
    // What installs only if a person agrees to what it removes. Each as a
    // map of its name, why, and itself as the service takes it back.
    QVariantList inTheWay;
};

Breakdown breakDown(const QList<Held> &held);

// Why the package called name waits, for a person to read, as rich text.
QString describe(const QString &name, const QJsonObject &reason);

// Why the update removes an installed package, in a sentence.
QString describeRemoval();
}
