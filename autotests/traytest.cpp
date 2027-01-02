// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "tray.h"
#include "backend.h"
#include "lastrun.h"
#include "mockservice.h"
#include "notifier.h"
#include "plan.h"
#include "privatebus.h"
#include "relaunch.h"
#include "status.h"

#include <KStatusNotifierItem>

#include <QAction>
#include <QApplication>
#include <QDBusConnection>
#include <QDBusContext>
#include <QDir>
#include <QFile>
#include <QMenu>
#include <QSignalSpy>
#include <QTemporaryDir>
#include <QTest>
#include <QWindow>

#include <memory>

using namespace Qt::StringLiterals;

namespace
{
struct Shown {
    uint id;
    QString summary;
    QString body;
    QString icon;
    // Each action's key and its words, in pairs.
    QStringList actions;
};
}

// The desktop's notification server, org.freedesktop.Notifications, as
// far as KNotification uses it.
class Notifications : public QObject, protected QDBusContext
{
    Q_OBJECT
    Q_CLASSINFO("D-Bus Interface", "org.freedesktop.Notifications")

public:
    explicit Notifications(const QString &address)
        : m_bus(QDBusConnection::connectToBus(address, u"notifications"_s))
    {
        m_bus.registerObject(u"/org/freedesktop/Notifications"_s, this, QDBusConnection::ExportAllSlots | QDBusConnection::ExportAllSignals);
        m_bus.registerService(u"org.freedesktop.Notifications"_s);
    }

    QList<Shown> shown;
    QList<uint> closed;

    void choose(const Shown &notification, const QString &words)
    {
        const qsizetype at = notification.actions.indexOf(words);
        QVERIFY2(at > 0, qPrintable(words));
        Q_EMIT ActionInvoked(notification.id, notification.actions.at(at - 1));
    }

public Q_SLOTS:
    QStringList GetCapabilities()
    {
        return {u"actions"_s, u"body"_s, u"persistence"_s};
    }

    uint Notify(const QString &,
                uint replaces,
                const QString &icon,
                const QString &summary,
                const QString &body,
                const QStringList &actions,
                const QVariantMap &,
                int)
    {
        const uint id = replaces != 0 ? replaces : ++m_last;
        shown.append({id, summary, body, icon, actions});
        return id;
    }

    void CloseNotification(uint id)
    {
        closed.append(id);
        Q_EMIT NotificationClosed(id, 3);
    }

    QString GetServerInformation(QString &vendor, QString &version, QString &specVersion)
    {
        vendor = u"test"_s;
        version = u"1"_s;
        specVersion = u"1.2"_s;
        return u"test"_s;
    }

Q_SIGNALS:
    void NotificationClosed(uint id, uint reason);
    void ActionInvoked(uint id, const QString &action);

private:
    QDBusConnection m_bus;
    uint m_last = 0;
};

class TrayTest : public QObject
{
    Q_OBJECT

public:
    TrayTest(const QString &busAddress)
        : m_busAddress(busAddress)
    {
    }

private Q_SLOTS:
    void initTestCase()
    {
        m_mock = std::make_unique<MockService>(m_busAddress);
        m_notifications = std::make_unique<Notifications>(m_busAddress);
    }

    void init()
    {
        m_mock->reset();
        m_notifications->shown.clear();
        m_notifications->closed.clear();
        m_backend = std::make_unique<Backend>(QDBusConnection::systemBus(), QDBusConnection::sessionBus(), u"/proc"_s, nullptr);
        QTRY_VERIFY(!m_backend->client()->pending());
        m_window = std::make_unique<QWindow>();
        m_tray = std::make_unique<Tray>(u"saferupdate-tray"_s, m_backend.get());
        m_notifier = std::make_unique<Notifier>(m_backend.get(), m_window.get());
        m_item = m_tray->findChild<KStatusNotifierItem *>();
        QVERIFY(m_item);
    }

    void cleanup()
    {
        m_notifier.reset();
        m_tray.reset();
        m_window.reset();
        m_backend.reset();
    }

