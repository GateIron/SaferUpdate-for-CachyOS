// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "backend.h"
#include "fakeproc.h"
#include "fakewindows.h"
#include "mockservice.h"
#include "privatebus.h"

#include <KAboutData>
#include <KLocalizedQmlContext>
#include <KLocalizedString>

#include <QFile>
#include <QGuiApplication>
#include <QQmlContext>
#include <QQmlEngine>
#include <QQmlExtensionPlugin>
#include <QTemporaryDir>
#include <QtQuickTest>

Q_IMPORT_QML_PLUGIN(com_gateiron_saferupdatePlugin)

using namespace Qt::StringLiterals;

// The programs that run while a test does.
class Programs : public QObject
{
    Q_OBJECT

public:
    using QObject::QObject;

    QString proc() const
    {
        return m_proc.path();
    }

    // A process of program, which an update has replaced, in the unit of the
    // desktop file named.
    Q_INVOKABLE qint64 start(const QString &id, const QString &program, const QStringList &files = {})
    {
        return m_proc.start({u"/user.slice/app-%1@1.service"_s.arg(id), program + u" (deleted)"_s, {}, {}, QStringList{program} + files}).toLongLong();
    }

    // One with no window in terminal, in another unit: the first process there,
    // or what shell, which is that, started.
    Q_INVOKABLE qint64 startIn(qint64 terminal, const QString &program, qint64 shell = 0)
    {
        return m_proc
            .start({.controlGroup = u"/user.slice/app-other@1.service"_s,
                    .program = program,
                    .parent = QString::number(shell ? shell : terminal),
                    .session = shell ? QString::number(shell) : FakeProc::itself()})
            .toLongLong();
    }

    // As when another window was in use, and this one is again.
    Q_INVOKABLE void comeBack()
    {
        Q_EMIT qGuiApp->applicationStateChanged(Qt::ApplicationActive);
    }

    Q_INVOKABLE void end(qint64 process)
    {
        m_proc.end(QString::number(process));
    }

    Q_INVOKABLE QStringList opened() const
    {
        return m_proc.opened();
    }

private:
    FakeProc m_proc;
};

class Setup : public QObject
{
    Q_OBJECT

public:
    explicit Setup(const QString &busAddress)
        : m_busAddress(busAddress)
    {
    }

public Q_SLOTS:
    void qmlEngineAvailable(QQmlEngine *engine)
    {
        KLocalization::setupLocalizedContext(engine);
        auto *mock = new MockService(m_busAddress, engine);
        auto *programs = new Programs(engine);
        auto *windows = new FakeWindows(engine);
        auto *backend = new Backend(QDBusConnection::systemBus(), QDBusConnection::sessionBus(), programs->proc(), windows, engine);
        engine->rootContext()->setContextProperty(u"mock"_s, mock);
        engine->rootContext()->setContextProperty(u"programs"_s, programs);
        engine->rootContext()->setContextProperty(u"windows"_s, windows);
        engine->rootContext()->setContextProperty(u"backend"_s, backend);
        engine->rootContext()->setContextProperty(u"aboutData"_s, QVariant::fromValue(KAboutData(u"saferupdate-tray"_s, u"SaferUpdate"_s, u"1.0"_s)));
    }

private:
    const QString m_busAddress;
};

int main(int argc, char *argv[])
{
    qputenv("QT_QPA_PLATFORM", "offscreen");
    const QTemporaryDir config;
    qputenv("XDG_CONFIG_HOME", QFile::encodeName(config.path()));
    qputenv("XDG_STATE_HOME", QFile::encodeName(config.path()));
    QCoreApplication::setOrganizationDomain(u"gateiron.com"_s);
    KLocalizedString::setApplicationDomain("saferupdate-tray");
    const PrivateBus bus;
    Setup setup(bus.address());
    return quick_test_main_with_setup(argc, argv, "window", QUICK_TEST_SOURCE_DIR, &setup);
}

#include "windowtest.moc"
