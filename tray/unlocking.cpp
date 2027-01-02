// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "holds.h"
#include "offered.h"
#include "updatechoice.h"

#include <QHash>
#include <QJsonArray>
#include <QJsonDocument>
#include <QLocale>

#include <algorithm>

using namespace Offered;
using namespace Qt::StringLiterals;

namespace
{
QString kind(const QJsonObject &reason)
{
    return reason.value(u"kind").toString();
}

bool isLock(const QJsonObject &reason)
{
    return kind(reason) == u"reported_boot_build" || kind(reason) == u"ignored";
}
}

QVariantMap UpdateChoice::unlocking(int row) const
{
    const Choice &choice = m_choices.at(m_rows.at(row).choice);
    QHash<QString, const Update *> offered;
    for (const Choice &other : m_choices) {
        for (const Update &package : other.packages) {
            if (!package.older) {
                offered.insert(name(package), &package);
            }
        }
    }
    QStringList names;
    for (const Update &package : choice.packages) {
        names << name(package);
    }
    const qsizetype own = names.size();
    for (qsizetype next = 0; next < names.size(); ++next) {
        const Update *package = offered.value(names.at(next));
        const QStringList needs = package ? package->entry.value(u"needs").toVariant().toStringList() : QStringList();
        for (const QString &needed : needs) {
            if (offered.contains(needed) && !names.contains(needed)) {
                names << needed;
            }
        }
    }

    bool mayNotStart = false;
    bool ignored = false;
    QStringList locks;
    QStringList others;
    for (const QString &name : std::as_const(names)) {
        const QList<QJsonObject> why = offered.contains(name) ? reasons(*offered.value(name)) : QList<QJsonObject>();
        for (const QJsonObject &reason : why) {
            const QStringList awaited = Holds::waitsFor(reason);
            // What waits for another that installs with it waits no more.
            if (std::ranges::any_of(awaited, [&names](const QString &other) {
                    return names.contains(other);
                })) {
                continue;
            }
            mayNotStart = mayNotStart || kind(reason) == u"reported_boot_build";
            ignored = ignored || kind(reason) == u"ignored";
            (isLock(reason) ? locks : others) << Holds::describe(name, reason, false);
        }
    }
    QStringList adds = names.sliced(own);
    QStringList removes;
    for (const QString &name : std::as_const(names)) {
        const Update *package = offered.value(name);
        const QJsonObject unlocking = package ? package->entry.value(u"unlocking").toObject() : QJsonObject();
        adds += unlocking.value(u"adds").toVariant().toStringList();
        removes += unlocking.value(u"removes").toVariant().toStringList();
    }
    adds.removeDuplicates();
    removes.removeDuplicates();
    QStringList told = locks + others;
    told.removeDuplicates();
    return {{u"title"_s, choice.title},
            {u"reasons"_s, told},
            {u"mayNotStart"_s, mayNotStart},
            {u"ignored"_s, ignored},
            {u"adds"_s, QLocale().createSeparatedList(adds)},
            {u"removes"_s, QLocale().createSeparatedList(removes)},
            {u"picked"_s, QString::fromUtf8(QJsonDocument(picks(QJsonArray::fromStringList(names))).toJson(QJsonDocument::Compact))}};
}
