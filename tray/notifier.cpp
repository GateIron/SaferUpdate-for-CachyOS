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

using namespace Qt::StringLiterals;

Notifier::Notifier(Backend *backend, QWindow *window, QObject *parent)
    : QObject(parent)
    , m_backend(backend)
    , m_window(window)
    // Records count whole seconds.
    , m_since(QDateTime::fromSecsSinceEpoch(QDateTime::currentSecsSinceEpoch()))
{
    connect(backend->lastRun(), &LastRun::changed, this, &Notifier::onLastRunChanged);
    connect(backend->client(), &ServiceClient::stateChanged, this, &Notifier::onCountdown);
    connect(backend->client(), &ServiceClient::countdownEndsChanged, this, &Notifier::onCountdown);
    connect(backend->client(), &ServiceClient::failed, this, &Notifier::onFailed);
}

void Notifier::onLastRunChanged()
{
    const LastRun *run = m_backend->lastRun();
    if (!run->valid() || run->finished() < m_since) {
        return;
    }
    m_since = run->finished().addSecs(1);
    if (windowInFront()) {
        return;
    }

    const int installed = run->installed()->rowCount();
    switch (run->outcome()) {
    case LastRun::Outcome::Installed:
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
    case LastRun::Outcome::NothingToInstall:
    case LastRun::Outcome::Cancelled:
        break;
    }
    offerSetAside(run);
}

void Notifier::offerSetAside(const LastRun *run)
{
    const QVariantList setAside = run->setAside();
    if (setAside.isEmpty()) {
        return;
    }
    QStringList items;
    for (const QVariant &held : setAside) {
        const QVariantMap map = held.toMap();
        items << i18nc("@item a package and why it needs approval",
                       "• %1 — %2",
                       map.value(u"name"_s).toString().toHtmlEscaped(),
                       map.value(u"why"_s).toString().toHtmlEscaped());
    }
    // A line each, in markup rather than with newlines: KNotification makes
    // the text plain for a server that takes no markup, and a newline does
    // not survive that.
    KNotification *notification = notify(u"setAside"_s,
                                         i18nc("@title notification", "Updates Need Your OK"),
                                         i18ncp("@info notification %2 is a list of packages from the AUR, one a line, each with why it needs approval",
                                                "1 needs your OK first:<br/>%2",
                                                "%1 need your OK first:<br/>%2",
                                                setAside.size(),
                                                items.join(u"<br/>")),
                                         u"update-medium"_s);
    notification->setFlags(KNotification::Persistent);
    const QString shown = run->setAsideShown();
    connect(notification->addAction(i18nc("@action:button", "Install These")), &KNotificationAction::activated, m_backend->client(), [this, shown] {
        m_backend->client()->installSetAside(shown);
    });
    // Closing it is Not Now.
    offerOpen(notification);
    replace(m_setAside, notification);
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
    case ServiceClient::Operation::InstallSetAside:
        title = i18nc("@title notification", "The Updates Set Aside Were Not Installed");
        break;
    }
    KNotification *notification = notify(u"problem"_s, title, message, u"update-high"_s);
    offerOpen(notification);
    replace(m_problem, notification);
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