    void eachStateHasItsIcon_data()
    {
        QTest::addColumn<QString>("plan");
        QTest::addColumn<QString>("lastRun");
        QTest::addColumn<bool>("restart");
        QTest::addColumn<QString>("state");
        QTest::addColumn<QString>("icon");
        QTest::addColumn<QString>("overlay");
        QTest::addColumn<int>("status");
        QTest::addColumn<QString>("summary");

        const int active = KStatusNotifierItem::Active;
        const int attention = KStatusNotifierItem::NeedsAttention;
        QTest::newRow("not checked") << u""_s << u""_s << false << u"idle"_s << u"update-none"_s << u""_s << active << u"Not checked for updates yet"_s;
        QTest::newRow("up to date") << u"up-to-date.plan.json"_s << u"nothing.last-run.json"_s << false << u"idle"_s << u"update-none"_s << u""_s << active
                                    << u"Up to date"_s;
        QTest::newRow("waiting") << u"waiting.plan.json"_s << u""_s << false << u"idle"_s << u"update-none"_s << u"state-pause"_s << active
                                 << u"No updates ready, 3 pending validation"_s;
        QTest::newRow("held") << u"many-held.plan.json"_s << u""_s << false << u"idle"_s << u"update-none"_s << u"state-pause"_s << active
                              << u"No updates ready, 123 pending validation, 12 blocked"_s;
        QTest::newRow("ready") << u"ready.plan.json"_s << u""_s << false << u"idle"_s << u"update-low"_s << u""_s << active << u"3 updates ready"_s;
        QTest::newRow("keeping updates") << u"ready.plan.json"_s << u""_s << false << u"keeping_updates"_s << u"update-low"_s << u""_s << active
                                         << u"3 updates ready"_s;
        QTest::newRow("checking") << u""_s << u""_s << false << u"checking"_s << u"update-busy"_s << u""_s << active << u"Checking for updates"_s;
        QTest::newRow("updating") << u"ready.plan.json"_s << u""_s << false << u"updating"_s << u"update-busy"_s << u""_s << active << u"Updating"_s;
        QTest::newRow("updating itself") << u"ready.plan.json"_s << u""_s << false << u"updating_itself"_s << u"update-busy"_s << u""_s << active
                                         << u"Updating"_s;
        QTest::newRow("restart") << u""_s << u"restart.last-run.json"_s << true << u"idle"_s << u"system-reboot-update"_s << u""_s << active
                                 << u"Restart to finish the update"_s;
        QTest::newRow("problem") << u"ready.plan.json"_s << u"failed.last-run.json"_s << false << u"idle"_s << u"update-high"_s << u""_s << attention
                                 << u"The last update failed"_s;
    }

    void eachStateHasItsIcon()
    {
        QFETCH(QString, plan);
        QFETCH(QString, lastRun);
        QFETCH(bool, restart);
        QFETCH(QString, state);
        QFETCH(QString, icon);
        QFETCH(QString, overlay);
        QFETCH(int, status);
        QFETCH(QString, summary);

        m_mock->setPlan(plan);
        m_mock->setLastRun(lastRun);
        m_mock->setRestartNeeded(restart);
        m_mock->setState(state);

        QTRY_COMPARE(m_item->toolTipSubTitle(), summary);
        QCOMPARE(m_item->iconName(), icon);
        QCOMPARE(m_item->toolTipIconName(), icon);
        QCOMPARE(m_item->overlayIconName(), overlay);
        QCOMPARE(int(m_item->status()), status);
        QCOMPARE(m_item->attentionIconName(), u"update-high"_s);
    }

    // With no window open to ask for one, there would be no list to show.
    void aSelfUpdateThatEndsWithTheWindowClosedChecks()
    {
        const Relaunch relaunch(m_backend.get(), m_notifier.get(), m_window.get(), nullptr);
        m_mock->setUpdatesItself(true);
        m_backend->client()->updateItself();
        QTRY_COMPARE(m_mock->calls(), QStringList{u"UpdateItself"_s});

        m_mock->finish();

        QTRY_COMPARE(m_mock->calls(), (QStringList{u"UpdateItself"_s, u"Check"_s}));
    }

