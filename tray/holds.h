// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "packagelist.h"

#include <QDateTime>
#include <QHash>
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
    QList<PackageList::Package> all;
    // The core components being validated: each waiting out its own time,
    // or for CachyOS's kernel tracker to be read.
    QList<PackageList::Package> delayed;
    // Those reported not to start the computer.
    QList<PackageList::Package> reported;
};

Breakdown breakDown(const QList<Held> &held);

// What a person should weigh before an update installs, the most serious
// first.
enum class Concern {
    // It cannot install.
    Blocked,
    // It may be malware.
    Aur,
    // It removes a package that may be in use.
    Removal,
    // It is a core component being validated, or is built on one.
    Core,
    None,
};

// The concern behind a reason to wait. One that is only another package's
// is that package's own, found in why, each waiting package's first reason
// by its name.
Concern concern(const QJsonObject &reason, const QHash<QString, QJsonObject> &why);

// Whether a package from the AUR waits for a trait that malware there has had.
bool isRiskFactor(const QJsonObject &reason);

// Whether a package waits because its build failed.
bool isFailedBuild(const QJsonObject &reason);

// The packages a package waits for, any of several it could use, or one;
// none when it waits on its own account.
QStringList waitsFor(const QJsonObject &reason);

// When a wait ends, or none when it is over or is for no time.
QDateTime until(const QJsonObject &reason);

// As rich text. awaited is whether another update waits for this one.
QString describe(const QString &name, const QJsonObject &reason, bool awaited);

QString describeRemoval(const QJsonObject &because);

// The first few names, and how many more there are.
QString shortList(QStringList names);
}
