// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

// Renders the window in each of its states, in Plasma's light and dark
// colours at 100% and 200%, offscreen, against the mock service; tall
// enough to show the whole page. Fails on a QML warning or a text cut short.

#include "about.h"
#include "backend.h"
#include "fakeproc.h"
#include "fakewindows.h"
#include "mockservice.h"
#include "privatebus.h"
#include "runningprograms.h"
#include "updatechoice.h"

#include <KLocalizedQmlContext>
#include <KLocalizedString>

#include <QApplication>
#include <QCommandLineParser>
#include <QDir>
#include <QEventLoop>
#include <QFile>
#include <QProcess>
#include <QQmlApplicationEngine>
#include <QQmlExtensionPlugin>
#include <QQuickItem>
#include <QQuickWindow>
#include <QStandardPaths>
#include <QTemporaryDir>
#include <QThread>
#include <QTimer>
#include <QtMath>

#include <algorithm>
#include <cstdio>
#include <functional>
#include <memory>
#include <optional>

Q_IMPORT_QML_PLUGIN(com_gateiron_saferupdatePlugin)

using namespace Qt::StringLiterals;

namespace
{
struct State {
    const char *name;
    std::function<void(MockService &)> setUp;
    // What the person did then.
    std::function<void(QQuickWindow *)> then = nullptr;
    // What runs meanwhile.
    QList<FakeProc::Process> processes = {};
    // How many of those, from the first, have a window; none where the
    // desktop tells of no windows.
    std::optional<int> windows = {};
};

const FakeProc::Process editor{u"/user.slice/app-org.example.edit@1.service"_s, u"/usr/bin/edit (deleted)"_s};
const FakeProc::Process browser{u"/user.slice/app-web\\x2dbrowser@1.service"_s, u"/opt/web/web (deleted)"_s};

void settle(int milliseconds)
{
    QEventLoop loop;
    QTimer::singleShot(milliseconds, &loop, &QEventLoop::quit);
    loop.exec();
}

template<typename... Args>
void invoke(QQuickWindow *window, const char *objectName, const char *method, Args... args)
{
    QObject *object = window->findChild<QObject *>(QLatin1StringView(objectName));
    if (!object || !QMetaObject::invokeMethod(object, method, args...)) {
        qWarning("cannot call %s on %s", method, objectName);
    }
}

void toggle(QQuickWindow *window, const QString &title, const char *method)
{
    const auto *section = window->findChild<QObject *>(u"choices"_s);
    auto *updates = section ? section->property("updates").value<UpdateChoice *>() : nullptr;
    for (int row = 0; updates && row < updates->rowCount(); ++row) {
        if (updates->index(row).data(UpdateChoice::TitleRole).toString() == title) {
            QMetaObject::invokeMethod(updates, method, Q_ARG(int, row));
            return;
        }
    }
    qWarning("no row is titled %s", qPrintable(title));
}

// The first item of that name that shows, among those of a list too.
QQuickItem *shown(QQuickItem *root, const QString &name)
{
    const QList<QQuickItem *> children = root->childItems();
    for (QQuickItem *child : children) {
        if (!child->isVisible()) {
            continue;
        }
        if (QQuickItem *found = child->objectName() == name ? child : shown(child, name)) {
            return found;
        }
    }
    return nullptr;
}

void unlock(QQuickWindow *window)
{
    toggle(window, u"Blocked"_s, "toggleOpen");
    QQuickItem *button = shown(window->contentItem(), u"installLocked"_s);
    if (!button) {
        qWarning("nothing is locked");
        return;
    }
    QMetaObject::invokeMethod(button, "click");
}

// The table with something of everything in it, in a window that wide.
void chooseAt(QQuickWindow *window, int width)
{
    window->setWidth(width);
    toggle(window, u"Ready to Install"_s, "toggleOpen");
    toggle(window, u"qt6"_s, "toggleOpen");
    toggle(window, u"example-app-bin"_s, "toggle");
}

const QList<State> states{
    {"not-checked", [](MockService &) { }},
    {"up-to-date",
     [](MockService &mock) {
         mock.setPlan(u"up-to-date.plan.json"_s);
         mock.setLastRun(u"nothing.last-run.json"_s);
     }},
    {"updates-ready",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
     }},
    {"held-with-reasons",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
         mock.setLastRun(u"installed.last-run.json"_s);
         mock.setScheduleState(true, u"03:00"_s);
     }},
    {"waiting",
     [](MockService &mock) {
         mock.setPlan(u"waiting.plan.json"_s);
         mock.setLastRun(u"installed.last-run.json"_s);
     }},
    {"running",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
         mock.setState(u"updating"_s);
         mock.emitStep(u"installing"_s);
         mock.emitDownload(209715200, 209715200, 10, 10, 2621440);
         mock.emitPackage(u"mesa"_s, 2, 3);
     }},
    {"self-update",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
         mock.setState(u"updating_itself"_s);
     }},
    {"countdown",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
         mock.startCountdown(30);
     }},
    {"programs-to-restart",
     [](MockService &mock) {
         mock.setPlan(u"waiting.plan.json"_s);
         mock.setLastRun(u"installed.last-run.json"_s);
     },
     nullptr,
     {editor, browser}},
    {"programs-with-buttons",
     [](MockService &mock) {
         mock.setPlan(u"waiting.plan.json"_s);
         mock.setLastRun(u"installed.last-run.json"_s);
         mock.setServicesOutdated(true);
     },
     nullptr,
     {editor, browser},
     1},
    {"program-asks-narrow",
     [](MockService &mock) {
         mock.setPlan(u"waiting.plan.json"_s);
         mock.setServicesOutdated(true);
     },
     [](QQuickWindow *window) {
         window->setWidth(window->minimumWidth());
         window->property("backend").value<Backend *>()->running()->restart(u"Editor"_s);
         settle(5500);
     },
     {editor},
     1},
    {"desktop-to-restart",
     [](MockService &mock) {
         mock.setPlan(u"waiting.plan.json"_s);
         mock.setLastRun(u"installed.last-run.json"_s);
         mock.setServicesOutdated(true);
     },
     nullptr,
     {editor}},
    {"restart-needed",
     [](MockService &mock) {
         mock.setLastRun(u"restart.last-run.json"_s);
         mock.setRestartNeeded(true);
     }},
    {"problem",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
         mock.setLastRun(u"failed.last-run.json"_s);
     }},
    {"settings-problem",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
         mock.setSettingsProblem(
             u"Invalid settings prevented our updates. The config is at /etc/saferupdate.conf if you intended manual edits. (line 3: expected `=`)"_s);
     }},
    {"waits",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
         mock.setWaitDays({{u"kernels"_s, 3}, {u"desktop"_s, 21}, {u"security_fixes"_s, 3}});
     },
     [](QQuickWindow *window) {
         invoke(window, "openWaits", "click");
     }},
    {"waits-narrow",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
     },
     [](QQuickWindow *window) {
         window->setWidth(window->minimumWidth());
         invoke(window, "openWaits", "click");
     }},
    {"refused",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
         mock.setLastRun(u"refused.last-run.json"_s);
     }},
    {"cancelled",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
         mock.setLastRun(u"cancelled.last-run.json"_s);
     }},
    {"call-refused",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
         mock.refuseNext(u"org.freedesktop.DBus.Error.AccessDenied"_s);
     },
     [](QQuickWindow *window) {
         invoke(window, "checkAction", "trigger");
     }},
    {"service-warning",
     [](MockService &mock) {
         mock.setPlan(u"ready.plan.json"_s);
         mock.emitWarning(u"This list may be out of date. Click Check Now to refresh it."_s);
     }},
    {"list-dialog",
     [](MockService &mock) {
         mock.setPlan(u"waiting.plan.json"_s);
         mock.setLastRun(u"installed.last-run.json"_s);
     },
     [](QQuickWindow *window) {
         invoke(window, "lastRunSentence", "linkActivated", Q_ARG(QString, u"held"_s));
     }},
    {"all-open",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
     },
     [](QQuickWindow *window) {
         toggle(window, u"Blocked"_s, "toggleOpen");
         toggle(window, u"Ready to Install"_s, "toggleOpen");
         toggle(window, u"qt6"_s, "toggleOpen");
     }},
    {"by-size",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
     },
     [](QQuickWindow *window) {
         toggle(window, u"Ready to Install"_s, "toggleOpen");
         invoke(window, "sortBySize", "clicked");
     }},
    {"also-selected",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
     },
     [](QQuickWindow *window) {
         toggle(window, u"example-app-bin"_s, "toggle");
     }},
    {"also-cleared",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
     },
     [](QQuickWindow *window) {
         toggle(window, u"example-app-bin"_s, "toggle");
         toggle(window, u"qt6"_s, "toggle");
     }},
    {"another-build",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
     },
     [](QQuickWindow *window) {
         toggle(window, u"linux-cachyos"_s, "toggle");
     }},
    {"kernels",
     [](MockService &mock) {
         mock.setPlan(u"kernels.plan.json"_s);
     },
     [](QQuickWindow *window) {
         toggle(window, u"Ready to Install"_s, "toggleOpen");
     }},
    {"kernels-narrow",
     [](MockService &mock) {
         mock.setPlan(u"kernels.plan.json"_s);
     },
     [](QQuickWindow *window) {
         window->setWidth(window->minimumWidth());
     }},
    {"narrowest",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
     },
     [](QQuickWindow *window) {
         chooseAt(window, window->minimumWidth());
     }},
    {"narrow",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
     },
     [](QQuickWindow *window) {
         chooseAt(window, window->minimumWidth() * 3 / 2);
     }},
    {"medium",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
     },
     [](QQuickWindow *window) {
         chooseAt(window, window->minimumWidth() * 7 / 4);
     }},
    {"wide",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
     },
     [](QQuickWindow *window) {
         chooseAt(window, window->minimumWidth() * 7 / 2);
     }},
    {"providers",
     [](MockService &mock) {
         mock.setPlan(u"providers.plan.json"_s);
     }},
    {"providers-narrow",
     [](MockService &mock) {
         mock.setPlan(u"providers.plan.json"_s);
     },
     [](QQuickWindow *window) {
         window->setWidth(window->minimumWidth());
     }},
    {"conflicts",
     [](MockService &mock) {
         mock.setPlan(u"conflicts.plan.json"_s);
     }},
    {"conflicts-narrow",
     [](MockService &mock) {
         mock.setPlan(u"conflicts.plan.json"_s);
     },
     [](QQuickWindow *window) {
         window->setWidth(window->minimumWidth());
     }},
    {"nothing-selected",
     [](MockService &mock) {
         mock.setPlan(u"waiting.plan.json"_s);
     }},
    {"many-held",
     [](MockService &mock) {
         mock.setPlan(u"many-held.plan.json"_s);
     }},
    {"more-info",
     [](MockService &mock) {
         mock.setPlan(u"waiting.plan.json"_s);
         mock.setLastRun(u"installed.last-run.json"_s);
     },
     [](QQuickWindow *window) {
         toggle(window, u"qt6"_s, "toggle");
         invoke(window, "skipWarning", "linkActivated", Q_ARG(QString, u"more"_s));
     }},
    {"unlock",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
     },
     unlock},
    {"unlock-narrow",
     [](MockService &mock) {
         mock.setPlan(u"held.plan.json"_s);
     },
     [](QQuickWindow *window) {
         window->setWidth(window->minimumWidth());
         unlock(window);
     }},
    {"about",
     [](MockService &) { },
     [](QQuickWindow *window) {
         invoke(window, "aboutAction", "trigger");
     }},
    {"in-the-way",
     [](MockService &mock) {
         mock.setPlan(u"removals.plan.json"_s);
     }},
    {"news",
     [](MockService &mock) {
         mock.setPlan(u"news.plan.json"_s);
     }},
    {"news-dialog",
     [](MockService &mock) {
         mock.setPlan(u"news.plan.json"_s);
     },
     [](QQuickWindow *window) {
         invoke(window, "readNews", "click");
     }},
    {"news-narrow",
     [](MockService &mock) {
         mock.setPlan(u"news.plan.json"_s);
     },
     [](QQuickWindow *window) {
         window->setWidth(window->minimumWidth());
     }},
    {"news-dialog-narrow",
     [](MockService &mock) {
         mock.setPlan(u"news.plan.json"_s);
     },
     [](QQuickWindow *window) {
         window->setWidth(window->minimumWidth());
         invoke(window, "readNews", "click");
     }},
};

