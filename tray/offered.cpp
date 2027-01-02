// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "offered.h"

#include <QJsonArray>

using namespace Qt::StringLiterals;

namespace Offered
{
QString name(const UpdateChoice::Update &update)
{
    return update.entry.value(u"name").toString();
}

bool installs(const UpdateChoice::Update &update)
{
    return update.older ? !update.entry.contains(u"reason") : update.entry.value(u"status").toString() == u"install";
}

bool mayBePicked(const UpdateChoice::Update &update)
{
    return installs(update) || update.older || update.entry.value(u"may_be_picked").toBool();
}

bool mayBeInstalled(const UpdateChoice::Update &update)
{
    return mayBePicked(update) || update.entry.value(u"may_be_unlocked").toBool();
}

QList<QJsonObject> reasons(const UpdateChoice::Update &update)
{
    if (installs(update)) {
        return {};
    }
    QList<QJsonObject> found{update.entry.value(u"reason").toObject()};
    for (const QJsonValue &also : update.entry.value(u"also").toArray()) {
        found << also.toObject();
    }
    return found;
}

QJsonObject pick(const UpdateChoice::Update &update)
{
    QJsonArray why;
    for (const QJsonObject &reason : reasons(update)) {
        why << reason;
    }
    return {{u"name"_s, name(update)}, {u"version"_s, update.entry.value(u"version")}, {u"reasons"_s, why}};
}
}
