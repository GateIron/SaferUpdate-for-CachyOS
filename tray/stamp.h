// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QString>

class QDateTime;

// A date and time in full, as 2027/01/01 at 03:05 AM: one said from now, as
// "3 minutes ago", is wrong as soon as it is written.
QString stamp(const QDateTime &time);
