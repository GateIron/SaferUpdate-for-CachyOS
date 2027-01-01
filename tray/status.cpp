// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "status.h"

#include "lastrun.h"
#include "plan.h"
#include "runprogress.h"
#include "serviceclient.h"
#include "stamp.h"

#include <KLocalizedString>

#include <algorithm>

using namespace Qt::StringLiterals;

namespace
{
// Within how many seconds of an update the service's check after it plans.
constexpr int followUpCheck = 30 * 60;

QString hadProblems(const QDateTime &when)
{
    return i18nc("@info %1 is when, such as 2027/01/01 at 03:05 AM", "The update on %1 had problems:", stamp(when));
}

// None where the errors say all there is.
QString failureHeading(const LastRun &run)
{
    switch (run.outcome()) {
    case LastRun::Outcome::Failed:
        return i18nc("@info %1 is when, such as 2027/01/01 at 03:05 AM", "The update on %1 failed:", run.when());
    case LastRun::Outcome::Refused:
        return i18nc("@info %1 is when, such as 2027/01/01 at 03:05 AM", "The update on %1 was refused:", run.when());
    case LastRun::Outcome::Installed:
    case LastRun::Outcome::NothingToInstall:
        return hadProblems(run.finished());
    case LastRun::Outcome::Cancelled:
    case LastRun::Outcome::Finished:
    case LastRun::Outcome::Interrupted:
        return {};
    }
    return {};
}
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
    if (restartNeeded() && restartWithheld()) {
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
        if (m_lastRun->outcome() != LastRun::Outcome::Failed && restartNeeded() && restartWithheld()) {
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

QStringList Status::unanswered(QStringList errors) const
{
    if (m_plan->created() >= m_lastRun->finished()) {
        errors.removeIf([this](const QString &error) {
            return m_plan->asksAbout(error);
        });
    }
    return errors;
}

QStringList Status::problems() const
{
    QStringList lines = unanswered(m_lastRun->errors());
    for (const QString &service : m_lastRun->stopped()) {
        lines << i18nc("@info %1 is a service, such as cups.service", "%1 stopped while its files were replaced, and could not be started again.", service);
    }
    if (const QString heading = failureHeading(*m_lastRun); !lines.isEmpty() && !heading.isEmpty()) {
        lines.prepend(heading);
    }
    for (const LastRun::Failure &failure : m_lastRun->earlier()) {
        if (const QStringList errors = unanswered(failure.errors); !errors.isEmpty()) {
            lines << hadProblems(failure.started) << errors;
        }
    }
    return lines;
}

bool Status::restartWithheld() const
{
    const auto isOpen = [this](const LastRun::Failure &failure) {
        return !unanswered(failure.errors).isEmpty();
    };
    QStringList errors = m_lastRun->errors();
    // That it finished is said last, and is no failure.
    if (m_lastRun->outcome() == LastRun::Outcome::Finished && !errors.isEmpty()) {
        errors.removeLast();
    }
    return (m_lastRun->restart() && !unanswered(errors).isEmpty()) || std::ranges::any_of(m_lastRun->earlier(), isOpen);
}

#include "moc_status.cpp"
