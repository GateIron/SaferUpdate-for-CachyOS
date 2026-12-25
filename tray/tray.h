// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QObject>

class Backend;
class KStatusNotifierItem;
class QAction;

// The icon in the system tray: where updating stands, and a menu to open
// the window, check and update.
class Tray : public QObject
{
    Q_OBJECT

public:
    // id names the icon to the tray, which keeps whether it is shown by it.
    Tray(const QString &id, Backend *backend, QObject *parent = nullptr);

Q_SIGNALS:
    // token is the tray's, for Wayland to let the window come forward.
    void openRequested(const QString &token);

private:
    void refresh();

    Backend *const m_backend;
    KStatusNotifierItem *m_item;
    QAction *m_check;
    QAction *m_update;
};
