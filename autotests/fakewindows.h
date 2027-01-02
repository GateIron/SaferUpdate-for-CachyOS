// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "openwindows.h"

// Windows that open and close as a test says. Each has the number of its
// process, as do those that were asked to close, and brought forward.
class FakeWindows : public OpenWindows
{
    Q_OBJECT
    Q_PROPERTY(QList<qint64> closed MEMBER closed)
    Q_PROPERTY(QList<qint64> activated MEMBER activated)

public:
    using OpenWindows::OpenWindows;

    void follow() override;
    bool canClose() const override;
    QList<OpenWindow> all() const override;
    void close(quint64 id) override;
    void activate(quint64 id) override;

    // The windows there are now, by their processes, and what they name their
    // program.
    Q_INVOKABLE void set(const QList<qint64> &processes, const QString &application = {});

    QList<qint64> closed;
    QList<qint64> activated;

private:
    QList<OpenWindow> m_all;
};
