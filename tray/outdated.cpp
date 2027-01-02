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
#include <QUrl>

#include <algorithm>
#include <ctime>
#include <filesystem>
#include <fstream>
#include <optional>
#include <string>
#include <string_view>
#include <utility>

#include <unistd.h>

using namespace Qt::StringLiterals;

namespace
{
// Where packages install programs.
bool isInstalled(std::string_view path)
{
    return (path.starts_with("/usr/") && !path.starts_with("/usr/local/")) || path.starts_with("/opt/");
}

// Beside other programs, rather than in a folder of its own.
bool isInBin(const std::filesystem::path &program)
{
    const std::filesystem::path folder = program.parent_path();
    return folder.filename() == "bin" || folder == "/usr/lib";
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

    // Whether command, the first word of a desktop file's, is this program.
    bool isRunBy(const QString &command) const
    {
        const QString file = QStandardPaths::findExecutable(command);
        return !file.isEmpty() && std::filesystem::equivalent(QFile::encodeName(file).toStdString(), inside(program()), m_error);
    }

    // Whether it may be what command opened: a script may open anything, and a
    // small program such as Chromium's the one in the folder of its name.
    bool mayBeOpenedBy(const QString &command) const
    {
        QFile file(QStandardPaths::findExecutable(command));
        if (!isInstalled(program()) || !file.open(QIODevice::ReadOnly)) {
            return false;
        }
        const QString folder = fileName(std::filesystem::path(program()).parent_path().string());
        return file.read(2) == "#!" || folder == QFileInfo(command).fileName();
    }

    QString parent() const
    {
        return stat().value(1);
    }

    // The process that started its terminal's first, or empty where it has no
    // terminal.
    QString terminal(const QString &proc) const
    {
        const QStringList fields = stat();
        const bool hasTerminal = fields.value(4, u"0"_s) != u"0";
        return hasTerminal ? Process(proc, fields.value(3)).parent() : QString();
    }

    // A shell at its prompt, or what draws that: zsh's in CachyOS has a helper.
    bool isIdleShell() const
    {
        static const QRegularExpression shell(u"^(ba|da|fi|k|z)?sh$"_s);
        const QString name = fileName(m_program);
        if (name.startsWith(u"gitstatusd")) {
            return true;
        }
        const QStringList given = arguments();
        return shell.match(name).hasMatch() && std::ranges::all_of(given, [](const QString &argument) {
                   return argument.startsWith(u'-');
               });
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

    // The files of the person's own it was started with by command, which is
    // its desktop file's.
    QStringList documents(const QStringList &command) const
    {
        static const QRegularExpression takesFiles(u"^%[fFuU]$"_s);
        if (command.indexOf(takesFiles) < 0) {
            return {};
        }
        QStringList found;
        // What follows an option not in command may be its value.
        bool isValue = false;
        const QStringList given = arguments();
        for (const QString &argument : given) {
            if (argument.startsWith(u'-')) {
                isValue = argument != u"--" && !command.contains(argument);
                continue;
            }
            if (argument.isEmpty() || std::exchange(isValue, false) || command.contains(argument)) {
                continue;
            }
            const QUrl url(argument);
            const std::filesystem::path path = QFile::encodeName(url.isLocalFile() ? url.toLocalFile() : argument).toStdString();
            const std::filesystem::path whole = std::filesystem::read_symlink(m_folder / "cwd", m_error) / path;
            if (!isInstalled(whole.native()) && std::filesystem::exists(whole, m_error)) {
                found << QFile::decodeName(whole.c_str());
            }
        }
        return found;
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

    // From the third field on: the second, the name in brackets, may hold
    // spaces of its own.
    QStringList stat() const
    {
        std::ifstream file(m_folder / "stat");
        std::string line;
        std::getline(file, line);
        return QString::fromStdString(line.substr(line.rfind(')') + 1)).split(u' ', Qt::SkipEmptyParts);
    }

    std::optional<QDateTime> startTime() const
    {
        const QStringList fields = stat();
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
        const QStringList given = arguments();
        const auto script = std::ranges::find_if(given, [](const QString &argument) {
            return argument.startsWith(u'/');
        });
        if (script != given.cend()) {
            m_script = QFile::encodeName(*script).toStdString();
        }
    }

    // Without the first, its own name.
    QStringList arguments() const
    {
        QStringList found;
        std::ifstream file(m_folder / "cmdline");
        std::string argument;
        std::getline(file, argument, '\0');
        while (std::getline(file, argument, '\0')) {
            found << QFile::decodeName(argument.c_str());
        }
        return found;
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
        // Its desktop file's.
        QString id;
        QStringList command;
        // In menus. Those that are not are parts of the desktop.
        bool shown;

        QString program() const
        {
            return QFileInfo(command.value(0)).fileName();
        }

        // Some have two desktop files, under an old name and a new.
        bool isSameAs(const Application &other) const
        {
            return id == other.id || (program() == other.program() && command.sliced(1) == other.command.sliced(1));
        }
    };

    static std::optional<Application> withId(const QString &id)
    {
        if (id.isEmpty()) {
            return std::nullopt;
        }
        const QString file = QStandardPaths::locate(QStandardPaths::ApplicationsLocation, id + u".desktop"_s);
        return file.isEmpty() ? std::nullopt : read(file);
    }

    // The one that opens by running program and nothing more: with arguments
    // of its own, it may be one of several things program does.
    std::optional<Application> opening(const QString &program)
    {
        if (!m_read) {
            m_read = true;
            for (const QString &folder : QStandardPaths::standardLocations(QStandardPaths::ApplicationsLocation)) {
                QDirIterator files(folder, {u"*.desktop"_s}, QDir::Files, QDirIterator::Subdirectories);
                while (files.hasNext()) {
                    add(files.next());
                }
            }
        }
        const auto found = m_plain.constFind(program);
        return found == m_plain.constEnd() ? std::nullopt : std::optional(*found);
    }

private:
    static std::optional<Application> read(const QString &path)
    {
        const KDesktopFile file(path);
        const QString name = file.readName();
        QStringList command = QProcess::splitCommand(file.desktopGroup().readEntry("Exec"));
        if (QFileInfo(command.value(0)).fileName() == u"env") {
            const auto isVariable = [](const QString &word) {
                return word.contains(u'=');
            };
            command.erase(command.begin(), std::find_if_not(command.begin() + 1, command.end(), isVariable));
        }
        if (name.isEmpty() || command.isEmpty() || file.desktopGroup().readEntry("Hidden", false)) {
            return std::nullopt;
        }
        return Application{
            .name = name,
            // Not from file, which follows links: LibreOffice's are links to
            // files of other names.
            .id = QFileInfo(path).completeBaseName(),
            .command = command,
            .shown = !file.noDisplay(),
        };
    }

    void add(const QString &path)
    {
        const std::optional<Application> application = read(path);
        if (!application || !application->shown) {
            return;
        }
        const QStringList &command = application->command;
        const bool plain = std::all_of(command.cbegin() + 1, command.cend(), [](const QString &argument) {
            return argument.startsWith(u'%');
        });
        if (plain && !m_plain.contains(application->program())) {
            m_plain.insert(application->program(), *application);
        }
    }

    bool m_read = false;
    QHash<QString, Application> m_plain;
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

// Every process, or only owner's, oldest first, but this program's own, which
// starts again by itself once updated.
QStringList processesIn(const QString &proc, std::optional<uint> owner = std::nullopt)
{
    QList<qint64> pids;
    const QFileInfoList folders = QDir(proc).entryInfoList(QDir::Dirs | QDir::NoDotAndDotDot);
    for (const QFileInfo &folder : folders) {
        bool isProcess = false;
        const qint64 pid = folder.fileName().toLongLong(&isProcess);
        if (isProcess && (!owner || folder.ownerId() == *owner) && pid != QCoreApplication::applicationPid()) {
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

Instance::Relation Instance::to(const QString &proc, qint64 process, const QString &window) const
{
    const Process running(proc, QString::number(process));
    if (Unit(running.controlGroup()).name() != unit) {
        return Relation::None;
    }
    const std::filesystem::path other = running.program();
    const std::filesystem::path own = QFile::encodeName(program).toStdString();
    if (other != own && (other.parent_path() != own.parent_path() || isInBin(own))) {
        return Relation::Beside;
    }
    const auto named = Applications::withId(window);
    const auto ours = Applications::withId(application);
    return named && ours && !named->isSameAs(*ours) ? Relation::Beside : Relation::Own;
}

Outdated Outdated::find(const QString &proc)
{
    Outdated found;
    Applications applications;
    QSet<std::pair<QString, QString>> known;
    QHash<QString, QList<Instance>> programs;
    // Of each unit, the process that started the others.
    QHash<QString, QString> first;
    const QStringList processes = processesIn(proc, getuid());
    for (const QString &pid : processes) {
        const Process process(proc, pid);
        const Unit unit(process.controlGroup());
        if (!first.contains(unit.name())) {
            first.insert(unit.name(), pid);
        }
        if (unit.name().isEmpty() || known.contains({unit.name(), {}}) || !process.isOutdated()) {
            continue;
        }
        const QString program = fileName(process.program());
        auto application = unit.application();
        // Other units, as those of a session that gives programs none of
        // their own, may hold more than one.
        const bool alone = (application && application->shown) || unit.isProgram();
        QString name;
        if (application && application->shown) {
            name = application->name;
        } else if (const auto opened = applications.opening(program)) {
            application = opened;
            name = opened->name;
        } else if (process.isGone()) {
            continue;
        } else if (unit.isProgram()) {
            name = application ? application->name : program;
        }
        if (name.isEmpty()) {
            if (!found.desktop) {
                found.desktop = true;
                found.processes << pid;
            }
            continue;
        }
        const QString among = alone ? QString() : program;
        if (known.contains({unit.name(), among})) {
            continue;
        }
        known.insert({unit.name(), among});
        const Process started(proc, alone ? first.value(unit.name()) : pid);
        // It may be another's that has the unit to itself by now: Konsole
        // leaves there what its shell started.
        if (application && !started.isRunBy(application->command.first())) {
            const auto opened = applications.opening(fileName(started.program()));
            const bool isAnothers = opened && opened->program() != application->program();
            if (isAnothers || !started.mayBeOpenedBy(application->command.first())) {
                application.reset();
            }
        }
        programs[name] << Instance{
            .unit = unit.name(),
            .program = QFile::decodeName(started.program().c_str()),
            .application = application ? application->id : QString(),
            .documents = application ? started.documents(application->command) : QStringList(),
            .process = pid,
        };
        found.processes << pid;
    }
    for (const auto &[name, instances] : programs.asKeyValueRange()) {
        found.programs << OutdatedProgram{name, instances};
    }
    std::ranges::sort(found.programs, QCollator(), &OutdatedProgram::name);
    return found;
}

Outdated Outdated::findAgain(const QString &proc, const Outdated &last)
{
    const bool same = std::ranges::all_of(last.processes, [&proc](const QString &pid) {
        return Process(proc, pid).isOutdated();
    });
    return same ? last : find(proc);
}

QSet<QString> Outdated::unitsWithJobs(const QString &proc)
{
    QSet<QString> units;
    // Root's too, as sudo is.
    const QStringList processes = processesIn(proc);
    for (const QString &pid : processes) {
        const Process process(proc, pid);
        if (const QString terminal = process.terminal(proc); !terminal.isEmpty() && !process.isIdleShell()) {
            // Its own may be another: Konsole moves once its first shell has
            // started.
            units << Unit(Process(proc, terminal).controlGroup()).name();
        }
    }
    return units;
}

QStringList Outdated::names() const
{
    QStringList names;
    for (const OutdatedProgram &program : programs) {
        names << program.name;
    }
    return names;
}
