// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "outdated.h"
#include "fakeproc.h"

#include <QTest>

using namespace Qt::StringLiterals;

class OutdatedTest : public QObject
{
    Q_OBJECT

private Q_SLOTS:
    void test_data();
    void test();
    void staysUntilAllRestart();
    void documents_data();
    void documents();
    void tellsProgramsApart();
};

void OutdatedTest::test_data()
{
    using Process = FakeProc::Process;
    const QString session = u"/user.slice/user-1000.slice/user@1000.service"_s;
    const QString app = session + u"/app.slice/"_s;
    const QString replaced = u"/usr/lib/libssl.so.3 (deleted)"_s;

    QTest::addColumn<QList<Process>>("processes");
    QTest::addColumn<QStringList>("programs");
    QTest::addColumn<bool>("desktop");

    const auto row = [](const char *name, const QList<Process> &processes, const QStringList &programs, bool desktop = false) {
        QTest::newRow(name) << processes << programs << desktop;
    };
    row("nothing replaced", {{app + u"app-org.example.edit@1.service"_s, u"/usr/bin/edit"_s, u"/usr/lib/libssl.so.3"_s}}, {});
    row("a library replaced", {{app + u"app-org.example.edit@1.service"_s, u"/usr/bin/edit"_s, replaced}}, {u"Editor"_s});
    row("the program replaced", {{app + u"app-org.example.edit@1.service"_s, u"/usr/bin/edit (deleted)"_s}}, {u"Editor"_s});
    row("only data replaced", {{app + u"app-org.example.edit@1.service"_s, u"/usr/bin/edit"_s, u"/usr/share/fonts/a.ttf (deleted)"_s, u"r--p"_s}}, {});
    row("memory with no file", {{app + u"app-org.example.edit@1.service"_s, u"/usr/bin/edit"_s, u"/memfd:jit (deleted)"_s}}, {});
    row("a program that updates itself",
        {{app + u"app-org.example.edit@1.service"_s, u"/home/a/.local/edit (deleted)"_s, u"/home/a/.local/edit.so (deleted)"_s}},
        {});
    row("many processes and names, one program",
        {{app + u"app-web\\x2dbrowser@1.service"_s, u"/opt/web/crash (deleted)"_s},
         {app + u"app-org.engine.Engine-42.scope"_s, u"/opt/web/web (deleted)"_s},
         {app + u"app-org.engine.Engine-42.scope"_s, u"/opt/web/web (deleted)"_s}},
        {u"Web Browser"_s});
    row("a launcher's name before the program's", {{app + u"app-gnome-org.example.edit-42.scope"_s, u"/usr/bin/edit"_s, replaced}}, {u"Editor"_s});
    row("started over D-Bus", {{session + u"/session.slice/dbus-:1.2-org.example.edit@0.service"_s, u"/usr/bin/edit"_s, replaced}}, {u"Editor"_s});
    row("run in a terminal", {{app + u"app-org.example.edit-42.scope/tab(43).scope"_s, u"/usr/bin/tool"_s, replaced}}, {u"Editor"_s});
    row("no desktop file", {{app + u"app-tool-42.scope"_s, u"/usr/bin/tool"_s, replaced}}, {u"tool"_s});
    row("uninstalled", {{app + u"app-gone-42.scope"_s, u"/usr/bin/gone (deleted)"_s}}, {});
    row("a session with no units",
        {{u"/user.slice/user-1000.slice/session-3.scope"_s, u"/usr/bin/edit"_s, replaced},
         {u"/user.slice/user-1000.slice/session-3.scope"_s, u"/usr/bin/tool"_s, replaced}},
        {u"Editor"_s},
        true);
    row("the desktop", {{session + u"/session.slice/plasma-plasmashell.service"_s, u"/usr/bin/plasmashell (deleted)"_s}}, {}, true);
    row("started with the desktop, and in no menu", {{app + u"app-org.example.daemon@autostart.service"_s, u"/usr/bin/daemon"_s, replaced}}, {}, true);
    row("a service of the system's", {{u"/system.slice/sync@a.service"_s, u"/usr/bin/tool"_s, replaced}}, {});
    row("a sandbox", {{app + u"app-flatpak-org.example.edit-42.scope"_s, u"/usr/bin/edit (deleted)"_s, {}, {}, {}, true}}, {});
    row("a script replaced", {{app + u"app-tool-42.scope"_s, u"/usr/bin/python3.14"_s, {}, {}, {u"python3"_s, u"-I"_s, u"/usr/bin/script"_s}}}, {u"script"_s});
    row("a file replaced that no interpreter runs", {{app + u"app-tool-42.scope"_s, u"/usr/bin/tool"_s, {}, {}, {u"tool"_s, u"/usr/bin/script"_s}}}, {});
}

