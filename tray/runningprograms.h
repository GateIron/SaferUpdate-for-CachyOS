// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "outdated.h"

#include <QObject>
#include <QTimer>
#include <qqmlintegration.h>

class LastRun;
class ServiceClient;

// The running programs that must be restarted to take up their updates.
class RunningPrograms : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_UNCREATABLE("Follows the service")

    // Looks for them while true.
    Q_PROPERTY(bool watching READ watching WRITE setWatching NOTIFY watchingChanged)
    // For a person to read, or empty when there are none.
    Q_PROPERTY(QString outdated READ outdated NOTIFY changed)
    // Whether what must restart is, or includes, the desktop or a service of
    // the system, which only a restart of the computer is sure to reach.
    Q_PROPERTY(bool desktopOutdated READ desktopOutdated NOTIFY changed)

public:
    // proc is /proc, or a folder laid out as it is.
    RunningPrograms(const ServiceClient *client, const LastRun *lastRun, const QString &proc, QObject *parent = nullptr);

    bool watching() const;
    void setWatching(bool watching);
    QString outdated() const;
    bool desktopOutdated() const;

Q_SIGNALS:
    void watchingChanged();
    void changed();

private:
    void lookAfresh();
    void look();

    const ServiceClient *const m_client;
    const QString m_proc;
    bool m_watching = false;
    QTimer m_timer;
    Outdated m_found;
    // An update may have replaced more since the last look.
    bool m_stale = true;
    bool m_looking = false;
};
