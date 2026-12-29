// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "mockservice.h"
#include "privatebus.h"

#include <QCoreApplication>
#include <QDBusConnection>
#include <QDBusConnectionInterface>
#include <QDBusInterface>
#include <QFile>
#include <QProcess>
#include <QTemporaryDir>
#include <QTest>

#include <memory>

using namespace Qt::StringLiterals;

// The program itself, copied where the test can replace it with a new
// build: a script that notes how it was run.
class RelaunchTest : public QObject
{
    Q_OBJECT

public:
    explicit RelaunchTest(const QString &busAddress)
        : m_busAddress(busAddress)
    {
    }

private Q_SLOTS:
    void init()
    {
        m_mock = std::make_unique<MockService>(m_busAddress, QStringLiteral(TEST_DATA_DIR));
        m_mock->reset();
        m_mock->setPlan(u"ready.plan.json"_s);
        m_dir = std::make_unique<QTemporaryDir>();
        QVERIFY(QFile::copy(QStringLiteral(TRAY), installed()));
    }

    void cleanup()
    {
        m_tray.kill();
        m_tray.waitForFinished();
        m_mock.reset();
    }

    void aWindowOpenedOnceTheBuildWasReplacedIsTheNewOnes()
    {
        start({u"--tray"_s});
        QCOMPARE(m_mock->calls(), QStringList());
        replace();
        start({});

        QTRY_COMPARE(ranWith(), u"[]"_s);
    }

    void openingTheWindowUpdatesItselfAndRunsTheNewBuildOpen()
    {
        m_mock->setUpdatesItself(true);
        start({});
        QTRY_COMPARE_WITH_TIMEOUT(m_mock->calls(), QStringList{u"UpdateItself"_s}, 15000);
        replace();

        m_mock->finish();

        // Sooner than what any other operation's end waits for.
        QTRY_COMPARE_WITH_TIMEOUT(ranWith(), u"[]"_s, 1500);
    }

    void anInstallThatAsksForAPasswordIsNotCutOff()
    {
        QVERIFY(QFile::remove(installed()));
        QVERIFY(QFile::copy(QStringLiteral(INSTALLING_TRAY), installed()));
        m_mock->setUpdatesItself(true);
        m_mock->setAsks(true);
        start({});
        QTRY_COMPARE_WITH_TIMEOUT(m_mock->calls(), (QStringList{u"UpdateItself"_s, u"Install()"_s}), 15000);
        replace();

        m_mock->finish();

        QTest::qWait(2500);
        QCOMPARE(ranWith(), QString());

        m_mock->answer();

        QTRY_COMPARE(ranWith(), u"[]"_s);
    }

    void aBuildInstalledWithTheWindowClosedRunsInTheTray()
    {
        start({u"--tray"_s});
        replace();
        m_mock->setState(u"updating"_s);
        QTest::qWait(2500);
        QCOMPARE(ranWith(), QString());

        m_mock->setState(u"idle"_s);

        QTRY_COMPARE(ranWith(), u"[--tray]"_s);
    }

    // Installed by the scheduled update, which the service has not ended.
    void aWindowOpenedWhileItUpdatesItselfStaysUntilThatEnds()
    {
        m_mock->setState(u"updating_itself"_s);
        start({u"--tray"_s});
        replace();
        start({});
        QTRY_COMPARE_WITH_TIMEOUT(m_mock->calls(), QStringList{u"UpdateItself"_s}, 15000);
        QTest::qWait(500);
        QCOMPARE(ranWith(), QString());

        m_mock->setState(u"idle"_s);

        QTRY_COMPARE(ranWith(), u"[]"_s);
    }

    void aWindowOpenedWhileAnotherRunsChecksOnceThatIsOver()
    {
        m_mock->setPlan({});
        m_mock->setState(u"updating_itself"_s);
        start({});
        QTRY_COMPARE_WITH_TIMEOUT(m_mock->calls(), QStringList{u"UpdateItself"_s}, 15000);
        QTest::qWait(2500);
        QCOMPARE(m_mock->calls(), QStringList{u"UpdateItself"_s});

        m_mock->setState(u"idle"_s);

        QTRY_COMPARE(m_mock->calls(), (QStringList{u"UpdateItself"_s, u"Check"_s}));
    }

    void aNewBuildThatDoesNotStartLeavesThisOneRunning()
    {
        start({u"--tray"_s});
        replace("no program");

        start({});

        QTRY_COMPARE_WITH_TIMEOUT(m_mock->calls(), QStringList{u"UpdateItself"_s}, 15000);
        QCOMPARE(QDBusConnection::sessionBus().interface()->servicePid(name).value(), uint(m_tray.processId()));
    }

