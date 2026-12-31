// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QStringList>
#include <QTemporaryDir>

// A folder laid out as /proc is, and a system for its processes to run in,
// whose desktop files this program then finds before the machine's:
//   org.example.edit    Editor, which runs edit
//   org.example.daemon  Daemon, in no menu
//   web-browser         Web Browser, which runs web
class FakeProc
{
public:
    struct Process {
        QString controlGroup;
        // As the kernel gives them: a file replaced ends in " (deleted)".
        QString program;
        QString mapped = {};
        QString permissions = {};
        QStringList command = {};
        bool sandboxed = false;
    };

    FakeProc();

    QString path() const;
    // Its process ID.
    QString start(const Process &process);
    void end(const QString &pid);

private:
    void write(const QString &file, const QByteArray &text);

    QTemporaryDir m_dir;
    int m_last = 0;
};