void OutdatedTest::test()
{
    QFETCH(const QList<FakeProc::Process>, processes);
    FakeProc proc;
    for (const FakeProc::Process &process : processes) {
        proc.start(process);
    }

    const Outdated found = Outdated::find(proc.path());

    QTEST(found.names(), "programs");
    QTEST(found.desktop, "desktop");
}

void OutdatedTest::staysUntilAllRestart()
{
    FakeProc proc;
    const FakeProc::Process process{u"/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.example.edit-42.scope"_s, u"/usr/bin/edit (deleted)"_s};
    const QString first = proc.start(process);
    const QString second = proc.start(process);

    Outdated found = Outdated::findAgain(proc.path(), Outdated::find(proc.path()));
    QCOMPARE(found.names(), QStringList{u"Editor"_s});
    proc.end(first);
    found = Outdated::findAgain(proc.path(), found);
    QCOMPARE(found.names(), QStringList{u"Editor"_s});
    proc.end(second);
    found = Outdated::findAgain(proc.path(), found);
    QCOMPARE(found.names(), QStringList());
}

void OutdatedTest::documents_data()
{
    const QString letter = u"a letter.txt"_s;
    QTest::addColumn<QString>("id");
    QTest::addColumn<QString>("program");
    QTest::addColumn<QStringList>("arguments");
    // In home().
    QTest::addColumn<QStringList>("documents");

    const QString editor = u"org.example.edit"_s;
    const QString edit = u"edit"_s;
    QTest::newRow("none") << editor << edit << QStringList() << QStringList();
    QTest::newRow("a file") << editor << edit << QStringList{letter} << QStringList{letter};
    QTest::newRow("a file there no longer") << editor << edit << QStringList{u"gone.txt"_s} << QStringList();
    QTest::newRow("a web address") << editor << edit << QStringList{u"https://example.org/a"_s} << QStringList();
    QTest::newRow("the program's own file") << editor << edit << QStringList{u"/usr/bin/env"_s} << QStringList();
    QTest::newRow("an option's value") << editor << edit << QStringList{u"--settings"_s, letter} << QStringList();
    QTest::newRow("after an option its desktop file has") << u"org.example.notes"_s << edit << QStringList{u"-b"_s, letter} << QStringList{letter};
    QTest::newRow("after the options") << editor << edit << QStringList{u"--new"_s, u"--"_s, letter} << QStringList{letter};
    QTest::newRow("a program its desktop file has a link to") << u"org.example.link"_s << edit << QStringList{letter} << QStringList{letter};
    QTest::newRow("a program that takes none") << u"org.example.daemon"_s << u"daemon"_s << QStringList{letter} << QStringList();
}

void OutdatedTest::documents()
{
    QFETCH(const QString, id);
    QFETCH(const QString, program);
    QFETCH(const QStringList, arguments);
    QFETCH(const QStringList, documents);
    FakeProc proc;
    proc.start({u"/user.slice/app-%1@1.service"_s.arg(id), u"/usr/bin/%1 (deleted)"_s.arg(program), {}, {}, QStringList{program} + arguments});

    const Outdated found = Outdated::find(proc.path());

    QCOMPARE(found.programs.size(), 1);
    QCOMPARE(found.programs.first().instances.first().application, id);
    QStringList expected;
    for (const QString &document : documents) {
        expected << proc.home() + u'/' + document;
    }
    QCOMPARE(found.programs.first().instances.first().documents, expected);
}

void OutdatedTest::tellsProgramsApart()
{
    FakeProc proc;
    const QString unit = u"app-org.example.edit@1.service"_s;
    const auto relation = [&](const QString &program, const QString &other) {
        const QString pid = proc.start({u"/user.slice/"_s + unit, other});
        return Instance{unit, program, {}, {}, {}}.to(proc.path(), pid.toLongLong());
    };
    QCOMPARE(relation(u"/opt/web/web"_s, u"/opt/web/crash"_s), Instance::Relation::Own);
    QCOMPARE(relation(u"/home/a/bin/web"_s, u"/home/a/bin/tool"_s), Instance::Relation::Beside);
}

QTEST_GUILESS_MAIN(OutdatedTest)

#include "outdatedtest.moc"
