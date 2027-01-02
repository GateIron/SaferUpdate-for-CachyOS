// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QDBusConnection>
#include <QDateTime>
#include <QObject>
#include <QTimer>
#include <qqmlintegration.h>

class LastRun;
class OpenWindows;
class Plan;
class QWindow;
class RunProgress;
class RunningPrograms;
class ServiceClient;
class Session;
class Status;

// Everything the window and the tray show, over one connection to the service.
class Backend : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_UNCREATABLE("The application makes one")

    Q_PROPERTY(ServiceClient *client READ client CONSTANT)
    Q_PROPERTY(Plan *plan READ plan CONSTANT)
    Q_PROPERTY(LastRun *lastRun READ lastRun CONSTANT)
    Q_PROPERTY(RunProgress *progress READ progress CONSTANT)
    Q_PROPERTY(Status *status READ status CONSTANT)
    Q_PROPERTY(RunningPrograms *running READ running CONSTANT)
    Q_PROPERTY(Session *session READ session CONSTANT)

public:
    // system is the bus the service is on, session the desktop's; proc is
    // /proc, or a folder laid out as it is; windows, which this takes, may be
    // null.
    Backend(const QDBusConnection &system, const QDBusConnection &session, const QString &proc, OpenWindows *windows, QObject *parent = nullptr);

    ServiceClient *client() const;
    Plan *plan() const;
    LastRun *lastRun() const;
    RunProgress *progress() const;
    Status *status() const;
    RunningPrograms *running() const;
    Session *session() const;

    // For the window as it opens: SaferUpdate updates itself, or else checks
    // for updates when there is no plan to show. While it is open, they are
    // checked for again whenever the plan is half an hour old.
    void opened();
    // Ends that once window closes.
    void follow(const QWindow *window);

private:
    void checkIfNeeded();
    void renewIfOld();

    QTimer m_soon;
    bool m_open = false;
    // To check again once the plan is old.
    QTimer m_old;
    // When that last was.
    QDateTime m_renewed;
    ServiceClient *m_client;
    Plan *m_plan;
    LastRun *m_lastRun;
    RunProgress *m_progress;
    Status *m_status;
    RunningPrograms *m_running;
    Session *m_session;
};
