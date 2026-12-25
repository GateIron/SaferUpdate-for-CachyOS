// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "saferupdate_version.h"

#include <KAboutData>
#include <KLocalizedQmlContext>
#include <KLocalizedString>
#include <KStatusNotifierItem>

#include <QApplication>
#include <QQmlApplicationEngine>
#include <QQuickWindow>

#include <cstdlib>

using namespace Qt::Literals::StringLiterals;

int main(int argc, char *argv[])
{
    // QApplication, not QGuiApplication: the tray's menu is a QMenu.
    QApplication app(argc, argv);
    app.setQuitOnLastWindowClosed(false);

    KLocalizedString::setApplicationDomain("saferupdate-tray"_ba);
    KAboutData about(u"saferupdate-tray"_s, i18nc("@title", "SaferUpdate"), QString::fromLatin1(SAFERUPDATE_VERSION_STRING));
    about.setLicense(KAboutLicense::GPL_V3, KAboutLicense::OrLaterVersions);
    KAboutData::setApplicationData(about);

    QQmlApplicationEngine engine;
    KLocalization::setupLocalizedContext(&engine);
    engine.loadFromModule(u"com.gateiron.saferupdate"_s, u"Main"_s);
    const QList<QObject *> roots = engine.rootObjects();
    auto *window = roots.isEmpty() ? nullptr : qobject_cast<QQuickWindow *>(roots.constFirst());
    if (!window) {
        return EXIT_FAILURE;
    }

    // Plasma keeps whether the icon is shown under this id, which would
    // otherwise be the display name, and change with the language.
    KStatusNotifierItem tray(about.componentName());
    tray.setCategory(KStatusNotifierItem::SystemServices);
    tray.setStatus(KStatusNotifierItem::Active);
    tray.setIconByName(u"update-none"_s);
    tray.setAssociatedWindow(window);

    return app.exec();
}
