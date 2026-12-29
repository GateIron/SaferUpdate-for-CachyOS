// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QObject>
#include <QTimer>

class Backend;
class KDBusService;
class Notifier;
class QWindow;

// Runs this program's new build in its place once an update has installed
// one, with the window as it was, open or not.
class Relaunch : public QObject
{
    Q_OBJECT

public:
    Relaunch(Backend *backend, Notifier *notifier, QWindow *window, KDBusService *service, QObject *parent = nullptr);

    // Whether another build has taken this one's place, and nothing asked
    // for here still runs.
    bool due() const;
    // Runs the new build, and returns only if it could not. token lets its
    // window come forward on Wayland.
    void now(bool windowOpen, const QString &token = {});

private:
    bool quiet() const;

    Backend *const m_backend;
    Notifier *const m_notifier;
    QWindow *const m_window;
    KDBusService *const m_service;
    QTimer m_soon;
};
