// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "openwindows.h"
#include "outdated.h"

#include <QElapsedTimer>
#include <QSet>

#include <chrono>

// Programs asked to close, each of which opens again once it has ended.
// Nothing ends one but the program itself.
class Restarts
{
public:
    enum class Step {
        None,
        Closing,
        // A window stays open: the program asks about unsaved work, or for
        // some other answer.
        Asking,
        // It runs on with no window.
        InBackground,
    };

    struct Patience {
        // Longer than a program with nothing to ask takes to close its
        // windows, and then to end.
        std::chrono::milliseconds closes = std::chrono::seconds(3);
        std::chrono::milliseconds ends = std::chrono::seconds(10);
        // A program that closes later than this has been kept open, and
        // closes for another reason.
        std::chrono::milliseconds answers = std::chrono::minutes(2);
    };

    // proc is /proc, or a folder laid out as it is.
    Restarts(const QString &proc, OpenWindows *windows, const Patience &patience);

    // Whether programs can be opened again here, and whether this one can as
    // it was: it is opened with one file at most.
    static bool canOpen();
    static bool canOpen(const Instance &instance);

    void begin(const OutdatedProgram &program);
    // Sees how far each has come. One that still asks is given up in time, and
    // one left in the background unless waitsInBackground, as nobody then
    // reads that it has to be quit.
    void follow(bool waitsInBackground);
    // Gives up those that still ask, as they do once the person has chosen to
    // keep them open.
    void giveUpAsking();

    bool isEmpty() const;
    // How far program is: for several instances, what most needs the person.
    Step step(const QString &program) const;

private:
    struct Restart {
        QString program;
        Instance instance;
        // Those that must end: what starts while one runs would only join it.
        QSet<qint64> processes;
        Step step;
        // Since it was asked, and then since its last window closed.
        QElapsedTimer since;
        bool hadWindow;
    };

    bool hasEnded(const Restart &restart) const;
    // Oldest first.
    QList<OpenWindow> windowsOf(const Instance &instance) const;

    const QString m_proc;
    OpenWindows *const m_windows;
    const Patience m_patience;
    QList<Restart> m_restarts;
};
