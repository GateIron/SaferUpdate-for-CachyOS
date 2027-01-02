// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QStringList>
#include <QTemporaryDir>

// A folder laid out as /proc is, and a system for its processes to run in,
// whose desktop files this program then finds before the machine's:
//   org.example.edit    Editor, which runs edit
//   org.example.daemon  Daemon, in no menu
//   org.example.notes   Notes, which runs env NOTES=1 edit -b, a link to another name
//   org.example.link    Link, which runs link, a link to edit
//   web-browser         Web Browser, which runs web, a script
// What opens a program again, kstart, only notes what it is asked.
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
        QString parent = QStringLiteral("0");
        // Of one in a terminal, the first process there. itself() if it is that.
        QString session = {};
    };

    FakeProc();

    static QString itself();

    QString path() const;
    // Where its processes run, with a file in it named "a letter.txt".
    QString home() const;
    // The arguments of each program opened again, oldest first.
    QStringList opened() const;
    // Its process ID.
    QString start(const Process &process);
    void end(const QString &pid);

private:
    void writeProgram(const QString &name, const QByteArray &text) const;
    void write(const QString &file, const QByteArray &text) const;

    QTemporaryDir m_dir;
    int m_last = 0;
};
