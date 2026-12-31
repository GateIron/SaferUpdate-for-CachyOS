// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "runningprograms.h"

#include "lastrun.h"
#include "serviceclient.h"

#include <KLocalizedString>

#include <QLocale>
#include <QtConcurrentRun>

#include <chrono>
#include <utility>

using namespace std::chrono_literals;

RunningPrograms::RunningPrograms(const ServiceClient *client, const LastRun *lastRun, const QString &proc, QObject *parent)
    : QObject(parent)
    , m_client(client)
    , m_proc(proc)
{
    m_timer.setInterval(2s);
    connect(&m_timer, &QTimer::timeout, this, &RunningPrograms::look);
    connect(client, &ServiceClient::servicesOutdatedChanged, this, &RunningPrograms::changed);
    connect(lastRun, &LastRun::changed, this, &RunningPrograms::lookAfresh);
}

bool RunningPrograms::watching() const
{
    return m_watching;
}

void RunningPrograms::setWatching(bool watching)
{
    if (watching == m_watching) {
        return;
    }
    m_watching = watching;
    Q_EMIT watchingChanged();
    if (watching) {
        m_timer.start();
        lookAfresh();
    } else {
        m_timer.stop();
    }
}

QString RunningPrograms::outdated() const
{
    QStringList names = m_found.programs;
    if (desktopOutdated()) {
        names << i18nc("@item:intext at the end of a list of programs to restart", "your desktop");
    }
    return QLocale().createSeparatedList(names);
}

bool RunningPrograms::desktopOutdated() const
{
    return m_found.desktop || m_client->servicesOutdated();
}

void RunningPrograms::lookAfresh()
{
    m_stale = true;
    look();
}

void RunningPrograms::look()
{
    if (!m_watching || m_looking) {
        return;
    }
    m_looking = true;
    // Off the window's thread: a first look reads some megabytes of /proc.
    QtConcurrent::run([proc = m_proc, last = m_found, stale = std::exchange(m_stale, false)] {
        return stale ? Outdated::find(proc) : Outdated::findAgain(proc, last);
    }).then(this, [this](const Outdated &found) {
        m_looking = false;
        const bool same = found.programs == m_found.programs && found.desktop == m_found.desktop;
        m_found = found;
        if (!same) {
            Q_EMIT changed();
        }
    });
}

#include "moc_runningprograms.cpp"
