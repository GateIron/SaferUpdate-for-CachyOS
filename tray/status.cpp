// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "status.h"

#include "lastrun.h"
#include "plan.h"
#include "runprogress.h"
#include "serviceclient.h"

#include <KLocalizedString>

using namespace Qt::StringLiterals;

namespace
{
// Within how many seconds of an update the service's check after it plans.
constexpr int followUpCheck = 30 * 60;
}

Status::Status(ServiceClient *client, Plan *plan, LastRun *lastRun, RunProgress *progress, QObject *parent)
    : QObject(parent)
    , m_client(client)
    , m_plan(plan)
    , m_lastRun(lastRun)
    , m_progress(progress)
{
    connect(client, &ServiceClient::stateChanged, this, &Status::changed);
    connect(client, &ServiceClient::restartNeededChanged, this, &Status::changed);
    connect(client, &ServiceClient::settingsProblemChanged, this, &Status::changed);
    connect(plan, &Plan::changed, this, &Status::changed);
    connect(lastRun, &LastRun::changed, this, &Status::changed);
    connect(progress, &RunProgress::changed, this, &Status::changed);
}

Status::Kind Status::kind() const
{
    switch (m_client->state()) {
    case ServiceClient::State::Checking:
        return Kind::Checking;
    case ServiceClient::State::Countdown:
        return Kind::CountingDown;
    case ServiceClient::State::Updating:
    case ServiceClient::State::UpdatingItself:
        return Kind::Updating;
    case ServiceClient::State::Idle:
    case ServiceClient::State::RankingMirrors:
    case ServiceClient::State::TestingMirrors:
    case ServiceClient::State::KeepingUpdates:
        break;
    }
    if (!m_client->settingsProblem().isEmpty()) {
        return Kind::Problem;
    }
    // A failure stands until a later check, which plans afresh. The service's
    // own check, right after each update, is not that: the failure of a night
    // would be gone by morning.
    const bool failed = m_lastRun->valid() && !m_lastRun->dismissed()
        && (m_lastRun->outcome() == LastRun::Outcome::Failed || m_lastRun->outcome() == LastRun::Outcome::Refused);
    if (failed && !(m_plan->valid() && m_plan->created() > m_lastRun->finished().addSecs(followUpCheck))) {
        return Kind::Problem;
    }
    // A restart is not offered over what it may need, until a person dismisses
    // that.
    if (m_lastRun->failedBeforeRestart() && restartNeeded()) {
        return Kind::Problem;
    }
    if (restartNeeded()) {
        return Kind::RestartNeeded;
    }
    if (!m_plan->valid()) {
        return m_lastRun->valid() ? Kind::UpToDate : Kind::NotChecked;
    }
    if (m_plan->updates()->readyCount() > 0) {
        return Kind::UpdatesReady;
    }
    return m_plan->updates()->rowCount() > 0 ? Kind::Waiting : Kind::UpToDate;
}

QString Status::summary() const
{
    const int ready = m_plan->updates()->readyCount();
    switch (kind()) {
    case Kind::NotChecked:
        return i18nc("@info:status", "Not checked for updates yet");
    case Kind::UpToDate:
        return i18nc("@info:status", "Up to date");
    case Kind::Waiting:
    case Kind::UpdatesReady: {
        QStringList counts{ready > 0 ? i18ncp("@info:status", "%1 update ready", "%1 updates ready", ready) : i18nc("@info:status", "No updates ready")};
        if (const int pending = m_plan->updates()->pendingCount(); pending > 0) {
            counts << i18ncp("@info:status a number of updates", "%1 pending validation", "%1 pending validation", pending);
        }
        if (const int questions = m_plan->updates()->questionCount(); questions > 0) {
            counts << i18ncp("@info:status a number of updates", "%1 needs your choice", "%1 need your choice", questions);
        }
        if (const int blocked = m_plan->updates()->blockedCount(); blocked > 0) {
            counts << i18ncp("@info:status a number of updates", "%1 blocked", "%1 blocked", blocked);
        }
        return counts.join(u", "_s);
    }
    case Kind::Checking:
        return i18nc("@info:status", "Checking for updates");
    case Kind::CountingDown:
        return i18nc("@info:status", "The scheduled update starts soon");
    case Kind::Updating:
        if (!m_progress->cancellable()) {
            return i18nc("@info:status", "Installing. Do not turn off or restart your computer.");
        }
        return m_progress->step().isEmpty() ? i18nc("@info:status", "Updating")
                                            : i18nc("@info:status %1 is a step, such as Downloading", "Updating: %1", m_progress->step());
    case Kind::RestartNeeded:
        return i18nc("@info:status", "Restart to finish the update");
    case Kind::Problem:
        if (!m_client->settingsProblem().isEmpty()) {
            return i18nc("@info:status", "Updates are paused: invalid settings");
        }
        if (m_lastRun->failedBeforeRestart()) {
            return i18nc("@info:status", "The last update had problems");
        }
        return m_lastRun->outcome() == LastRun::Outcome::Refused ? i18nc("@info:status", "The last update was refused")
                                                                 : i18nc("@info:status", "The last update failed");
    }
    return {};
}

bool Status::restartNeeded() const
{
    return m_client->restartNeeded();
}

QStringList Status::problems() const
{
    QStringList problems = m_lastRun->errors();
    if (m_plan->created() >= m_lastRun->finished()) {
        problems.removeIf([this](const QString &problem) {
            return m_plan->asksAbout(problem);
        });
    }
    return problems;
}

#include "moc_status.cpp"