struct Look {
    const char *name;
    const char *colors;
    const char *icons;
    qreal scale;
};

const QList<Look> looks{
    {"light-100", "BreezeLight", "breeze", 1},
    {"light-200", "BreezeLight", "breeze", 2},
    {"dark-100", "BreezeDark", "breeze-dark", 1},
    {"dark-200", "BreezeDark", "breeze-dark", 2},
};

QStringList *problems = nullptr;
QtMessageHandler previousHandler = nullptr;

// This project's QML and strings; Kirigami's own pages warn of binding
// loops in Kirigami's code.
void collect(QtMsgType type, const QMessageLogContext &context, const QString &message)
{
    const bool ours = message.contains(u"saferupdate"_s) || message.contains(u"KLocalizedString"_s);
    if (problems && type != QtDebugMsg && type != QtInfoMsg && ours) {
        problems->append(u"%1: %2"_s.arg(QString::fromUtf8(context.category ? context.category : ""), message));
    }
    previousHandler(type, context, message);
}

void findCutShort(const QQuickItem *item, QStringList &found)
{
    if (!item->isVisible()) {
        return;
    }
    if (item->property("truncated").toBool()) {
        found << u"cut short: \"%1\""_s.arg(item->property("text").toString());
    }
    for (const QQuickItem *child : item->childItems()) {
        findCutShort(child, found);
    }
}

