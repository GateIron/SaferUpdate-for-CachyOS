// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "outdated.h"
#include "restarts.h"

#include <QElapsedTimer>
#include <QHash>
#include <QList>
#include <QObject>
#include <QTimer>
#include <qqmlintegration.h>

class LastRun;
class ServiceClient;

// How far a running program is in restarting.
namespace RestartStep
{
Q_NAMESPACE
QML_ELEMENT

enum Step {
    // It closes and opens again on restart().
    Ready,
    // It could not be opened again as it is, or would take another program
    // with it.
    ByHand,
    Closing,
    Asking,
    InBackground,
};
Q_ENUM_NS(Step)
}

// A running program that must restart.
class RunningProgram
{
    Q_GADGET
    QML_VALUE_TYPE(runningProgram)

    Q_PROPERTY(QString name MEMBER name CONSTANT)
    Q_PROPERTY(RestartStep::Step step MEMBER step CONSTANT)

public:
    QString name;
    RestartStep::Step step = RestartStep::Ready;

    bool operator==(const RunningProgram &) const = default;
};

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
    // Each of those that are a program's, where this can restart them;
    // elsewhere empty.
    Q_PROPERTY(QList<RunningProgram> programs READ programs NOTIFY changed)
    // Whether what must restart is, or includes, the desktop or a service of
    // the system, which only a restart of the computer is sure to reach.
    Q_PROPERTY(bool desktopOutdated READ desktopOutdated NOTIFY changed)

public:
    // windows, which this takes, may be null; proc is /proc, or a folder laid
    // out as it is.
    RunningPrograms(const ServiceClient *client, const LastRun *lastRun, OpenWindows *windows, const QString &proc, QObject *parent = nullptr);

    bool watching() const;
    void setWatching(bool watching);
    QString outdated() const;
    QList<RunningProgram> programs() const;
    bool desktopOutdated() const;

    // Closes the program of that name, which is Ready, and opens it again.
    Q_INVOKABLE void restart(const QString &name);

Q_SIGNALS:
    void watchingChanged();
    void changed();

private:
    void lookAfresh();
    void look();
    void follow();
    QList<RunningProgram> findPrograms();
    RestartStep::Step stepOf(const OutdatedProgram &program, const QList<OpenWindow> &windows, const QSet<QString> &unitsWithJobs);

    const ServiceClient *const m_client;
    OpenWindows *const m_windows;
    const QString m_proc;
    bool m_watching = false;
    QTimer m_timer;
    Outdated m_found;
    Restarts m_restarts;
    QList<RunningProgram> m_programs;
    // When each last had a window, by name.
    QHash<QString, QElapsedTimer> m_hadWindow;
    // An update may have replaced more since the last look.
    bool m_stale = true;
    bool m_looking = false;
};
