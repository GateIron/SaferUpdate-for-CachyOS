// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "updatechoice.h"

#include <QJsonObject>
#include <QList>
#include <QString>

// What the plan says of one update.
namespace Offered
{
QString name(const UpdateChoice::Update &update);
// Whether it installs by itself. An older build says why only when it waits.
bool installs(const UpdateChoice::Update &update);
// Whether a person can choose it with others. A plan from before a person could
// choose says of none that waits that it may be.
bool mayBePicked(const UpdateChoice::Update &update);
// Whether a person can install it, chosen with others or by itself.
bool mayBeInstalled(const UpdateChoice::Update &update);
// Every reason it waits, the first the plan's own.
QList<QJsonObject> reasons(const UpdateChoice::Update &update);
// As the service's Install takes it.
QJsonObject pick(const UpdateChoice::Update &update);
}
