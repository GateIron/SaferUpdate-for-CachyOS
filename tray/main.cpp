// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "about.h"
#include "backend.h"
#include "notifier.h"
#include "relaunch.h"
#include "tray.h"

#include <KDBusService>
#include <KLocalizedQmlContext>
#include <KLocalizedString>
#include <KWindowSystem>

#include <QApplication>
#include <QCommandLineParser>
#include <QDBusConnection>
#include <QQmlApplicationEngine>
#include <QQmlExtensionPlugin>
#include <QQuickWindow>

#include <cstdlib>

Q_IMPORT_QML_PLUGIN(com_gateiron_saferupdatePlugin)

using namespace Qt::StringLiterals;

int main(int argc, char *argv[])
{
    // QApplication, not QGuiApplication: the tray's menu is a QMenu.
    QApplication app(argc, argv);
    app.setQuitOnLastWindowClosed(false);

    KLocalizedString::setApplicationDomain("saferupdate-tray"_ba);
    KAboutData about = aboutSaferUpdate();
    KAboutData::setApplicationData(about);

    QCommandLineParser parser;
    const QCommandLineOption trayOption(u"tray"_s, i18nc("@info:shell", "Start in the system tray, without opening the window."));
    parser.addOption(trayOption);
    about.setupCommandLine(&parser);
    parser.process(app);
    about.processCommandLine(&parser);

    // A second start, as from the launcher while the tray runs, opens this
    // one's window and exits.
    KDBusService service(KDBusService::Unique);

    Backend backend(QDBusConnection::systemBus(), QDBusConnection::sessionBus());

    QQmlApplicationEngine engine;
    KLocalization::setupLocalizedContext(&engine);
    engine.setInitialProperties({{u"backend"_s, QVariant::fromValue(&backend)}, {u"aboutData"_s, QVariant::fromValue(about)}});
    engine.loadFromModule(u"com.gateiron.saferupdate"_s, u"Main"_s);
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().value(0));
    if (!window) {
        return EXIT_FAILURE;
    }

    Tray tray(about.componentName(), &backend);
    Notifier notifier(&backend, window);
    Relaunch relaunch(&backend, &notifier, window, &service);

    const auto open = [window, &backend, &relaunch](const QString &token) {
        if (relaunch.due()) {
            relaunch.now(true, token);
        }
        const bool opens = !window->isVisible();
        if (!token.isEmpty()) {
            KWindowSystem::setCurrentXdgActivationToken(token);
        }
        window->show();
        window->raise();
        KWindowSystem::activateWindow(window);
        if (opens) {
            backend.opened();
        }
    };

    QObject::connect(window, &QWindow::visibleChanged, &backend, [&backend](bool visible) {
        if (!visible) {
            backend.closed();
        }
    });
    QObject::connect(&tray, &Tray::openRequested, window, open);
    QObject::connect(&notifier, &Notifier::openRequested, window, open);
    QObject::connect(&service, &KDBusService::activateRequested, window, [&parser, &trayOption, open](const QStringList &arguments) {
        parser.parse(arguments);
        if (!parser.isSet(trayOption)) {
            open({});
        }
    });

    if (!parser.isSet(trayOption)) {
        open({});
    }
    return app.exec();
}
