// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "runningprograms.h"

#include "lastrun.h"
#include "openwindows.h"
#include "serviceclient.h"

#include <KLocalizedString>

#include <QGuiApplication>
#include <QLocale>
#include <QtConcurrentRun>

#include <algorithm>
#include <chrono>
#include <utility>

using namespace std::chrono_literals;

RunningPrograms::RunningPrograms(const ServiceClient *client, const LastRun *lastRun, OpenWindows *windows, const QString &proc, QObject *parent)
    : QObject(parent)
    , m_client(client)
    , m_windows(windows)
    , m_proc(proc)
    , m_restarts(proc, windows, {})
{
    if (m_windows) {
        m_windows->setParent(this);
        connect(m_windows, &OpenWindows::changed, this, &RunningPrograms::follow);
    }
    connect(qGuiApp, &QGuiApplication::applicationStateChanged, this, [this](Qt::ApplicationState state) {
        if (state != Qt::ApplicationActive) {
            return;
        }
        // Whoever comes back here while a program still asks has answered
        // that it stays. One that closes also brings this window back, and
        // may be a moment behind.
        QTimer::singleShot(1s, this, [this] {
            m_restarts.giveUpAsking();
            follow();
        });
    });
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
        if (m_windows) {
            m_windows->follow();
        }
        m_timer.start();
        lookAfresh();
    }
}

QString RunningPrograms::outdated() const
{
    QStringList names = m_found.names();
    if (desktopOutdated()) {
        names << i18nc("@item:intext at the end of a list of programs to restart", "your desktop");
    }
    return QLocale().createSeparatedList(names);
}

QList<RunningProgram> RunningPrograms::programs() const
{
    return m_programs;
}

bool RunningPrograms::desktopOutdated() const
{
    return m_found.desktop || m_client->servicesOutdated();
}

void RunningPrograms::restart(const QString &name)
{
    const auto program = std::ranges::find(std::as_const(m_found.programs), name, &OutdatedProgram::name);
    if (program != m_found.programs.cend() && m_windows && stepOf(*program, m_windows->all(), Outdated::unitsWithJobs(m_proc)) == RestartStep::Ready) {
        m_restarts.begin(*program);
        follow();
    }
}

void RunningPrograms::lookAfresh()
{
    m_stale = true;
    look();
}

void RunningPrograms::look()
{
    if (m_looking) {
        return;
    }
    // A program closed here opens again though the window has closed.
    if (!m_watching && m_restarts.isEmpty()) {
        m_timer.stop();
        return;
    }
    m_looking = true;
    // Off the window's thread: a first look reads some megabytes of /proc.
    QtConcurrent::run([proc = m_proc, last = m_found, stale = std::exchange(m_stale, false)] {
        return stale ? Outdated::find(proc) : Outdated::findAgain(proc, last);
    }).then(this, [this](const Outdated &found) {
        m_looking = false;
        const bool same = found.names() == m_found.names() && found.desktop == m_found.desktop;
        m_found = found;
        if (!same) {
            Q_EMIT changed();
        }
        follow();
    });
}

void RunningPrograms::follow()
{
    if (!m_restarts.isEmpty()) {
        m_restarts.follow(m_watching);
    }
    if (const QList<RunningProgram> programs = findPrograms(); programs != m_programs) {
        m_programs = programs;
        Q_EMIT changed();
    }
}

QList<RunningProgram> RunningPrograms::findPrograms()
{
    if (m_found.programs.isEmpty() || !m_windows || !m_windows->canClose() || !Restarts::canOpen()) {
        return {};
    }
    const QList<OpenWindow> windows = m_windows->all();
    const QSet<QString> unitsWithJobs = Outdated::unitsWithJobs(m_proc);
    QList<RunningProgram> programs;
    for (const OutdatedProgram &program : std::as_const(m_found.programs)) {
        programs << RunningProgram{program.name, stepOf(program, windows, unitsWithJobs)};
    }
    return programs;
}

RestartStep::Step RunningPrograms::stepOf(const OutdatedProgram &program, const QList<OpenWindow> &windows, const QSet<QString> &unitsWithJobs)
{
    switch (m_restarts.step(program.name)) {
    case Restarts::Step::Closing:
        return RestartStep::Closing;
    case Restarts::Step::Asking:
        return RestartStep::Asking;
    case Restarts::Step::InBackground:
        return RestartStep::InBackground;
    case Restarts::Step::None:
        break;
    }
    bool hasWindow = false;
    for (const Instance &instance : program.instances) {
        // What closes with it would not open again, and may not ask.
        bool isAlone = !unitsWithJobs.contains(instance.unit) && instance.to(m_proc, instance.process.toLongLong()) != Instance::Relation::Beside;
        for (const OpenWindow &window : windows) {
            const Instance::Relation relation = instance.to(m_proc, window.process, window.application);
            isAlone = isAlone && relation != Instance::Relation::Beside;
            hasWindow = hasWindow || relation == Instance::Relation::Own;
        }
        if (!isAlone || !Restarts::canOpen(instance)) {
            return RestartStep::ByHand;
        }
    }
    if (hasWindow) {
        m_hadWindow[program.name].start();
        return RestartStep::Ready;
    }
    // Closed by the person, most likely, and about to end.
    constexpr auto endsWithin = 10s;
    const auto last = m_hadWindow.constFind(program.name);
    return last != m_hadWindow.constEnd() && last->durationElapsed() < endsWithin ? RestartStep::Closing : RestartStep::InBackground;
}

#include "moc_runningprograms.cpp"
