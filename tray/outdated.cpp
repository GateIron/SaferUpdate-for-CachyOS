// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "outdated.h"

#include <KConfigGroup>
#include <KDesktopFile>

#include <QCollator>
#include <QCoreApplication>
#include <QDateTime>
#include <QDir>
#include <QDirIterator>
#include <QFile>
#include <QFileInfo>
#include <QHash>
#include <QProcess>
#include <QRegularExpression>
#include <QSet>
#include <QStandardPaths>

#include <algorithm>
#include <ctime>
#include <filesystem>
#include <fstream>
#include <optional>
#include <string>
#include <string_view>

#include <unistd.h>

using namespace Qt::StringLiterals;

namespace
{
// Where packages install programs.
bool isInstalled(std::string_view path)
{
    return (path.starts_with("/usr/") && !path.starts_with("/usr/local/")) || path.starts_with("/opt/");
}

// Cuts off the kernel's mark of a file that was replaced or removed since it
// was opened.
bool cutDeleted(std::string_view &path)
{
    constexpr std::string_view mark = " (deleted)";
    if (!path.ends_with(mark)) {
        return false;
    }
    path.remove_suffix(mark.size());
    return true;
}

QString fileName(const std::string &path)
{
    return QFileInfo(QFile::decodeName(path.c_str())).fileName();
}

// One process of this person's, as proc shows it.
class Process
{
public:
    Process(const QString &proc, const QString &pid)
        : m_folder(QFile::encodeName(proc + u'/' + pid).toStdString())
        , m_ourUsr(QFile::encodeName(proc + u"/self/root/usr"_s).toStdString())
    {
        std::error_code error;
        m_program = std::filesystem::read_symlink(m_folder / "exe", error).string();
        std::string_view program = m_program;
        m_replaced = cutDeleted(program) && isInstalled(program);
        m_program.resize(program.size());
        findScript();
    }

    // The program's file: for one an interpreter runs, its script.
    const std::string &program() const
    {
        return m_script.empty() ? m_program : m_script;
    }

    // The program was uninstalled, not updated.
    bool isGone() const
    {
        return isInstalled(program()) && !std::filesystem::exists(inside(program()), m_error);
    }

    // The service asks the same of the system's services, in
    // crates/saferupdate-core/src/apply/restart.rs, which is root's to read
    // and not ours: a change to one is made to both.
    bool isOutdated() const
    {
        // A sandbox or a container, such as Flatpak's, has a /usr of its own,
        // which the computer's updates do not touch.
        return (m_replaced || scriptReplaced() || mapsReplaced()) && std::filesystem::equivalent(inside("/usr"), m_ourUsr, m_error);
    }

    // The control group, below which systemd keeps each unit's processes.
    QString controlGroup() const
    {
        std::ifstream file(m_folder / "cgroup");
        for (std::string line; std::getline(file, line);) {
            if (line.starts_with("0::")) {
                return QString::fromStdString(line.substr(3));
            }
        }
        return {};
    }

private:
    std::filesystem::path inside(const std::string &path) const
    {
        return m_folder / "root" / std::filesystem::path(path).relative_path();
    }

    // Only code: an update also replaces fonts, caches and locale archives,
    // which a program maps to read and takes up in its own time.
    bool mapsReplaced() const
    {
        std::ifstream file(m_folder / "maps");
        for (std::string line; std::getline(file, line);) {
            std::string_view path = line;
            if (!cutDeleted(path)) {
                continue;
            }
            // address perms offset device inode path
            const auto permissions = path.find(' ') + 1;
            const auto start = path.find('/');
            if (path.substr(permissions, 4).find('x') != std::string_view::npos && start != std::string_view::npos && isInstalled(path.substr(start))) {
                return true;
            }
        }
        return false;
    }