    void anOpenWindowChecksAgainOnceItsPlanIsHalfAnHourOld()
    {
        const QStringList opened{u"UpdateItself"_s};
        const QStringList checked{u"UpdateItself"_s, u"Check"_s};
        m_mock->setPlanJustMade(u"ready.plan.json"_s, 30 * 60 - 2);
        QTRY_VERIFY(m_backend->plan()->valid());
        QTest::qWait(2500);
        QCOMPARE(m_mock->calls(), QStringList());

        m_mock->setPlanJustMade(u"ready.plan.json"_s, 30 * 60 - 3);
        QTRY_VERIFY(m_backend->plan()->created().secsTo(QDateTime::currentDateTime()) < 30 * 60 - 1);
        m_backend->opened();
        QTRY_COMPARE(m_mock->calls(), opened);
        QTest::qWait(500);
        QCOMPARE(m_mock->calls(), opened);
        QTRY_COMPARE(m_mock->calls(), checked);

        // Failed, as with no network: nobody asked, so nobody is told, and
        // it is not tried again at once.
        m_mock->finish(u"Failed"_s);
        QTest::qWait(1500);
        QCOMPARE(m_mock->calls(), checked);
        QCOMPARE(m_backend->client()->error(), QString());
        QVERIFY(m_notifications->shown.isEmpty());
    }

    void aWindowClosedOrShowingAFailureDoesNotCheckAgain()
    {
        m_mock->setPlanJustMade(u"ready.plan.json"_s, 60 * 60);
        m_mock->setLastRunJustFinished(u"failed.last-run.json"_s, 60 * 60);
        QTRY_COMPARE(m_backend->status()->kind(), Status::Kind::Problem);
        m_backend->opened();
        QTRY_COMPARE(m_mock->calls(), QStringList{u"UpdateItself"_s});
        QTest::qWait(500);
        QCOMPARE(m_mock->calls(), QStringList{u"UpdateItself"_s});

        m_mock->setLastRun({});
        QTRY_VERIFY(m_backend->status()->kind() != Status::Kind::Problem);
        m_backend->follow(m_window.get());
        m_window->show();
        m_backend->opened();
        m_window->hide();
        QTRY_COMPARE(m_mock->calls().size(), 2);
        QTest::qWait(500);
        QCOMPARE(m_mock->calls(), (QStringList{u"UpdateItself"_s, u"UpdateItself"_s}));
    }

    void aDownloadOfUpdatesThatWaitIsCancelledOnlyByAPerson()
    {
        m_mock->setPlanJustMade(u"ready.plan.json"_s, 60 * 60);
        m_mock->setState(u"keeping_updates"_s);
        QTRY_COMPARE(m_backend->client()->state(), ServiceClient::State::KeepingUpdates);
        m_backend->opened();
        QTRY_COMPARE(m_mock->calls(), QStringList{u"UpdateItself"_s});
        QTest::qWait(500);
        QCOMPARE(m_mock->calls(), QStringList{u"UpdateItself"_s});

        const QList<QAction *> actions = m_item->contextMenu()->actions();
        QVERIFY(actions.value(1)->isEnabled());
        QVERIFY(actions.value(2)->isEnabled());
        actions.value(1)->trigger();
        QTRY_COMPARE(m_mock->calls(), (QStringList{u"UpdateItself"_s, u"Check"_s}));
    }

    void theMenuOffersWhatCanBeDone()
    {
        const QList<QAction *> actions = m_item->contextMenu()->actions();
        QAction *check = actions.value(1);
        QAction *update = actions.value(2);
        QVERIFY(check && update);
        QVERIFY(check->isEnabled());
        QVERIFY(!update->isEnabled());

        m_mock->setPlan(u"ready.plan.json"_s);
        QTRY_VERIFY(update->isEnabled());
        m_mock->setSettingsProblem(u"The settings in /etc/saferupdate.conf aren't valid."_s);
        QTRY_VERIFY(!update->isEnabled());
        QVERIFY(check->isEnabled());
        m_mock->setSettingsProblem({});
        QTRY_VERIFY(update->isEnabled());
        update->trigger();
        QTRY_COMPARE(m_mock->calls(), QStringList{u"Update(false)"_s});
        QTRY_VERIFY(!check->isEnabled());
        QVERIFY(!update->isEnabled());
    }

