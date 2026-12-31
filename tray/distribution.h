// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QObject>
#include <QString>
#include <qqmlintegration.h>

// The Linux distribution this computer runs, as os-release describes it.
class Distribution : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_SINGLETON

    // Its own name, or none if it is not based on Arch Linux as far as it says.
    Q_PROPERTY(QString name READ name CONSTANT)
    // Whether the figures given on how often updates break were measured on it.
    Q_PROPERTY(bool measured READ isMeasured CONSTANT)

public:
    explicit Distribution(QObject *parent = nullptr);
    explicit Distribution(const QString &osRelease, QObject *parent = nullptr);

    QString name() const;
    bool isMeasured() const;

private:
    QString m_name;
    bool m_measured;
};