    // An interpreter reads its script and closes it, so only the times tell.
    bool scriptReplaced() const
    {
        if (!isInstalled(m_script)) {
            return false;
        }
        const QFileInfo script(QFile::decodeName(inside(m_script).c_str()));
        const std::optional<QDateTime> started = startTime();
        return started && script.exists() && script.metadataChangeTime() > *started;
    }

    std::optional<QDateTime> startTime() const
    {
        std::ifstream file(m_folder / "stat");
        std::string line;
        std::getline(file, line);
        // The second field, the name in brackets, may hold spaces of its own.
        const QStringList fields = QString::fromStdString(line.substr(line.rfind(')') + 1)).split(u' ', Qt::SkipEmptyParts);
        constexpr int startTimeField = 19;
        timespec sinceBoot{};
        if (fields.size() <= startTimeField || clock_gettime(CLOCK_BOOTTIME, &sinceBoot) != 0) {
            return std::nullopt;
        }
        const qint64 started = fields.at(startTimeField).toLongLong() / sysconf(_SC_CLK_TCK);
        return QDateTime::currentDateTime().addSecs(started - sinceBoot.tv_sec);
    }

    void findScript()
    {
        static const QRegularExpression interpreter(uR"(^((ba|da|fi|k|z)?sh|electron|gjs(-console)?|java|lua|node|perl|php|python|ruby)[\d.]*$)"_s);
        if (!interpreter.match(fileName(m_program)).hasMatch()) {
            return;
        }
        std::ifstream file(m_folder / "cmdline");
        std::string argument;
        std::getline(file, argument, '\0');
        while (std::getline(file, argument, '\0')) {
            if (argument.starts_with('/')) {
                m_script = argument;
                return;
            }
        }
    }

    std::filesystem::path m_folder;
    std::filesystem::path m_ourUsr;
    std::string m_program;
    std::string m_script;
    bool m_replaced = false;
    // Whatever cannot be read, as of a process that ended, says nothing.
    mutable std::error_code m_error;
};

// The programs with a desktop file, which are those a person knows by name.
class Applications
{
public:
    struct Application {
        QString name;
        // In menus. Those that are not are parts of the desktop.
        bool shown;
    };

    static std::optional<Application> withId(const QString &id)
    {
        const QString file = QStandardPaths::locate(QStandardPaths::ApplicationsLocation, id + u".desktop"_s);
        return file.isEmpty() ? std::nullopt : read(KDesktopFile(file));
    }

    // The name of the one that opens by running program and nothing more:
    // with arguments of its own, it may be one of several things program does.
    QString opening(const QString &program)
    {
        if (!m_read) {
            m_read = true;
            for (const QString &folder : QStandardPaths::standardLocations(QStandardPaths::ApplicationsLocation)) {
                QDirIterator files(folder, {u"*.desktop"_s}, QDir::Files, QDirIterator::Subdirectories);
                while (files.hasNext()) {
                    add(KDesktopFile(files.next()));
                }
            }
        }
        return m_names.value(program);
    }

private:
    static std::optional<Application> read(const KDesktopFile &file)
    {
        const QString name = file.readName();
        if (name.isEmpty() || file.desktopGroup().readEntry("Hidden", false)) {
            return std::nullopt;
        }
        return Application{name, !file.noDisplay()};
    }

    void add(const KDesktopFile &file)
    {
        const std::optional<Application> application = read(file);
        const QStringList command = QProcess::splitCommand(file.desktopGroup().readEntry("Exec"));
        const bool plain = !command.isEmpty() && std::all_of(command.cbegin() + 1, command.cend(), [](const QString &argument) {
            return argument.startsWith(u'%');
        });
        if (const QString program = QFileInfo(command.value(0)).fileName(); application && application->shown && plain && !m_names.contains(program)) {
            m_names.insert(program, application->name);
        }
    }

