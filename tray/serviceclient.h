// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QDBusConnection>
#include <QDateTime>
#include <QObject>
#include <QStringList>
#include <QVariantList>
#include <QVariantMap>
#include <qqmlintegration.h>

#include <functional>

class ComGateironSaferUpdate1Interface;
class QDBusPendingCall;
class QDBusPendingCallWatcher;

// SaferUpdate's service, com.gateiron.SaferUpdate1. Every call is
// asynchronous; an operation's call replies when the operation ends, and its
// progress comes meanwhile as signals.
class ServiceClient : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_UNCREATABLE("The application connects to the service")
    // State and Step share names; QML reaches each through its enum's name.
    Q_CLASSINFO("RegisterEnumClassesUnscoped", "false")

    Q_PROPERTY(State state READ state NOTIFY stateChanged)
    // Nothing runs that a person is shown.
    Q_PROPERTY(bool idle READ idle NOTIFY stateChanged)
    Q_PROPERTY(bool scheduleEnabled READ scheduleEnabled NOTIFY scheduleChanged)
    // Minutes after midnight, local time.
    Q_PROPERTY(int scheduleTime READ scheduleTime NOTIFY scheduleChanged)
    // The waits a person may set, each as the service gives it: its name, days,
    // recommended, least and most. Empty while the settings are not valid.
    Q_PROPERTY(QVariantList waits READ waits NOTIFY waitsChanged)
    Q_PROPERTY(QDateTime countdownEnds READ countdownEnds NOTIFY countdownEndsChanged)
    // The computer runs older builds than are installed until it restarts.
    Q_PROPERTY(bool restartNeeded READ restartNeeded NOTIFY restartNeededChanged)
    // A service of the system runs from files an update replaced.
    Q_PROPERTY(bool servicesOutdated READ servicesOutdated NOTIFY servicesOutdatedChanged)
    // Why updates are paused, as the service says it, or empty.
    Q_PROPERTY(QString settingsProblem READ settingsProblem NOTIFY settingsProblemChanged)
    // What the service warned of during the last operation started here.
    Q_PROPERTY(QStringList warnings READ warnings NOTIFY warningsChanged)
    // A call made here has not had its reply yet, as while the password is asked for.
    Q_PROPERTY(bool pending READ pending NOTIFY pendingChanged)
    // Why the last call made here failed, for a person to read, or empty.
    Q_PROPERTY(QString error READ error NOTIFY errorChanged)

public:
    enum class State {
        Idle,
        Checking,
        Countdown,
        Updating,
        UpdatingItself,
        RankingMirrors,
        TestingMirrors,
        // Downloading updates that wait, which any other call cancels.
        KeepingUpdates,
    };
    Q_ENUM(State)

    enum class Step {
        Planning,
        Downloading,
        TestingMirrors,
        RankingMirrors,
        Checking,
        Installing,
        Building,
    };
    Q_ENUM(Step)

    enum class Operation {
        Check,
        Update,
        Cancel,
        Postpone,
        SetSchedule,
        AcknowledgeNews,
        Install,
        RevertSettings,
        SetWaits,
    };
    Q_ENUM(Operation)

    explicit ServiceClient(const QDBusConnection &bus, QObject *parent = nullptr);
    ~ServiceClient() override;

    State state() const;
    bool idle() const;
    // As JSON.
    QString plan() const;
    QString lastRun() const;
    bool scheduleEnabled() const;
    int scheduleTime() const;
    QVariantList waits() const;
    QDateTime countdownEnds() const;
    bool restartNeeded() const;
    bool servicesOutdated() const;
    QString settingsProblem() const;
    QStringList warnings() const;
    bool pending() const;
    QString error() const;

    Q_INVOKABLE void check();
    // The same when nobody asked for it, so that it asks for no password, and
    // a failure is only logged.
    void recheck();
    Q_INVOKABLE void update(bool skipWait);
    Q_INVOKABLE void cancel();
    Q_INVOKABLE void postpone();
    Q_INVOKABLE void setSchedule(bool enabled, int time);
    // Acknowledges the plan's news items with these ids, then checks again.
    Q_INVOKABLE void acknowledgeNews(const QStringList &ids);
    // The same, then updates.
    Q_INVOKABLE void acknowledgeNewsAndUpdate(const QStringList &ids);
    // Sets /etc/saferupdate.conf aside, so that the shipped settings apply.
    Q_INVOKABLE void revertSettings();
    // Sets the days of each wait named, then checks again.
    Q_INVOKABLE void setWaits(const QVariantMap &waits);
    // Installs only what is picked, an UpdateChoice's picked().
    Q_INVOKABLE void install(const QString &picked);
    // Installs SaferUpdate's own newest release, if there is a newer one, and
    // tells by updatedItself. Nobody asked for it, so it asks for no
    // password, and a failure is none of theirs.
    void updateItself();
    // Reads every property again, for what changes with no signal: the
    // settings put right by hand.
    Q_INVOKABLE void refresh();

Q_SIGNALS:
    void stateChanged();
    void planChanged();
    void lastRunChanged();
    void scheduleChanged();
    void waitsChanged();
    void countdownEndsChanged();
    void restartNeededChanged();
    void servicesOutdatedChanged();
    void settingsProblemChanged();
    void warningsChanged();
    void pendingChanged();
    void errorChanged();

    void stepStarted(ServiceClient::Step step);
    void downloadProgress(quint64 bytes, quint64 totalBytes, uint files, uint totalFiles, quint64 bytesPerSecond);
    void packageProgress(const QString &name, uint done, uint total);
    void updatedItself(bool updated);
    void refreshed();
    // message says why, for a person to read.
    void failed(ServiceClient::Operation operation, const QString &message);

private Q_SLOTS:
    void onPropertiesChanged(const QString &interface, const QVariantMap &changed, const QStringList &invalidated);

private:
    void read(const QString &property);
    void apply(const QVariantMap &properties);
    // A call that asks for no password.
    QDBusPendingCall callUnasked(const QString &method);
    void clearWarnings();
    void call(Operation operation, const QDBusPendingCall &pending, const std::function<void()> &succeeded = {});
    void onReply(const QDBusPendingCall &pending, const std::function<void(QDBusPendingCallWatcher *)> &done);
    void setState(State state);
    void setError(const QString &error);

    QDBusConnection m_bus;
    ComGateironSaferUpdate1Interface *m_service;
    State m_state = State::Idle;
    QString m_plan;
    QString m_lastRun;
    bool m_scheduleEnabled = false;
    int m_scheduleTime = 0;
    QVariantList m_waits;
    QDateTime m_countdownEnds;
    bool m_restartNeeded = false;
    bool m_servicesOutdated = false;
    QString m_settingsProblem;
    QStringList m_warnings;
    int m_pending = 0;
    QString m_error;
    bool m_refreshing = false;
};
