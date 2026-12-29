// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "relaunch.h"

#include "backend.h"
#include "notifier.h"
#include "serviceclient.h"

#include <KDBusService>

#include <QDBusConnection>
#include <QWindow>

#include <chrono>
#include <filesystem>
#include <limits>
#include <string>
#include <string_view>

#include <linux/close_range.h>
#include <unistd.h>

using namespace std::chrono_literals;

namespace
{
// Long enough for the record of the update to be read and told of.
constexpr auto quietFor = 2s;

// Where the build that took this one's place is, or empty when none did:
// the kernel marks the file a program started from once it is replaced.
std::string newBuild()
{
    constexpr std::string_view replaced = " (deleted)";
    std::error_code error;
    std::string path = std::filesystem::read_symlink("/proc/self/exe", error).string();
    if (error || !path.ends_with(replaced)) {
        return {};
    }
    path.resize(path.size() - replaced.size());
    return access(path.c_str(), X_OK) == 0 ? path : std::string();
}
}

Relaunch::Relaunch(Backend *backend, Notifier *notifier, QWindow *window, KDBusService *service, QObject *parent)
    : QObject(parent)
    , m_backend(backend)
    , m_notifier(notifier)
    , m_window(window)
    , m_service(service)
{
    m_soon.setSingleShot(true);
    m_soon.setInterval(quietFor);
    connect(&m_soon, &QTimer::timeout, this, [this] {
        if (quiet() && due()) {
            now(m_window->isVisible());
        }
    });

    const ServiceClient *client = backend->client();
    const auto wait = [this] {
        if (quiet() && due()) {
            m_soon.start();
        }
    };
    connect(client, &ServiceClient::stateChanged, this, wait);
    connect(client, &ServiceClient::pendingChanged, this, wait);
    connect(client, &ServiceClient::updatedItself, this, [this](bool updated) {
        if (!updated) {
            return;
        }
        if (m_window->isVisible()) {
            // What was clicked meanwhile may still ask for a password.
            if (!m_backend->client()->pending()) {
                now(true);
            }
        } else {
            // The list went with the old build, and only a window that opens
            // asks for another. The new build runs once it is there.
            m_backend->client()->check();
        }
    });
}

bool Relaunch::due() const
{
    const ServiceClient *client = m_backend->client();
    return !client->pending() && client->state() != ServiceClient::State::UpdatingItself && !newBuild().empty();
}

void Relaunch::now(bool windowOpen, const QString &token)
{
    const std::string path = newBuild();
    if (path.empty()) {
        return;
    }
    if (!token.isEmpty()) {
        qputenv("XDG_ACTIVATION_TOKEN", token.toUtf8());
    }
    // Before the new build asks for the name, or it would take this one for
    // a tray already running, and exit.
    m_service->unregister();
    // What is open here is of no use there.
    close_range(STDERR_FILENO + 1, std::numeric_limits<unsigned>::max(), CLOSE_RANGE_CLOEXEC);
    const char *const option = windowOpen ? nullptr : "--tray";
    execl(path.c_str(), path.c_str(), option, nullptr);
    qErrnoWarning("cannot run the new build of SaferUpdate");
    QDBusConnection::sessionBus().registerService(m_service->serviceName());
}

// Nothing runs, and no notification waits for an answer, which only the
// build that showed it would hear.
bool Relaunch::quiet() const
{
    return m_backend->client()->state() == ServiceClient::State::Idle && !m_notifier->waiting();
}

#include "moc_relaunch.cpp"
