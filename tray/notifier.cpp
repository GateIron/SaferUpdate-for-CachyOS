// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "notifier.h"

#include "backend.h"
#include "lastrun.h"
#include "packagelist.h"
#include "session.h"

#include <KLocalizedString>
#include <KNotification>

#include <QWindow>

#include <ctime>

using namespace Qt::StringLiterals;

namespace
{
// CLOCK_BOOTTIME counts the time the computer was suspended.
QDateTime bootTime()
{
    timespec sinceBoot{};
    clock_gettime(CLOCK_BOOTTIME, &sinceBoot);
    return QDateTime::fromSecsSinceEpoch(QDateTime::currentSecsSinceEpoch() - sinceBoot.tv_sec);
}
}

Notifier::Notifier(Backend *backend, QWindow *window, QObject *parent)
    : QObject(parent)
    , m_backend(backend)
    , m_window(window)
    // Records count whole seconds.
    , m_since(QDateTime::fromSecsSinceEpoch(QDateTime::currentSecsSinceEpoch()))
    // A run cut short is finished as the computer starts, before anyone signs in.
    , m_booted(bootTime())
{
    connect(backend->lastRun(), &LastRun::changed, this, &Notifier::onLastRunChanged);
    connect(backend->client(), &ServiceClient::stateChanged, this, &Notifier::onCountdown);
    connect(backend->client(), &ServiceClient::countdownEndsChanged, this, &Notifier::onCountdown);
    connect(backend->client(), &ServiceClient::failed, this, &Notifier::onFailed);
}

void Notifier::onLastRunChanged()
{
    const LastRun *run = m_backend->lastRun();
    const bool cutShort = run->outcome() == LastRun::Outcome::Finished || run->outcome() == LastRun::Outcome::Interrupted;
    if (!run->valid() || run->dismissed() || run->finished() < (cutShort ? m_booted : m_since)) {
        return;
    }
    m_since = run->finished().addSecs(1);
    m_booted = m_since;
    if (windowInFront()) {
        return;
    }

    const int installed = run->installed()->rowCount();
    const int removed = run->removals()->rowCount();
    switch (run->outcome()) {
    case LastRun::Outcome::Installed:
        // What failed may be what the next start needs.
        if (!run->errors().isEmpty()) {
            KNotification *notification =
                notify(u"problem"_s, i18nc("@title notification", "Updates Installed, with Problems"), run->errors().join(u'\n'), u"update-high"_s);
            offerOpen(notification);
            replace(m_problem, notification);
            break;
        }
        if (installed == 0 && removed > 0) {
            notify(u"installed"_s,
                   i18nc("@title notification", "Removed"),
                   i18ncp("@info notification", "Removed %1 package that was in the way.", "Removed %1 packages that were in the way.", removed),
                   u"update-none"_s)
                ->sendEvent();
            break;
        }
        // The record says at once what the service's property says once read.
        if (run->restart() || m_backend->client()->restartNeeded()) {
            KNotification *notification = notify(u"restartNeeded"_s,
                                                 i18nc("@title notification", "Restart to Finish"),
                                                 i18ncp("@info notification",
                                                        "Installed %1 update, which takes effect once the computer restarts.",
                                                        "Installed %1 updates, which take effect once the computer restarts.",
                                                        installed),
                                                 u"system-reboot-update"_s);
            notification->setFlags(KNotification::Persistent);
            // Plasma's own word for it, in Plasma's translation.
            const QString restart = KLocalizedString::removeAcceleratorMarker(i18nd("plasma_shell_org.kde.plasma.desktop", "&Restart"));
            connect(notification->addAction(restart), &KNotificationAction::activated, m_backend->session(), &Session::restart);
            replace(m_restart, notification);
        } else {
            notify(u"installed"_s,
                   i18nc("@title notification", "Updates Installed"),
                   i18ncp("@info notification", "Installed %1 update.", "Installed %1 updates.", installed),
                   u"update-none"_s)
                ->sendEvent();
        }
        break;
    case LastRun::Outcome::Refused:
    case LastRun::Outcome::Failed: {
        KNotification *notification =
            notify(u"problem"_s,
                   run->outcome() == LastRun::Outcome::Refused ? i18nc("@title notification", "Update Refused") : i18nc("@title notification", "Update Failed"),
                   run->errors().join(u'\n'),
                   u"update-high"_s);
        offerOpen(notification);
        replace(m_problem, notification);
        break;
    }
    case LastRun::Outcome::Finished:
    case LastRun::Outcome::Interrupted: {
        KNotification *notification = notify(u"cutShort"_s,
                                             run->outcome() == LastRun::Outcome::Finished ? i18nc("@title notification", "Interrupted Update Finished")
                                                                                          : i18nc("@title notification", "Interrupted Update"),
                                             run->errors().join(u'\n'),
                                             u"update-medium"_s);
        offerOpen(notification);
        notification->sendEvent();
        break;
    }
    case LastRun::Outcome::NothingToInstall:
    case LastRun::Outcome::Cancelled:
        break;
    }
}

