// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "backend.h"

#include "lastrun.h"
#include "plan.h"
#include "runningprograms.h"
#include "runprogress.h"
#include "serviceclient.h"
#include "session.h"
#include "status.h"

#include <QWindow>

#include <algorithm>
#include <chrono>

using namespace std::chrono_literals;

namespace
{
constexpr auto quietFor = 2s;
constexpr std::chrono::milliseconds oldAfter = 30min;
}

Backend::Backend(const QDBusConnection &system, const QDBusConnection &session, const QString &proc, OpenWindows *windows, QObject *parent)
    : QObject(parent)
    , m_client(new ServiceClient(system, this))
    , m_plan(new Plan(this))
    , m_lastRun(new LastRun(this))
    , m_progress(new RunProgress(m_client, this))
    , m_status(new Status(m_client, m_plan, m_lastRun, m_progress, this))
    , m_running(new RunningPrograms(m_client, m_lastRun, windows, proc, this))
    , m_session(new Session(session, this))
{
    connect(m_client, &ServiceClient::planChanged, m_plan, [this] {
        m_plan->load(m_client->plan());
    });
    connect(m_client, &ServiceClient::lastRunChanged, m_lastRun, [this] {
        m_lastRun->load(m_client->lastRun());
    });
    connect(m_client, &ServiceClient::updatedItself, this, [this](bool updated) {
        if (updated) {
            return;
        }
        // What the service last said may be from before it was called.
        const auto check = [this] {
            checkIfNeeded();
            renewIfOld();
        };
        connect(m_client, &ServiceClient::refreshed, this, check, Qt::SingleShotConnection);
        m_client->refresh();
    });

    m_soon.setSingleShot(true);
    m_soon.setInterval(quietFor);
    connect(&m_soon, &QTimer::timeout, this, &Backend::checkIfNeeded);
    m_old.setSingleShot(true);
    connect(&m_old, &QTimer::timeout, this, &Backend::renewIfOld);
}

// What runs may leave a plan, or go on with another step, as the scheduled
// update does once it has updated SaferUpdate: only once it has been over for
// a while is there none to come.
void Backend::checkIfNeeded()
{
    if (m_plan->complete() || !m_client->settingsProblem().isEmpty()) {
        return;
    }
    if (m_client->idle() && !m_client->pending()) {
        m_client->check();
    } else {
        m_soon.start();
    }
}

void Backend::renewIfOld()
{
    if (!m_open) {
        return;
    }
    std::chrono::milliseconds left = oldAfter;
    if (m_plan->complete()) {
        const QDateTime now = QDateTime::currentDateTime();
        const QDateTime last = m_renewed.isValid() ? std::max(m_renewed, m_plan->created()) : m_plan->created();
        left -= now - last;
        // A failure stays in the tray only until the next check, and a check
        // would cancel the download of updates that wait.
        const bool free = m_client->state() == ServiceClient::State::Idle && !m_client->pending() && m_status->kind() != Status::Kind::Problem;
        if (left <= 0ms && free) {
            m_renewed = now;
            m_client->recheck();
        }
    }
    // Often, as a timer does not count the time the computer is suspended.
    m_old.start(left > 0ms ? std::min<std::chrono::milliseconds>(left, 1min) : 1min);
}

ServiceClient *Backend::client() const
{
    return m_client;
}

Plan *Backend::plan() const
{
    return m_plan;
}

LastRun *Backend::lastRun() const
{
    return m_lastRun;
}

RunProgress *Backend::progress() const
{
    return m_progress;
}

Status *Backend::status() const
{
    return m_status;
}

RunningPrograms *Backend::running() const
{
    return m_running;
}

Session *Backend::session() const
{
    return m_session;
}

void Backend::opened()
{
    m_open = true;
    m_client->updateItself();
}

void Backend::follow(const QWindow *window)
{
    connect(window, &QWindow::visibleChanged, this, [this](bool visible) {
        m_open = m_open && visible;
    });
}

#include "moc_backend.cpp"