// Plasma's style, and its colours, icons and font for the look, so a render does not take
// this machine's.
bool writeSettings(const Look &look, const QString &configDir)
{
    QFile colors(QStandardPaths::locate(QStandardPaths::GenericDataLocation, u"color-schemes/%1.colors"_s.arg(QLatin1StringView(look.colors))));
    QFile globals(configDir + u"/kdeglobals"_s);
    if (!colors.open(QIODevice::ReadOnly) || !globals.open(QIODevice::WriteOnly)) {
        std::fprintf(stderr, "cannot write kdeglobals with %s\n", look.colors);
        return false;
    }
    globals.write(colors.readAll());
    globals.write(u"\n[General]\nColorScheme=%1\nfont=Noto Sans,10,-1,5,400,0,0,0,0,0,0,0,0,0,0,1\n[Icons]\nTheme=%2\n[KDE]\nwidgetStyle=Breeze\n"_s
                      .arg(QLatin1StringView(look.colors), QLatin1StringView(look.icons))
                      .toUtf8());
    return true;
}

int render(const State &state, int number, const QString &busAddress, const QString &outFile)
{
    QStringList found;
    problems = &found;
    previousHandler = qInstallMessageHandler(collect);

    MockService mock(busAddress);
    FakeProc proc;
    QList<qint64> processes;
    for (const FakeProc::Process &process : state.processes) {
        processes << proc.start(process).toLongLong();
    }
    auto *windows = state.windows ? new FakeWindows : nullptr;
    if (windows) {
        windows->set(processes.first(*state.windows));
    }
    Backend backend(QDBusConnection::systemBus(), QDBusConnection::sessionBus(), proc.path(), windows);
    QQmlApplicationEngine engine;
    KLocalization::setupLocalizedContext(&engine);
    engine.setInitialProperties({{u"backend"_s, QVariant::fromValue(&backend)}, {u"aboutData"_s, QVariant::fromValue(aboutSaferUpdate())}});
    engine.loadFromModule(u"com.gateiron.saferupdate"_s, u"Main"_s);
    auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().value(0));
    if (!window) {
        std::fprintf(stderr, "the window did not load\n");
        return 2;
    }
    window->show();
    settle(300);
    state.setUp(mock);
    settle(1000);

    if (state.then) {
        state.then(window);
        settle(500);
    }

    // As tall as the page, so the render shows all of it; again while the
    // page's height still changes with the window's.
    const auto *pageStack = window->property("pageStack").value<QObject *>();
    const auto *page = pageStack ? pageStack->property("currentItem").value<QQuickItem *>() : nullptr;
    const auto *flickable = page ? page->property("flickable").value<QQuickItem *>() : nullptr;
    for (int pass = 0; flickable && pass < 5; ++pass) {
        const int height = std::max(window->height(),
                                    qCeil(window->height() - flickable->height() + flickable->property("contentHeight").toReal()
                                          + flickable->property("topMargin").toReal() + flickable->property("bottomMargin").toReal()));
        if (height == window->height()) {
            break;
        }
        window->resize(window->width(), height);
        settle(500);
    }

    findCutShort(window->contentItem(), found);
    QDir().mkpath(QFileInfo(outFile).path());
    if (!window->grabWindow().save(outFile)) {
        found << u"cannot save %1"_s.arg(outFile);
    }

    qInstallMessageHandler(previousHandler);
    problems = nullptr;
    found.removeDuplicates();
    for (const QString &problem : std::as_const(found)) {
        std::fprintf(stderr, "%d. %s: %s\n", number, state.name, qPrintable(problem));
    }
    return found.isEmpty() ? 0 : 1;
}
}

