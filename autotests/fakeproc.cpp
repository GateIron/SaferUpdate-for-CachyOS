// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "fakeproc.h"

#include <QDir>
#include <QFile>
#include <QFileInfo>

using namespace Qt::StringLiterals;

FakeProc::FakeProc()
{
    for (const char *program : {"bash", "edit", "daemon", "plasmashell", "python3.14", "script", "tool"}) {
        writeProgram(QLatin1StringView(program), {});
    }
    writeProgram(u"web"_s, "#!/bin/sh\n");
    QFile::link(m_dir.filePath(u"system/usr/bin/edit"_s), m_dir.filePath(u"system/usr/bin/link"_s));
    writeProgram(u"kstart"_s, "#!/bin/sh\necho \"$*\" >> '" + QFile::encodeName(m_dir.filePath(u"opened"_s)) + "'\n");
    qputenv("PATH", (m_dir.filePath(u"system/usr/bin"_s) + u':' + qEnvironmentVariable("PATH")).toUtf8());
    write(u"system/opt/web/web"_s, {});
    write(u"system/usr/share/applications/org.example.edit.desktop"_s, "[Desktop Entry]\nType=Application\nName=Editor\nExec=edit %U\n");
    write(u"system/usr/share/applications/org.example.daemon.desktop"_s, "[Desktop Entry]\nType=Application\nName=Daemon\nExec=daemon\nNoDisplay=true\n");
    write(u"system/usr/share/applications/org.example.link.desktop"_s, "[Desktop Entry]\nType=Application\nName=Link\nExec=link %U\n");
    write(u"system/usr/lib/notes/notes.desktop"_s, "[Desktop Entry]\nType=Application\nName=Notes\nExec=env NOTES=1 edit -b %F\n");
    write(u"system/usr/share/applications/web-browser.desktop"_s, "[Desktop Entry]\nType=Application\nName=Web Browser\nExec=web %U\n");
    qputenv("XDG_DATA_DIRS", (m_dir.filePath(u"system/usr/share"_s) + u':' + qEnvironmentVariable("XDG_DATA_DIRS", u"/usr/local/share:/usr/share"_s)).toUtf8());

    QFile::link(m_dir.filePath(u"system/usr/lib/notes/notes.desktop"_s), m_dir.filePath(u"system/usr/share/applications/org.example.notes.desktop"_s));
    write(u"home/a letter.txt"_s, {});

    QDir(m_dir.path()).mkpath(u"sandbox/usr"_s);
    QDir(m_dir.path()).mkpath(u"proc/self"_s);
    QFile::link(m_dir.filePath(u"system"_s), m_dir.filePath(u"proc/self/root"_s));
}

QString FakeProc::itself()
{
    return u"itself"_s;
}

QString FakeProc::path() const
{
    return m_dir.filePath(u"proc"_s);
}

QString FakeProc::home() const
{
    return m_dir.filePath(u"home"_s);
}

QStringList FakeProc::opened() const
{
    QFile file(m_dir.filePath(u"opened"_s));
    return file.open(QIODevice::ReadOnly) ? QString::fromUtf8(file.readAll()).split(u'\n', Qt::SkipEmptyParts) : QStringList();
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
    const QString terminal = process.session.isEmpty() ? u"0 0"_s : (process.session == itself() ? pid : process.session) + u" 34816"_s;
    write(folder + u"stat"_s, u"1 (a name) S %1 0 %2"_s.arg(process.parent, terminal).toUtf8() + QByteArray(" 0").repeated(45) + '\n');
    QFile::link(process.program, m_dir.filePath(folder + u"exe"_s));
    QFile::link(m_dir.filePath(process.sandboxed ? u"sandbox"_s : u"system"_s), m_dir.filePath(folder + u"root"_s));
    QFile::link(home(), m_dir.filePath(folder + u"cwd"_s));
    return pid;
}

void FakeProc::end(const QString &pid)
{
    QDir(m_dir.filePath(u"proc/"_s + pid)).removeRecursively();
}

void FakeProc::writeProgram(const QString &name, const QByteArray &text) const
{
    const QString file = u"system/usr/bin/"_s + name;
    write(file, text);
    QFile::setPermissions(m_dir.filePath(file), QFile::ReadOwner | QFile::ExeOwner);
}

void FakeProc::write(const QString &file, const QByteArray &text) const
{
    const QString path = m_dir.filePath(file);
    QFile out(path);
    if (!QDir().mkpath(QFileInfo(path).path()) || !out.open(QIODevice::WriteOnly) || out.write(text) != text.size()) {
        qFatal("cannot write %s", qPrintable(path));
    }
}
