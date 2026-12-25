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
    // How many would install with the waiting period skipped.
    int liftedBySkip = 0;
};

Breakdown breakDown(const QList<Held> &held);

// Why a package waits, in a sentence for a person to read.
QString describe(const QJsonObject &reason);
}
