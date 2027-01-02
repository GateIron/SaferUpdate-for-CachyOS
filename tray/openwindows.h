// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QList>
#include <QObject>
#include <QString>

struct OpenWindow {
    quint64 id;
    // That it belongs to.
    qint64 process;
    // As it names its program, most often by the desktop file.
    QString application;
};

// The windows open on the desktop.
class OpenWindows : public QObject
{
    Q_OBJECT

public:
    using QObject::QObject;

    // From now on. Until then, and where the desktop tells of none, they
    // cannot be closed here.
    virtual void follow() = 0;
    virtual bool canClose() const = 0;
    // Oldest first.
    virtual QList<OpenWindow> all() const = 0;
    // Asks one to close, as its own close button does.
    virtual void close(quint64 id) = 0;
    // Brings one forward.
    virtual void activate(quint64 id) = 0;

Q_SIGNALS:
    void changed();
};