    bool m_read = false;
    QHash<QString, QString> m_names;
};

// A systemd unit of the person's session. Desktops start each program in one
// of its own, named after its desktop file:
// https://systemd.io/DESKTOP_ENVIRONMENTS/
class Unit
{
public:
    explicit Unit(const QString &controlGroup)
    {
        static const QRegularExpression unit(uR"(^/user\.slice/(?:.*/user@\d+\.service/)?(?:[^/]+\.slice/)*([^/]+\.(?:service|scope))(?:/|$))"_s);
        m_name = unit.match(controlGroup).captured(1);
    }

    // Empty for a process of the system's.
    const QString &name() const
    {
        return m_name;
    }

    // Opened as a program, by the person rather than as they signed in.
    bool isProgram() const
    {
        return m_name.startsWith(u"app-") && !m_name.endsWith(u"@autostart.service");
    }

    std::optional<Applications::Application> application() const
    {
        // app[-launcher]-id@random.service, app[-launcher]-id-random.scope,
        // or dbus-connection-id@number.service. An id's own dashes should be
        // escaped, and are not always.
        static const QRegularExpression pattern(uR"(^(?:app|dbus)-(.+)(?:@[^@]*\.service|-[^-]*\.scope)$)"_s);
        for (QString id = pattern.match(m_name).captured(1); !id.isEmpty(); id = id.section(u'-', 1)) {
            if (const auto application = Applications::withId(unescaped(id))) {
                return application;
            }
        }
        return std::nullopt;
    }

private:
    static QString unescaped(const QString &id)
    {
        QByteArray text = id.toUtf8();
        for (qsizetype at = 0; (at = text.indexOf("\\x", at)) >= 0; ++at) {
            text.replace(at, 4, QByteArray::fromHex(text.sliced(at).mid(2, 2)));
        }
        return QString::fromUtf8(text);
    }

    QString m_name;
};

// Every process of this person's, oldest first, but this program's own, which
// starts again by itself once updated.
QStringList processesIn(const QString &proc)
{
    QList<qint64> pids;
    const QFileInfoList folders = QDir(proc).entryInfoList(QDir::Dirs | QDir::NoDotAndDotDot);
    for (const QFileInfo &folder : folders) {
        bool isProcess = false;
        const qint64 pid = folder.fileName().toLongLong(&isProcess);
        if (isProcess && folder.ownerId() == getuid() && pid != QCoreApplication::applicationPid()) {
            pids << pid;
        }
    }
    std::ranges::sort(pids);
    QStringList names;
    for (const qint64 pid : std::as_const(pids)) {
        names << QString::number(pid);
    }
    return names;
}
}

Outdated Outdated::find(const QString &proc)
{
    Outdated found;
    Applications applications;
    QSet<QString> known;
    const QStringList processes = processesIn(proc);
    for (const QString &pid : processes) {
        const Process process(proc, pid);
        const Unit unit(process.controlGroup());
        if (unit.name().isEmpty() || known.contains(unit.name()) || !process.isOutdated()) {
            continue;
        }
        const QString program = fileName(process.program());
        const auto application = unit.application();
        QString name;
        if (application && application->shown) {
            name = application->name;
        } else if (const QString opened = applications.opening(program); !opened.isEmpty()) {
            name = opened;
        } else if (process.isGone()) {
            continue;
        } else if (unit.isProgram()) {
            name = application ? application->name : program;
        }
        // Other units, as those of a session that gives programs none of
        // their own, may hold more than one.
        if ((application && application->shown) || unit.isProgram()) {
            known.insert(unit.name());
        }
        if (name.isEmpty() ? found.desktop : found.programs.contains(name)) {
            continue;
        }
        if (name.isEmpty()) {
            found.desktop = true;
        } else {
            found.programs << name;
        }
        found.processes << pid;
    }
    std::ranges::sort(found.programs, QCollator());
    return found;
}

Outdated Outdated::findAgain(const QString &proc, const Outdated &last)
{
    const bool same = std::ranges::all_of(last.processes, [&proc](const QString &pid) {
        return Process(proc, pid).isOutdated();
    });
    return same ? last : find(proc);
}
