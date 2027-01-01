// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QObject>
#include <qqmlintegration.h>

class LastRun;
class Plan;
class RunProgress;
class ServiceClient;

// Where updating stands, in one word for the tray's icon and one line for
// its tooltip.
class Status : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_UNCREATABLE("Follows the service")

    Q_PROPERTY(Kind kind READ kind NOTIFY changed)
    Q_PROPERTY(QString summary READ summary NOTIFY changed)
    Q_PROPERTY(bool restartNeeded READ restartNeeded NOTIFY changed)
    // What went wrong in the last update, or in those before it that the
    // computer has not restarted since, and still matters: not what was
    // dismissed, nor what the plan made since asks about.
    Q_PROPERTY(QStringList problems READ problems NOTIFY changed)
    // Whether what went wrong may be what the next start needs.
    Q_PROPERTY(bool restartWithheld READ restartWithheld NOTIFY changed)

public:
    enum class Kind {
        NotChecked,
        UpToDate,
        // Nothing to install, but packages wait.
        Waiting,
        UpdatesReady,
        Checking,
        CountingDown,
        Updating,
        RestartNeeded,
        Problem,
    };
    Q_ENUM(Kind)

    Status(ServiceClient *client, Plan *plan, LastRun *lastRun, RunProgress *progress, QObject *parent = nullptr);

    Kind kind() const;
    QString summary() const;
    bool restartNeeded() const;
    QStringList problems() const;
    bool restartWithheld() const;

Q_SIGNALS:
    void changed();

private:
    // Those of `errors` that the plan made since does not ask about.
    QStringList unanswered(QStringList errors) const;

    ServiceClient *const m_client;
    Plan *const m_plan;
    LastRun *const m_lastRun;
    RunProgress *const m_progress;
};
