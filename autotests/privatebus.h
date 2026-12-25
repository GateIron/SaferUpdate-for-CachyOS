// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QProcess>
#include <QTemporaryDir>

// A D-Bus daemon of the test's own, standing in for both the session bus
// and the system bus. It can start no service, so nothing the code under
// test calls, such as Plasma's logout screen, can open on a real desktop.
// Made before the application, so every connection Qt makes is to it.
class PrivateBus
{
public:
    PrivateBus();
    ~PrivateBus();

    PrivateBus(const PrivateBus &) = delete;
    PrivateBus &operator=(const PrivateBus &) = delete;

    QString address() const;

private:
    QTemporaryDir m_dir;
    QProcess m_daemon;
    QString m_address;
};