void Notifier::onCountdown()
{
    const ServiceClient *client = m_backend->client();
    const bool counting = client->state() == ServiceClient::State::Countdown && client->countdownEnds().isValid();
    if (!counting) {
        if (m_countdown) {
            m_countdown->close();
        }
        return;
    }
    if (m_countdown || windowInFront()) {
        return;
    }
    // Fixed words: a notification is not redrawn each second.
    KNotification *notification = notify(u"countdown"_s,
                                         i18nc("@title notification", "Scheduled Update"),
                                         i18nc("@info notification", "The scheduled update starts shortly."),
                                         u"update-busy"_s);
    notification->setFlags(KNotification::Persistent);
    connect(notification->addAction(i18nc("@action:button put the scheduled update off to its next time", "Postpone")),
            &KNotificationAction::activated,
            m_backend->client(),
            &ServiceClient::postpone);
    offerOpen(notification);
    replace(m_countdown, notification);
}

void Notifier::onFailed(ServiceClient::Operation operation, const QString &message)
{
    if (windowInFront()) {
        return;
    }
    QString title;
    switch (operation) {
    case ServiceClient::Operation::Check:
        title = i18nc("@title notification", "Checking for Updates Failed");
        break;
    case ServiceClient::Operation::Update:
    case ServiceClient::Operation::Install:
        title = i18nc("@title notification", "Update Failed");
        break;
    case ServiceClient::Operation::Cancel:
        title = i18nc("@title notification", "The Update Could Not Be Stopped");
        break;
    case ServiceClient::Operation::Postpone:
        title = i18nc("@title notification", "The Update Could Not Be Postponed");
        break;
    case ServiceClient::Operation::SetSchedule:
        title = i18nc("@title notification", "The Schedule Was Not Changed");
        break;
    case ServiceClient::Operation::AcknowledgeNews:
        title = i18nc("@title notification", "The News Was Not Acknowledged");
        break;
    case ServiceClient::Operation::RevertSettings:
        title = i18nc("@title notification", "The Settings Were Not Reverted");
        break;
    case ServiceClient::Operation::SetWaits:
        title = i18nc("@title notification", "The Waits Were Not Changed");
        break;
    }
    KNotification *notification = notify(u"problem"_s, title, message, u"update-high"_s);
    offerOpen(notification);
    replace(m_problem, notification);
}

bool Notifier::waiting() const
{
    return m_countdown || m_restart || m_problem;
}

bool Notifier::windowInFront() const
{
    return m_window->isVisible() && m_window->isActive();
}

KNotification *Notifier::notify(const QString &event, const QString &title, const QString &text, const QString &icon)
{
    auto *notification = new KNotification(event, KNotification::CloseOnTimeout, this);
    notification->setTitle(title);
    notification->setText(text);
    notification->setIconName(icon);
    notification->setWindow(m_window);
    return notification;
}

void Notifier::offerOpen(KNotification *notification)
{
    connect(notification->addDefaultAction(i18nc("@action:button", "Open")), &KNotificationAction::activated, this, [this, notification] {
        Q_EMIT openRequested(notification->xdgActivationToken());
    });
}

void Notifier::replace(QPointer<KNotification> &slot, KNotification *notification)
{
    if (slot) {
        slot->close();
    }
    slot = notification;
    notification->sendEvent();
}

#include "moc_notifier.cpp"
