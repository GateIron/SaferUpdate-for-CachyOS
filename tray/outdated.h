// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QList>
#include <QSet>
#include <QStringList>

// A program this person started, once: a second start may be another instance,
// or may have gone to the first.
struct Instance {
    // The systemd unit it runs in, and the file of the program that unit
    // started.
    QString unit;
    QString program;
    // Its desktop file's name, or empty where it has none.
    QString application;
    // The files it was started with.
    QStringList documents;
    // A process that shows it is outdated.
    QString process;

    enum class Relation {
        None,
        Own,
        // In the same unit, and another program's: started from it, as from a
        // terminal, or sharing its process, as LibreOffice's programs do.
        Beside,
    };
    // To a process, or to a window of that process that names its program.
    Relation to(const QString &proc, qint64 process, const QString &window = {}) const;

    bool operator==(const Instance &) const = default;
};

struct OutdatedProgram {
    QString name;
    QList<Instance> instances;

    bool operator==(const OutdatedProgram &) const = default;
};

// What of this person's runs from files an update replaced since it started,
// and so runs the old version until it starts again.
struct Outdated {
    // As their desktop files name them, in order.
    QList<OutdatedProgram> programs;
    // Something no program a person opened accounts for: Plasma, or a service
    // of their session.
    bool desktop = false;
    // Processes that show it, one for each instance and one for the desktop:
    // while all do, the rest holds.
    QStringList processes;

    // proc is /proc, or a folder laid out as it is.
    static Outdated find(const QString &proc);
    // The same as find(), at next to no cost while nothing has restarted.
    static Outdated findAgain(const QString &proc, const Outdated &last);

    // Those of a terminal that runs something, which would end with it. Few
    // ask first.
    static QSet<QString> unitsWithJobs(const QString &proc);

    QStringList names() const;
};