    void anUpdateInstalledIsAnnounced()
    {
        m_mock->setLastRunJustFinished(u"installed.last-run.json"_s);
        QTRY_COMPARE(m_notifications->shown.size(), 1);
        const Shown shown = m_notifications->shown.first();
        QCOMPARE(shown.summary, u"Updates Installed"_s);
        QCOMPARE(shown.body, u"Installed 27 updates."_s);
    }

    void anUpdateNeedingARestartOffersIt()
    {
        m_mock->setLastRunJustFinished(u"restart.last-run.json"_s);
        QTRY_COMPARE(m_notifications->shown.size(), 1);
        const Shown shown = m_notifications->shown.first();
        QCOMPARE(shown.summary, u"Restart to Finish"_s);
        QCOMPARE(shown.icon, u"system-reboot-update"_s);
        QVERIFY(shown.actions.contains(u"Restart"_s));
    }

    void whatFailedInAnUpdateComesBeforeTheRestart()
    {
        m_mock->setRestartNeeded(true);
        m_mock->setLastRunJustFinished(u"installed-with-errors.last-run.json"_s);
        QTRY_COMPARE(m_notifications->shown.size(), 1);
        const Shown shown = m_notifications->shown.first();
        QCOMPARE(shown.summary, u"Updates Installed, with Problems"_s);
        QVERIFY(shown.body.contains(u"mkinitcpio"_s));
        QVERIFY(!shown.actions.contains(u"Restart"_s));
    }

    void aFailedUpdateIsAProblem()
    {
        m_mock->setLastRunJustFinished(u"failed.last-run.json"_s);
        QTRY_COMPARE(m_notifications->shown.size(), 1);
        const Shown shown = m_notifications->shown.first();
        QCOMPARE(shown.summary, u"Update Failed"_s);
        QVERIFY(shown.body.contains(u"mesa could not be updated"_s));
        QVERIFY(shown.actions.contains(u"default"_s));
    }

    void anUpdateCutShortAndFinishedAtTheStartIsAnnouncedOnSigningIn()
    {
        m_mock->setLastRunJustFinished(u"installed.last-run.json"_s, 5);
        QTRY_VERIFY(m_backend->lastRun()->valid());
        m_mock->setLastRunJustFinished(u"finished.last-run.json"_s, 5);
        QTRY_COMPARE(m_notifications->shown.size(), 1);
        const Shown shown = m_notifications->shown.first();
        QCOMPARE(shown.summary, u"Interrupted Update Finished"_s);
        QVERIFY(shown.body.contains(u"It was finished at this start"_s));
        QVERIFY(shown.actions.contains(u"default"_s));
    }

    void dismissingAProblemTakesItOffTheIcon()
    {
        m_mock->setPlan(u"ready.plan.json"_s);
        m_mock->setLastRunJustFinished(u"failed.last-run.json"_s);
        QTRY_COMPARE(m_item->iconName(), u"update-high"_s);

        m_backend->lastRun()->dismissErrors();

        QTRY_COMPARE(m_item->iconName(), u"update-low"_s);
    }

    void aDismissedProblemStaysDismissedInAnotherTimeZone()
    {
        m_mock->setLastRunJustFinished(u"finished.last-run.json"_s, 5);
        QTRY_COMPARE(m_notifications->shown.size(), 1);
        m_backend->lastRun()->dismissErrors();

        const QByteArray zone = qgetenv("TZ");
        qputenv("TZ", "Pacific/Auckland");
        tzset();
        Backend restarted(QDBusConnection::systemBus(), QDBusConnection::sessionBus(), u"/proc"_s, nullptr);
        QWindow window;
        const Notifier notifier(&restarted, &window);
        QTRY_VERIFY(restarted.lastRun()->valid());
        const QStringList errors = restarted.lastRun()->errors();
        zone.isEmpty() ? qunsetenv("TZ") : qputenv("TZ", zone);
        tzset();

        QCOMPARE(errors, QStringList());
        QTest::qWait(300);
        QCOMPARE(m_notifications->shown.size(), 1);
    }

