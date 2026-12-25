// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "serviceclient.h"

#include <QObject>
#include <qqmlintegration.h>

#include <optional>

// How far the operation running has got, from the service's progress
// signals; it starts again with each operation.
class RunProgress : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_UNCREATABLE("Follows the service")

    // The step the operation is on, in a word or two for a person; empty before the first.
    Q_PROPERTY(QString step READ step NOTIFY changed)
    // Whether stopping it now leaves the computer as it was: so until packages install.
    Q_PROPERTY(bool cancellable READ cancellable NOTIFY changed)
    Q_PROPERTY(qint64 downloaded READ downloaded NOTIFY changed)
    Q_PROPERTY(qint64 downloadSize READ downloadSize NOTIFY changed)
    Q_PROPERTY(qint64 bytesPerSecond READ bytesPerSecond NOTIFY changed)
    Q_PROPERTY(QString package READ package NOTIFY changed)
    Q_PROPERTY(int packagesDone READ packagesDone NOTIFY changed)
    Q_PROPERTY(int packagesTotal READ packagesTotal NOTIFY changed)

public:
    explicit RunProgress(ServiceClient *client, QObject *parent = nullptr);

    QString step() const;
    bool cancellable() const;
    qint64 downloaded() const;
    qint64 downloadSize() const;
    qint64 bytesPerSecond() const;
    QString package() const;
    int packagesDone() const;
    int packagesTotal() const;

Q_SIGNALS:
    void changed();

private:
    void reset();

    std::optional<ServiceClient::Step> m_step;
    qint64 m_downloaded = 0;
    qint64 m_downloadSize = 0;
    qint64 m_bytesPerSecond = 0;
    QString m_package;
    int m_packagesDone = 0;
    int m_packagesTotal = 0;
};
