// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "backend.h"
#include "mockservice.h"
#include "privatebus.h"

#include <KAboutData>
#include <KLocalizedQmlContext>
#include <KLocalizedString>

#include <QFile>
#include <QQmlContext>
#include <QQmlEngine>
#include <QQmlExtensionPlugin>
#include <QTemporaryDir>
#include <QtQuickTest>

Q_IMPORT_QML_PLUGIN(com_gateiron_saferupdatePlugin)

using namespace Qt::StringLiterals;

// What tst_window.qml drives: the mock service, the window's backend
// connected to it, and the application's about data.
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
        auto *mock = new MockService(m_busAddress, QStringLiteral(TEST_DATA_DIR), engine);
        auto *backend = new Backend(QDBusConnection::systemBus(), QDBusConnection::sessionBus(), engine);
        engine->rootContext()->setContextProperty(u"mock"_s, mock);
        engine->rootContext()->setContextProperty(u"backend"_s, backend);
        engine->rootContext()->setContextProperty(u"aboutData"_s, QVariant::fromValue(KAboutData(u"saferupdate-tray"_s, u"SaferUpdate"_s, u"1.0"_s)));
    }

private:
    const QString m_busAddress;
};

int main(int argc, char *argv[])
{
    qputenv("QT_QPA_PLATFORM", "offscreen");
    // What the window keeps is the tests' own.
    const QTemporaryDir config;
    qputenv("XDG_CONFIG_HOME", QFile::encodeName(config.path()));
    QCoreApplication::setOrganizationDomain(u"gateiron.com"_s);
    KLocalizedString::setApplicationDomain("saferupdate-tray");
    const PrivateBus bus;
    Setup setup(bus.address());
    return quick_test_main_with_setup(argc, argv, "window", QUICK_TEST_SOURCE_DIR, &setup);
}

#include "windowtest.moc"