int main(int argc, char *argv[])
{
    // Parsed before the application exists: the scale and the look are read
    // from the environment as it starts.
    QStringList arguments;
    for (int i = 0; i < argc; ++i) {
        arguments << QString::fromLocal8Bit(argv[i]);
    }
    QCommandLineParser parser;
    const QCommandLineOption outOption(u"out"_s, u"Where the renders go."_s, u"folder"_s);
    const QCommandLineOption stateOption(u"state"_s, u"The state to render, from 1."_s, u"number"_s);
    const QCommandLineOption lookOption(u"look"_s, u"The look to render it in, from 1."_s, u"number"_s);
    parser.addOptions({outOption, stateOption, lookOption});
    parser.parse(arguments);
    const QString out = parser.value(outOption);

    const int lookNumber = parser.value(lookOption).toInt();

    // Each state in the look, in a process of its own.
    if (!parser.isSet(stateOption)) {
        int failed = 0;
        // The looks are tests of their own, which run at once.
        const int atOnce = std::max(1, QThread::idealThreadCount() / int(looks.size()) - 1);
        for (int first = 1; first <= states.size(); first += atOnce) {
            std::vector<std::unique_ptr<QProcess>> children;
            for (int state = first; state < first + atOnce && state <= states.size(); ++state) {
                auto child = std::make_unique<QProcess>();
                child->setProcessChannelMode(QProcess::ForwardedChannels);
                child->start(QString::fromLocal8Bit(argv[0]),
                             {u"--out"_s, out, u"--state"_s, QString::number(state), u"--look"_s, QString::number(lookNumber)});
                children.push_back(std::move(child));
            }
            for (const auto &child : children) {
                if (!child->waitForFinished(120000) || child->exitStatus() != QProcess::NormalExit || child->exitCode() != 0) {
                    ++failed;
                }
            }
        }
        std::printf("%lld renders in %s\n", states.size() - failed, qPrintable(out));
        return failed == 0 ? 0 : 1;
    }

    const int stateNumber = parser.value(stateOption).toInt();
    if (stateNumber < 1 || stateNumber > states.size() || lookNumber < 1 || lookNumber > looks.size()) {
        std::fprintf(stderr, "--state takes 1 to %lld, --look 1 to %lld\n", states.size(), looks.size());
        return 2;
    }
    const State &state = states[stateNumber - 1];
    const Look &look = looks[lookNumber - 1];

    QTemporaryDir config;
    if (!writeSettings(look, config.path())) {
        return 2;
    }
    qputenv("QT_QPA_PLATFORM", "offscreen");
    qputenv("QT_SCALE_FACTOR", QByteArray::number(look.scale));
    qputenv("XDG_CONFIG_HOME", QFile::encodeName(config.path()));
    qputenv("XDG_STATE_HOME", QFile::encodeName(config.path()));
    // Plasma's platform theme and style, as the window has in a Plasma session.
    qputenv("QT_QPA_PLATFORMTHEME", "kde");
    qputenv("QT_QUICK_CONTROLS_STYLE", "org.kde.desktop");
    for (const char *variable : {"QT_SCREEN_SCALE_FACTORS", "QT_AUTO_SCREEN_SCALE_FACTOR", "WAYLAND_DISPLAY", "DISPLAY"}) {
        qunsetenv(variable);
    }
    const PrivateBus bus;

    QApplication app(argc, argv);
    QApplication::setOrganizationDomain(u"gateiron.com"_s);
    KLocalizedString::setApplicationDomain("saferupdate-tray");
    return render(state,
                  stateNumber,
                  bus.address(),
                  u"%1/%2/%3-%4.png"_s.arg(out, QLatin1StringView(look.name)).arg(stateNumber, 2, 10, QLatin1Char('0')).arg(QLatin1StringView(state.name)));
}
