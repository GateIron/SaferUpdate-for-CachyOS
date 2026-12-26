// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "tray.h"

#include "backend.h"
#include "plan.h"
#include "serviceclient.h"
#include "status.h"

#include <KLocalizedString>
#include <KStatusNotifierItem>

#include <QMenu>

using namespace Qt::StringLiterals;

namespace
{
// As Plasma's own update notifier draws each state, in the icon theme's names.
QString iconName(Status::Kind kind)
{
    switch (kind) {
    case Status::Kind::NotChecked:
    case Status::Kind::UpToDate:
    case Status::Kind::Waiting:
        return u"update-none"_s;
    case Status::Kind::UpdatesReady:
        return u"update-low"_s;
    case Status::Kind::Checking:
    case Status::Kind::CountingDown:
    case Status::Kind::Updating:
        return u"update-busy"_s;
    case Status::Kind::RestartNeeded:
        return u"system-reboot-update"_s;
    case Status::Kind::Problem:
        return u"update-high"_s;
    }
    return u"update-none"_s;
}

// Nothing to do keeps the icon among the tray's hidden ones.
KStatusNotifierItem::ItemStatus itemStatus(Status::Kind kind)
{
    switch (kind) {
    case Status::Kind::NotChecked:
    case Status::Kind::UpToDate:
    case Status::Kind::Waiting:
        return KStatusNotifierItem::Passive;
    case Status::Kind::Problem:
        return KStatusNotifierItem::NeedsAttention;
    case Status::Kind::UpdatesReady:
    case Status::Kind::Checking:
    case Status::Kind::CountingDown:
    case Status::Kind::Updating:
    case Status::Kind::RestartNeeded:
        return KStatusNotifierItem::Active;
    }
    return KStatusNotifierItem::Active;
}
}

Tray::Tray(const QString &id, Backend *backend, QObject *parent)
    : QObject(parent)
    , m_backend(backend)
    , m_item(new KStatusNotifierItem(id, this))
{
    m_item->setCategory(KStatusNotifierItem::SystemServices);
    m_item->setTitle(i18nc("@title", "SaferUpdate"));
    m_item->setToolTipTitle(i18nc("@title", "SaferUpdate"));
    m_item->setAttentionIconByName(u"update-high"_s);

    // Not the window as the item's associated window, which would add the
    // item's own Restore and Minimize to the menu beside Open.
    connect(m_item, &KStatusNotifierItem::activateRequested, this, [this] {
        Q_EMIT openRequested(m_item->providedToken());
    });

    auto *menu = new QMenu;
    QAction *open = menu->addAction(QIcon::fromTheme(u"window"_s), i18nc("@action:inmenu", "Open"));
    connect(open, &QAction::triggered, this, [this] {
        Q_EMIT openRequested(m_item->providedToken());
    });
    m_check = menu->addAction(QIcon::fromTheme(u"view-refresh"_s), i18nc("@action:inmenu", "Check Now"));
    connect(m_check, &QAction::triggered, backend->client(), &ServiceClient::check);
    m_update = menu->addAction(QIcon::fromTheme(u"system-software-update"_s), i18nc("@action:inmenu", "Update Now"));
    connect(m_update, &QAction::triggered, backend->client(), [client = backend->client()] {
        client->update(false);
    });
    m_item->setContextMenu(menu);

    connect(backend->status(), &Status::changed, this, &Tray::refresh);
    connect(backend->client(), &ServiceClient::pendingChanged, this, &Tray::refresh);
    refresh();
}

void Tray::refresh()
{
    const Status *status = m_backend->status();
    const Status::Kind kind = status->kind();
    m_item->setIconByName(iconName(kind));
    m_item->setToolTipIconByName(iconName(kind));
    m_item->setOverlayIconByName(kind == Status::Kind::Waiting ? u"state-pause"_s : QString());
    m_item->setStatus(itemStatus(kind));
    m_item->setToolTipSubTitle(status->summary());

    const ServiceClient *client = m_backend->client();
    const bool idle = client->state() == ServiceClient::State::Idle && !client->pending();
    m_check->setEnabled(idle);
    m_update->setEnabled(idle && client->settingsProblem().isEmpty() && m_backend->plan()->readyCount() > 0);
}

#include "moc_tray.cpp"
