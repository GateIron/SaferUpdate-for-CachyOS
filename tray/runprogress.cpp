// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "runprogress.h"

#include <KLocalizedString>

RunProgress::RunProgress(ServiceClient *client, QObject *parent)
    : QObject(parent)
{
    connect(client, &ServiceClient::stateChanged, this, [this, client] {
        if (client->state() == ServiceClient::State::Idle) {
            reset();
        }
    });
    connect(client, &ServiceClient::stepStarted, this, [this](ServiceClient::Step step) {
        m_step = step;
        Q_EMIT changed();
    });
    connect(client, &ServiceClient::downloadProgress, this, [this](quint64 bytes, quint64 totalBytes, uint, uint, quint64 bytesPerSecond) {
        m_downloaded = qint64(bytes);
        m_downloadSize = qint64(totalBytes);
        m_bytesPerSecond = qint64(bytesPerSecond);
        Q_EMIT changed();
    });
    connect(client, &ServiceClient::packageProgress, this, [this](const QString &name, uint done, uint total) {
        m_package = name;
        m_packagesDone = int(done);
        m_packagesTotal = int(total);
        Q_EMIT changed();
    });
}

QString RunProgress::step() const
{
    if (!m_step) {
        return {};
    }
    switch (*m_step) {
    case ServiceClient::Step::Planning:
        return i18nc("@info:status a step of an update", "Working out what to install");
    case ServiceClient::Step::Downloading:
        return i18nc("@info:status a step of an update", "Downloading");
    case ServiceClient::Step::TestingMirrors:
        return i18nc("@info:status a step of an update", "Testing the mirrors");
    case ServiceClient::Step::RankingMirrors:
        return i18nc("@info:status a step of an update", "Ranking the mirrors");
    case ServiceClient::Step::Checking:
        return i18nc("@info:status a step of an update", "Checking the downloads");
    case ServiceClient::Step::Installing:
        return i18nc("@info:status a step of an update", "Installing");
    case ServiceClient::Step::Building:
        return i18nc("@info:status a step of an update", "Building the updates from the AUR");
    }
    return {};
}

bool RunProgress::cancellable() const
{
    return m_step != ServiceClient::Step::Installing;
}

qint64 RunProgress::downloaded() const
{
    return m_downloaded;
}

qint64 RunProgress::downloadSize() const
{
    return m_downloadSize;
}

qint64 RunProgress::bytesPerSecond() const
{
    return m_bytesPerSecond;
}

QString RunProgress::package() const
{
    return m_package;
}

int RunProgress::packagesDone() const
{
    return m_packagesDone;
}

int RunProgress::packagesTotal() const
{
    return m_packagesTotal;
}

void RunProgress::reset()
{
    m_step.reset();
    m_downloaded = 0;
    m_downloadSize = 0;
    m_bytesPerSecond = 0;
    m_package.clear();
    m_packagesDone = 0;
    m_packagesTotal = 0;
    Q_EMIT changed();
}

#include "moc_runprogress.cpp"
