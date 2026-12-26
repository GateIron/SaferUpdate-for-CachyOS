// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "serviceclient.h"

#include <QDateTime>
#include <QObject>
#include <QPointer>

class Backend;
class LastRun;
class KNotification;
class QWindow;

// The desktop's notifications, for what someone should know while the
// window is not in front: an update installed or failed, a restart it
// needs, what it set aside for approval, and the countdown before a
// scheduled update.
class Notifier : public QObject
{
    Q_OBJECT

public:
    Notifier(Backend *backend, QWindow *window, QObject *parent = nullptr);

Q_SIGNALS:
    // token is the notification's, for Wayland to let the window come forward.
    void openRequested(const QString &token);

private:
    void onLastRunChanged();
    void offerSetAside(const LastRun *run);
    void onCountdown();
    void onFailed(ServiceClient::Operation operation, const QString &message);
    bool windowInFront() const;
    KNotification *notify(const QString &event, const QString &title, const QString &text, const QString &icon);
    void offerOpen(KNotification *notification);
    void replace(QPointer<KNotification> &slot, KNotification *notification);

    Backend *const m_backend;
    QWindow *const m_window;
    // Runs that finished before this are not news.
    QDateTime m_since;
    QPointer<KNotification> m_countdown;
    QPointer<KNotification> m_restart;
    QPointer<KNotification> m_setAside;
    QPointer<KNotification> m_problem;
};
