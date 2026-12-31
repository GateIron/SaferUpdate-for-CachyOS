// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QStringList>

// What of this person's runs from files an update replaced since it started,
// and so runs the old version until it starts again.
struct Outdated {
    // As their desktop files name them, in order.
    QStringList programs;
    // Something no program a person opened accounts for: Plasma, or a service
    // of their session.
    bool desktop = false;
    // Processes that show it, at least one for each of these: while all do,
    // the rest holds.
    QStringList processes;

    // proc is /proc, or a folder laid out as it is.
    static Outdated find(const QString &proc);
    // The same as find(), at next to no cost while nothing has restarted.
    static Outdated findAgain(const QString &proc, const Outdated &last);
};
