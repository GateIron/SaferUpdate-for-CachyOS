// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "distribution.h"

#include <KOSRelease>

using namespace Qt::StringLiterals;

Distribution::Distribution(QObject *parent)
    : Distribution(QString(), parent)
{
}

Distribution::Distribution(const QString &osRelease, QObject *parent)
    : QObject(parent)
{
    const KOSRelease release(osRelease);
    const bool archBased = release.id() == "arch"_L1 || release.idLike().contains("arch"_L1);
    m_name = archBased ? release.name() : QString();
    m_measured = release.id() == "cachyos"_L1;
}

QString Distribution::name() const
{
    return m_name;
}

bool Distribution::isMeasured() const
{
    return m_measured;
}
