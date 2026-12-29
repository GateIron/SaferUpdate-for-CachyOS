// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "backend.h"

#include "lastrun.h"
#include "plan.h"
#include "runprogress.h"
#include "serviceclient.h"
#include "session.h"
#include "status.h"

Backend::Backend(const QDBusConnection &system, const QDBusConnection &session, QObject *parent)
    : QObject(parent)
    , m_client(new ServiceClient(system, this))
    , m_plan(new Plan(this))
    , m_lastRun(new LastRun(this))
    , m_progress(new RunProgress(m_client, this))
    , m_status(new Status(m_client, m_plan, m_lastRun, m_progress, this))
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
        const auto checkIfNeeded = [this] {
            const bool idle = m_client->state() == ServiceClient::State::Idle && !m_client->pending();
            if (idle && m_client->settingsProblem().isEmpty() && !m_plan->complete()) {
                m_client->check();
            }
        };
        connect(m_client, &ServiceClient::refreshed, this, checkIfNeeded, Qt::SingleShotConnection);
        m_client->refresh();
    });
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

Session *Backend::session() const
{
    return m_session;
}

void Backend::opened()
{
    m_client->updateItself();
}

#include "moc_backend.cpp"