    void runsThatAreNotNewsAreNotAnnounced()
    {
        m_mock->setLastRun(u"installed.last-run.json"_s);
        m_mock->setLastRunJustFinished(u"cancelled.last-run.json"_s);
        m_mock->setLastRunJustFinished(u"nothing.last-run.json"_s);
        QTRY_VERIFY(m_backend->lastRun()->valid());
        QTest::qWait(300);
        QCOMPARE(m_notifications->shown.size(), 0);
    }

    void theCountdownCanBePostponedFromItsNotification()
    {
        m_mock->setPlan(u"ready.plan.json"_s);
        m_mock->startCountdown(30);
        QTRY_COMPARE(m_notifications->shown.size(), 1);
        const Shown shown = m_notifications->shown.first();
        QCOMPARE(shown.summary, u"Scheduled Update"_s);
        QCOMPARE(shown.body, u"The scheduled update starts shortly."_s);

        m_notifications->choose(shown, u"Postpone"_s);
        QTRY_COMPARE(m_mock->calls(), QStringList{u"Postpone"_s});

        m_mock->setState(u"idle"_s);
        // A notification the test before left open may close after this one began.
        QTRY_VERIFY(m_notifications->closed.contains(shown.id));
    }

    void aRefusedCallIsAProblemButAClosedPromptIsNot()
    {
        m_mock->refuseNext(u"com.gateiron.SaferUpdate1.Error.Cancelled"_s);
        m_backend->client()->check();
        QTRY_COMPARE(m_mock->calls().size(), 1);
        QTRY_VERIFY(!m_backend->client()->pending());
        QTest::qWait(300);
        QCOMPARE(m_notifications->shown.size(), 0);

        m_mock->refuseNext(u"org.freedesktop.DBus.Error.AccessDenied"_s);
        m_backend->client()->check();
        QTRY_COMPARE(m_notifications->shown.size(), 1);
        QCOMPARE(m_notifications->shown.first().summary, u"Checking for Updates Failed"_s);
    }

private:
    const QString m_busAddress;
    std::unique_ptr<MockService> m_mock;
    std::unique_ptr<Notifications> m_notifications;
    std::unique_ptr<Backend> m_backend;
    std::unique_ptr<QWindow> m_window;
    std::unique_ptr<Tray> m_tray;
    std::unique_ptr<Notifier> m_notifier;
    KStatusNotifierItem *m_item = nullptr;
};

int main(int argc, char *argv[])
{
    qputenv("QT_QPA_PLATFORM", "offscreen");
    qunsetenv("QT_QPA_PLATFORMTHEME");
    qunsetenv("XDG_CURRENT_DESKTOP");
    // The notification's events from this source tree, and none of this
    // machine's settings for them.
    QTemporaryDir home;
    QDir(home.path()).mkpath(u"data/knotifications6"_s);
    QFile::copy(QStringLiteral(NOTIFYRC), home.filePath(u"data/knotifications6/saferupdate-tray.notifyrc"_s));
    qputenv("XDG_DATA_HOME", QFile::encodeName(home.filePath(u"data"_s)));
    qputenv("XDG_CONFIG_HOME", QFile::encodeName(home.filePath(u"config"_s)));
    qputenv("XDG_STATE_HOME", QFile::encodeName(home.filePath(u"state"_s)));
    const PrivateBus bus;

    QApplication app(argc, argv);
    QApplication::setApplicationName(u"saferupdate-tray"_s);
    TrayTest test(bus.address());
    return QTest::qExec(&test, argc, argv);
}

#include "traytest.moc"
