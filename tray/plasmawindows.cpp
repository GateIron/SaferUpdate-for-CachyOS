// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "plasmawindows.h"

#include "qwayland-plasma-window-management.h"

#include <KWindowSystem>

#include <QWaylandClientExtensionTemplate>

#include <algorithm>
#include <functional>
#include <utility>
#include <vector>

namespace
{
class Window : public QtWayland::org_kde_plasma_window
{
public:
    Window(quint64 id, ::org_kde_plasma_window *window, std::function<void()> changed, std::function<void(Window *)> closed)
        : org_kde_plasma_window(window)
        , m_changed(std::move(changed))
        , m_closed(std::move(closed))
        , m_known{id, 0, {}}
    {
    }

    ~Window() override
    {
        destroy();
    }

    Window(const Window &) = delete;
    Window &operator=(const Window &) = delete;

    // Its process is 0 until Plasma has said.
    const OpenWindow &known() const
    {
        return m_known;
    }

protected:
    void org_kde_plasma_window_pid_changed(uint32_t pid) override
    {
        m_known.process = pid;
        m_changed();
    }

    void org_kde_plasma_window_app_id_changed(const QString &id) override
    {
        m_known.application = id;
        m_changed();
    }

    void org_kde_plasma_window_unmapped() override
    {
        // It deletes this.
        const auto closed = m_closed;
        closed(this);
    }

private:
    const std::function<void()> m_changed;
    const std::function<void(Window *)> m_closed;
    OpenWindow m_known;
};

// The first version that names a window by its UUID: KWin 6.8 says at once that
// one asked for by its number has closed.
constexpr int protocolVersion = 13;
}

class PlasmaWindows::Management : public QWaylandClientExtensionTemplate<Management>, public QtWayland::org_kde_plasma_window_management
{
public:
    explicit Management(PlasmaWindows *windows)
        : QWaylandClientExtensionTemplate<Management>(protocolVersion)
        , m_windows(windows)
    {
        connect(this, &QWaylandClientExtension::activeChanged, windows, [this] {
            // KWin ended, and has other windows once it is back.
            if (!isActive()) {
                m_open.clear();
            }
            Q_EMIT m_windows->changed();
        });
        initialize();
    }

    const std::vector<std::unique_ptr<Window>> &open() const
    {
        return m_open;
    }

    Window *find(quint64 id) const
    {
        const auto found = std::ranges::find(m_open, id, [](const auto &window) {
            return window->known().id;
        });
        return found == m_open.end() ? nullptr : found->get();
    }

protected:
    void org_kde_plasma_window_management_window_with_uuid(uint32_t, const QString &uuid) override
    {
        const auto closed = [this](Window *window) {
            std::erase_if(m_open, [window](const auto &open) {
                return open.get() == window;
            });
            Q_EMIT m_windows->changed();
        };
        m_open.push_back(std::make_unique<Window>(++m_last, get_window_by_uuid(uuid), std::bind_front(&PlasmaWindows::changed, m_windows), closed));
    }

private:
    PlasmaWindows *const m_windows;
    std::vector<std::unique_ptr<Window>> m_open;
    quint64 m_last = 0;
};

PlasmaWindows::PlasmaWindows(QObject *parent)
    : OpenWindows(parent)
{
}

PlasmaWindows::~PlasmaWindows() = default;

void PlasmaWindows::follow()
{
    if (!m_management && KWindowSystem::isPlatformWayland()) {
        m_management = std::make_unique<Management>(this);
    }
}

bool PlasmaWindows::canClose() const
{
    return m_management && m_management->isActive();
}

QList<OpenWindow> PlasmaWindows::all() const
{
    QList<OpenWindow> windows;
    if (m_management) {
        for (const auto &window : m_management->open()) {
            if (window->known().process != 0) {
                windows << window->known();
            }
        }
    }
    return windows;
}

void PlasmaWindows::close(quint64 id)
{
    if (Window *window = m_management ? m_management->find(id) : nullptr) {
        window->close();
    }
}

void PlasmaWindows::activate(quint64 id)
{
    if (Window *window = m_management ? m_management->find(id) : nullptr) {
        constexpr uint32_t active = QtWayland::org_kde_plasma_window_management::state_active;
        window->set_state(active, active);
    }
}

#include "moc_plasmawindows.cpp"
