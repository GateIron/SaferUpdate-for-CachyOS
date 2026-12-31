// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "fakeproc.h"

#include <QDir>
#include <QFile>
#include <QFileInfo>

using namespace Qt::StringLiterals;

FakeProc::FakeProc()
{
    for (const char *program : {"edit", "daemon", "plasmashell", "python3.14", "script", "tool"}) {
        write(u"system/usr/bin/%1"_s.arg(QLatin1StringView(program)), {});
    }
    write(u"system/opt/web/web"_s, {});
    write(u"system/usr/share/applications/org.example.edit.desktop"_s, "[Desktop Entry]\nType=Application\nName=Editor\nExec=edit %U\n");
    write(u"system/usr/share/applications/org.example.daemon.desktop"_s, "[Desktop Entry]\nType=Application\nName=Daemon\nExec=daemon\nNoDisplay=true\n");
    write(u"system/usr/share/applications/web-browser.desktop"_s, "[Desktop Entry]\nType=Application\nName=Web Browser\nExec=/usr/bin/web %U\n");
    qputenv("XDG_DATA_DIRS", (m_dir.filePath(u"system/usr/share"_s) + u':' + qEnvironmentVariable("XDG_DATA_DIRS", u"/usr/local/share:/usr/share"_s)).toUtf8());

    QDir(m_dir.path()).mkpath(u"sandbox/usr"_s);
    QDir(m_dir.path()).mkpath(u"proc/self"_s);
    QFile::link(m_dir.filePath(u"system"_s), m_dir.filePath(u"proc/self/root"_s));
}

QString FakeProc::path() const
{
    return m_dir.filePath(u"proc"_s);
}

QString FakeProc::start(const Process &process)
{
    const QString pid = QString::number(++m_last);
    const QString folder = u"proc/%1/"_s.arg(pid);
    write(folder + u"cgroup"_s, "0::" + process.controlGroup.toUtf8() + '\n');
    const QString permissions = process.permissions.isEmpty() ? u"r-xp"_s : process.permissions;
    write(folder + u"maps"_s, u"7f00-7f01 %1 00001000 00:1b 42    %2\n"_s.arg(permissions, process.mapped).toUtf8());
    write(folder + u"cmdline"_s, process.command.join(QChar(u'\0')).toUtf8() + '\0');
    // Started with the computer, and so before any file here was written.
    write(folder + u"stat"_s, "1 (a name) S" + QByteArray(" 0").repeated(49) + '\n');
    QFile::link(process.program, m_dir.filePath(folder + u"exe"_s));
    QFile::link(m_dir.filePath(process.sandboxed ? u"sandbox"_s : u"system"_s), m_dir.filePath(folder + u"root"_s));
    return pid;
}

void FakeProc::end(const QString &pid)
{
    QDir(m_dir.filePath(u"proc/"_s + pid)).removeRecursively();
}

void FakeProc::write(const QString &file, const QByteArray &text)
{
    const QString path = m_dir.filePath(file);
    QFile out(path);
    if (!QDir().mkpath(QFileInfo(path).path()) || !out.open(QIODevice::WriteOnly) || out.write(text) != text.size()) {
        qFatal("cannot write %s", qPrintable(path));
    }
}
