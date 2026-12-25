// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QDBusConnection>
#include <QObject>
#include <qqmlintegration.h>

// The desktop session this runs in.
class Session : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_UNCREATABLE("The application has one session")

public:
    explicit Session(const QDBusConnection &bus, QObject *parent = nullptr);

    // Asks to restart the computer as Plasma's own Restart does: its logout
    // screen opens, where the person confirms.
    Q_INVOKABLE void restart();

private:
    QDBusConnection m_bus;
};
