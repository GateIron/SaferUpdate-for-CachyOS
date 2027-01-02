// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "about.h"
#include "backend.h"
#include "notifier.h"
#include "relaunch.h"
#include "serviceclient.h"

#include <KDBusService>

#include <QApplication>
#include <QDBusConnection>
#include <QWindow>

using namespace Qt::StringLiterals;

// The tray with its window open, and Install clicked while it updates
// itself.
int main(int argc, char *argv[])
{
    QApplication app(argc, argv);
    KAboutData::setApplicationData(aboutSaferUpdate());
    KDBusService service(KDBusService::Unique);
    Backend backend(QDBusConnection::systemBus(), QDBusConnection::sessionBus(), u"/proc"_s, nullptr);
    QWindow window;
    Notifier notifier(&backend, &window);
    const Relaunch relaunch(&backend, &notifier, &window, &service);
    window.show();
    backend.opened();
    backend.client()->install(u"[]"_s);
    return app.exec();
}
