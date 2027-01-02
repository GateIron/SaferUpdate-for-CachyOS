// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "restarts.h"
#include "fakeproc.h"
#include "fakewindows.h"

#include <QTest>

using namespace Qt::StringLiterals;
using namespace std::chrono_literals;

class RestartsTest : public QObject
{
    Q_OBJECT

private Q_SLOTS:
    void test();
    void leavesAnotherProgramOpen();
};

using Step = Restarts::Step;
constexpr Restarts::Patience patience{.closes = 200ms, .ends = 400ms, .answers = 2s};

void RestartsTest::test()
{
    FakeProc proc;
    const auto start = [&proc](const QString &id, const QStringList &command) {
        return proc.start({u"/user.slice/app-%1@1.service"_s.arg(id), u"/usr/bin/edit (deleted)"_s, {}, {}, command});
    };
    const QString closes = start(u"org.example.edit"_s, {u"edit"_s, u"a letter.txt"_s});
    const QString asks = start(u"org.example.notes"_s, {u"edit"_s});
    const QString stays = start(u"web-browser"_s, {u"web"_s});
    const QList<OutdatedProgram> programs = Outdated::find(proc.path()).programs;
    QCOMPARE(programs.size(), 3);

    FakeWindows windows;
    windows.set({closes.toLongLong(), asks.toLongLong(), stays.toLongLong()});
    Restarts restarts(proc.path(), &windows, patience);
    for (const OutdatedProgram &program : programs) {
        restarts.begin(program);
    }
    QCOMPARE(windows.closed.size(), 3);

    // One closes and ends, and opens again with its file. Not sooner: its
    // old version would take the file.
    windows.set({asks.toLongLong(), stays.toLongLong()});
    restarts.follow(true);
    QCOMPARE(restarts.step(u"Editor"_s), Step::Closing);
    QCOMPARE(proc.opened(), QStringList());
    proc.end(closes);
    restarts.follow(true);
    QCOMPARE(restarts.step(u"Editor"_s), Step::None);
    QTRY_COMPARE(proc.opened(), QStringList{u"--application org.example.edit --url file://%1/a%20letter.txt"_s.arg(proc.home())});

    // One keeps a window open to ask, and is brought forward once.
    windows.set({asks.toLongLong()});
    QTRY_COMPARE_WITH_TIMEOUT((restarts.follow(true), restarts.step(u"Notes"_s)), Step::Asking, 1000);
    restarts.follow(true);
    QCOMPARE(windows.activated, QList{asks.toLongLong()});

    // One has no window left, and runs on. Nobody reads that once this
    // window has closed.
    QCOMPARE(restarts.step(u"Web Browser"_s), Step::Closing);
    QTRY_COMPARE_WITH_TIMEOUT((restarts.follow(true), restarts.step(u"Web Browser"_s)), Step::InBackground, 1500);
    restarts.follow(false);
    QCOMPARE(restarts.step(u"Web Browser"_s), Step::None);

    // Kept open, a program is not opened again when it closes later.
    QCOMPARE(restarts.step(u"Notes"_s), Step::Asking);
    restarts.giveUpAsking();
    QVERIFY(restarts.isEmpty());
    windows.set({});
    proc.end(asks);
    proc.end(stays);
    restarts.follow(true);
    QCOMPARE(proc.opened().size(), 1);
}

void RestartsTest::leavesAnotherProgramOpen()
{
    FakeProc proc;
    const QString unit = u"/user.slice/app-org.example.edit@1.service"_s;
    const qint64 launcher = proc.start({unit, u"/usr/bin/edit (deleted)"_s}).toLongLong();
    const qint64 game = proc.start({unit, u"/usr/bin/tool (deleted)"_s}).toLongLong();
    const QList<OutdatedProgram> programs = Outdated::find(proc.path()).programs;
    QCOMPARE(programs.size(), 1);

    FakeWindows windows;
    windows.set({launcher, game});
    Restarts restarts(proc.path(), &windows, patience);
    restarts.begin(programs.first());
    QCOMPARE(windows.closed, QList{launcher});

    // One kept open is let be in time.
    QTRY_VERIFY_WITH_TIMEOUT((restarts.follow(true), restarts.isEmpty()), 4000);
    proc.end(QString::number(launcher));
    restarts.follow(true);
    QCOMPARE(proc.opened(), QStringList());
}

QTEST_GUILESS_MAIN(RestartsTest)

#include "restartstest.moc"