    void theNewBuildTakesTheOldOnesName()
    {
        start({u"--tray"_s});
        const qint64 process = m_tray.processId();
        const QString before = QDBusConnection::sessionBus().interface()->serviceOwner(name);
        QVERIFY(QFile::remove(installed()));
        QVERIFY(QFile::copy(QStringLiteral(TRAY), installed()));

        start({});

        // Its window open, it asks as the other would have.
        QTRY_COMPARE_WITH_TIMEOUT(m_mock->calls(), QStringList{u"UpdateItself"_s}, 15000);
        QVERIFY(QDBusConnection::sessionBus().interface()->serviceOwner(name) != before);
        QCOMPARE(QDBusConnection::sessionBus().interface()->servicePid(name).value(), uint(process));
    }

    void aWindowWithNothingToShowChecks()
    {
        m_mock->setPlan({});
        start({});
        QTRY_COMPARE_WITH_TIMEOUT(m_mock->calls(), (QStringList{u"UpdateItself"_s, u"Check"_s}), 15000);
    }

    // As the version before this one still running does, not knowing the call.
    void aServiceThatCannotUpdateItselfIsAskedToCheck()
    {
        m_mock->setPlan({});
        m_mock->refuseNext(u"org.freedesktop.DBus.Error.UnknownMethod"_s);
        start({});
        QTRY_COMPARE_WITH_TIMEOUT(m_mock->calls(), (QStringList{u"UpdateItself"_s, u"Check"_s}), 15000);
    }

    void aPlanTheBuildBeforeKeptIsCheckedAgain()
    {
        m_mock->setPlan(u"no-sets.plan.json"_s);
        start({});
        QTRY_COMPARE_WITH_TIMEOUT(m_mock->calls(), (QStringList{u"UpdateItself"_s, u"Check"_s}), 15000);
    }

    void aWindowWithAPlanChecksOnlyForItself()
    {
        start({});
        QTRY_COMPARE_WITH_TIMEOUT(m_mock->calls(), QStringList{u"UpdateItself"_s}, 15000);
        QTest::qWait(500);
        QCOMPARE(m_mock->calls(), QStringList{u"UpdateItself"_s});
    }

private:
    QString installed() const
    {
        return m_dir->filePath(u"saferupdate-tray"_s);
    }

    // Starts the program, or, while one runs, asks that one to open.
    void start(const QStringList &arguments)
    {
        if (m_tray.state() != QProcess::NotRunning) {
            QDBusInterface running(name, u"/com/gateiron/saferupdate_tray"_s, u"org.freedesktop.Application"_s, QDBusConnection::sessionBus());
            running.asyncCall(u"Activate"_s, QVariantMap());
            return;
        }
        m_tray.setProcessChannelMode(QProcess::ForwardedChannels);
        m_tray.start(installed(), arguments);
        QTRY_VERIFY_WITH_TIMEOUT(QDBusConnection::sessionBus().interface()->isServiceRegistered(name), 15000);
    }

    // As pacman does: the file is another, under the same name.
    void replace(const char *contents = "#!/bin/sh\nprintf '[%s]' \"$*\" > \"$0.ran\"\nexec sleep 60\n")
    {
        QFile script(installed() + u".new"_s);
        QVERIFY(script.open(QIODevice::WriteOnly));
        script.write(contents);
        script.close();
        script.setPermissions(QFile::ReadOwner | QFile::WriteOwner | QFile::ExeOwner);
        QVERIFY(QFile::remove(installed()));
        QVERIFY(script.rename(installed()));
    }

    // The options the new build ran with, or empty if it has not.
    QString ranWith() const
    {
        QFile file(installed() + u".ran"_s);
        return file.open(QIODevice::ReadOnly) ? QString::fromUtf8(file.readAll()) : QString();
    }

    const QString name = u"com.gateiron.saferupdate-tray"_s;
    const QString m_busAddress;
    std::unique_ptr<MockService> m_mock;
    std::unique_ptr<QTemporaryDir> m_dir;
    QProcess m_tray;
};

int main(int argc, char *argv[])
{
    qputenv("QT_QPA_PLATFORM", "offscreen");
    QTemporaryDir home;
    qputenv("XDG_DATA_HOME", QFile::encodeName(home.filePath(u"data"_s)));
    qputenv("XDG_CONFIG_HOME", QFile::encodeName(home.filePath(u"config"_s)));
    const PrivateBus bus;

    QCoreApplication app(argc, argv);
    RelaunchTest test(bus.address());
    return QTest::qExec(&test, argc, argv);
}

#include "relaunchtest.moc"
