// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QDateTime>
#include <QFile>
#include <QRegularExpression>
#include <QString>

// The recorded plan or run in file, moved on to today by whole days, so that
// what waited when it was recorded waits still.
inline QString testData(const QString &file)
{
    using namespace Qt::StringLiterals;

    constexpr qint64 recorded = 1798196880;
    constexpr qint64 day = 86400;
    QFile data(QStringLiteral(TEST_DATA_DIR) + u'/' + file);
    if (!data.open(QIODevice::ReadOnly)) {
        qFatal("cannot read %s", qPrintable(data.fileName()));
    }
    const QString text = QString::fromUtf8(data.readAll());
    const qint64 since = (QDateTime::currentSecsSinceEpoch() - recorded) / day * day;
    static const QRegularExpression time(uR"re((?<=(?:"created|"finished|"published|"qualifies|"started|"since)": )\d+)re"_s);
    QString moved;
    qsizetype done = 0;
    for (const QRegularExpressionMatch &match : time.globalMatch(text)) {
        moved += QStringView(text).sliced(done, match.capturedStart() - done);
        moved += QString::number(match.capturedView().toLongLong() + since);
        done = match.capturedEnd();
    }
    return moved + QStringView(text).sliced(done);
}
