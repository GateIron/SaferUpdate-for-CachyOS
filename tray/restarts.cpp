// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "restarts.h"

#include <QFileInfo>
#include <QProcess>
#include <QStandardPaths>
#include <QUrl>

#include <algorithm>
#include <utility>

using namespace Qt::StringLiterals;

namespace
{
// Plasma's own starter, which gives the program a unit of its own, as its
// menu does.
constexpr auto starter = "kstart"_L1;

void open(const Instance &instance)
{
    QProcess process;
    process.setProgram(starter);
    QProcessEnvironment environment = QProcessEnvironment::systemEnvironment();
    // This window's own, and used up.
    environment.remove(u"XDG_ACTIVATION_TOKEN"_s);
    environment.remove(u"DESKTOP_STARTUP_ID"_s);
    process.setProcessEnvironment(environment);
    QStringList arguments{u"--application"_s, instance.application};
    for (const QString &document : instance.documents) {
        arguments << u"--url"_s << QUrl::fromLocalFile(document).toString(QUrl::FullyEncoded);
    }
    process.setArguments(arguments);
    if (!process.startDetached()) {
        qWarning("cannot open %s: %s", qPrintable(instance.application), qPrintable(process.errorString()));
    }
}
}

Restarts::Restarts(const QString &proc, OpenWindows *windows, const Patience &patience)
    : m_proc(proc)
    , m_windows(windows)
    , m_patience(patience)
{
}

bool Restarts::canOpen()
{
    return !QStandardPaths::findExecutable(starter).isEmpty();
}

bool Restarts::canOpen(const Instance &instance)
{
    return !instance.application.isEmpty() && instance.documents.size() <= 1;
}

void Restarts::begin(const OutdatedProgram &program)
{
    for (const Instance &instance : program.instances) {
        const QList<OpenWindow> windows = windowsOf(instance);
        Restart restart{program.name, instance, {instance.process.toLongLong()}, Step::Closing, {}, !windows.isEmpty()};
        restart.since.start();
        for (const OpenWindow &window : windows) {
            restart.processes << window.process;
            m_windows->close(window.id);
        }
        m_restarts << restart;
    }
}

void Restarts::follow(bool waitsInBackground)
{
    for (Restart &restart : m_restarts) {
        const QList<OpenWindow> windows = windowsOf(restart.instance);
        if (!windows.isEmpty()) {
            restart.hadWindow = true;
            if (restart.step == Step::Closing && restart.since.durationElapsed() > m_patience.closes) {
                restart.step = Step::Asking;
                m_windows->activate(windows.last().id);
            }
        } else if (std::exchange(restart.hadWindow, false)) {
            restart.step = Step::Closing;
            restart.since.restart();
        } else if (restart.since.durationElapsed() > m_patience.ends) {
            restart.step = Step::InBackground;
        }
    }
    m_restarts.removeIf([&](const Restart &restart) {
        if (hasEnded(restart)) {
            open(restart.instance);
            return true;
        }
        return (restart.step == Step::InBackground && !waitsInBackground)
            || (restart.step == Step::Asking && restart.since.durationElapsed() > m_patience.answers);
    });
}

void Restarts::giveUpAsking()
{
    m_restarts.removeIf([this](const Restart &restart) {
        return restart.step == Step::Asking && !windowsOf(restart.instance).isEmpty();
    });
}

bool Restarts::isEmpty() const
{
    return m_restarts.isEmpty();
}

Restarts::Step Restarts::step(const QString &program) const
{
    Step step = Step::None;
    for (const Restart &restart : m_restarts) {
        if (restart.program == program && (step == Step::None || restart.step == Step::Asking || step == Step::Closing)) {
            step = restart.step;
        }
    }
    return step;
}

bool Restarts::hasEnded(const Restart &restart) const
{
    return std::ranges::none_of(restart.processes, [this](qint64 process) {
        return QFileInfo::exists(m_proc + u'/' + QString::number(process));
    });
}

QList<OpenWindow> Restarts::windowsOf(const Instance &instance) const
{
    QList<OpenWindow> windows = m_windows->all();
    windows.removeIf([&](const OpenWindow &window) {
        return instance.to(m_proc, window.process, window.application) != Instance::Relation::Own;
    });
    return windows;
}
