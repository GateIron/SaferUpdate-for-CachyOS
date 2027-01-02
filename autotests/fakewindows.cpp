// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "fakewindows.h"

void FakeWindows::follow()
{
}

bool FakeWindows::canClose() const
{
    return true;
}

QList<OpenWindow> FakeWindows::all() const
{
    return m_all;
}

void FakeWindows::close(quint64 id)
{
    closed << qint64(id);
}

void FakeWindows::activate(quint64 id)
{
    activated << qint64(id);
}

void FakeWindows::set(const QList<qint64> &processes, const QString &application)
{
    m_all.clear();
    for (const qint64 process : processes) {
        m_all << OpenWindow{quint64(process), process, application};
    }
    Q_EMIT changed();
}

#include "moc_fakewindows.cpp"
