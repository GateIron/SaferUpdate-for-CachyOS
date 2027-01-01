// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "stamp.h"

#include <KLocalizedString>

#include <QDateTime>
#include <QLocale>

using namespace Qt::StringLiterals;

QString stamp(const QDateTime &time)
{
    const QLocale locale;
    const bool halves = locale.timeFormat(QLocale::ShortFormat).contains(u'a', Qt::CaseInsensitive);
    return i18nc("@info %1 is a date, %2 a time",
                 "%1 at %2",
                 locale.toString(time.date(), u"yyyy/MM/dd"_s),
                 locale.toString(time.time(), halves ? u"hh:mm AP"_s : u"HH:mm"_s));
}
