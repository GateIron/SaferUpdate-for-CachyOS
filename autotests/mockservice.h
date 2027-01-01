// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QDBusConnection>
#include <QDBusContext>
#include <QDBusMessage>
#include <QObject>

// SaferUpdate's service, behind an adaptor generated from its interface, so it
// offers exactly what the real one does. The tests set what it holds and says,
// and read the calls it was sent.
class MockService : public QObject, protected QDBusContext
{
    Q_OBJECT

    // The interface's properties, which the adaptor reads by these names.
    Q_PROPERTY(QString State READ state)
    Q_PROPERTY(QString Plan READ plan)
    Q_PROPERTY(QString LastRun READ lastRun)
    Q_PROPERTY(bool ScheduleEnabled READ scheduleEnabled)
    Q_PROPERTY(QString ScheduleTime READ scheduleTime)
    Q_PROPERTY(qulonglong CountdownEnds READ countdownEnds)
    Q_PROPERTY(bool RestartNeeded READ restartNeeded)
    Q_PROPERTY(bool ServicesOutdated READ servicesOutdated)
    Q_PROPERTY(QString SettingsProblem READ settingsProblem)
    Q_PROPERTY(QString Waits READ waits)

    // Each call it was sent, such as "Update(true)", oldest first.
    Q_PROPERTY(QStringList calls READ calls NOTIFY callsChanged)

public:
    // Registers the service on the bus at address, and reads the files
    // setPlan() and setLastRun() name.
    MockService(const QString &address, QObject *parent = nullptr);
    ~MockService() override;

    QString state() const;
    QString plan() const;
    QString lastRun() const;
    bool scheduleEnabled() const;
    QString scheduleTime() const;
    qulonglong countdownEnds() const;
    bool restartNeeded() const;
    bool servicesOutdated() const;
    QString settingsProblem() const;
    QString waits() const;
    QStringList calls() const;

    // Idle, with no plan, no record, no restart needed, the schedule off at
    // 03:00 and no calls.
    Q_INVOKABLE void reset();
    Q_INVOKABLE void setState(const QString &state);
    // A file in the data folder, or empty for none.
    Q_INVOKABLE void setPlan(const QString &file);
    // The plan in file, as if made secondsAgo.
    Q_INVOKABLE void setPlanJustMade(const QString &file, int secondsAgo = 0);
    Q_INVOKABLE void setLastRun(const QString &file);
    // The record in file, as of a run that finished secondsAgo.
    Q_INVOKABLE void setLastRunJustFinished(const QString &file, int secondsAgo = 0);
    Q_INVOKABLE void setRestartNeeded(bool needed);
    Q_INVOKABLE void setServicesOutdated(bool outdated);
    // Why updates are paused, which refuses every call, or empty.
    Q_INVOKABLE void setSettingsProblem(const QString &problem);
    // As the settings file edited by hand: the property changes, and no
    // signal says so.
    Q_INVOKABLE void editSettings(const QString &problem);
    Q_INVOKABLE void setScheduleState(bool enabled, const QString &time);
    // Each wait at the days recommended, but those in days, by name.
    Q_INVOKABLE void setWaitDays(const QVariantMap &days);
    Q_INVOKABLE void startCountdown(int seconds);
    Q_INVOKABLE void emitStep(const QString &step);
    Q_INVOKABLE void emitDownload(qulonglong bytes, qulonglong totalBytes, uint files, uint totalFiles, qulonglong bytesPerSecond);
    Q_INVOKABLE void emitPackage(const QString &name, uint done, uint total);
    Q_INVOKABLE void emitWarning(const QString &message);
    // Replies to the operation running, with the error named, as
    // com.gateiron.SaferUpdate1.Error.<error>, or none; and goes idle.
    Q_INVOKABLE void finish(const QString &error = {});
    // Whether UpdateItself finds a newer release, and so runs until finish().
    Q_INVOKABLE void setUpdatesItself(bool updates);
    // Whether Install waits for a password, until answer().
    Q_INVOKABLE void setAsks(bool asks);
    Q_INVOKABLE void answer();
    // The next call fails with this D-Bus error.
    Q_INVOKABLE void refuseNext(const QString &errorName);

public Q_SLOTS:
    void Check();
    void Update(bool skip_wait);
    void Cancel();
    void SetSchedule(bool enabled, const QString &time);
    void Postpone();
    bool UpdateItself();
    QString RunSchedule();
    void RankMirrors();
    void TestMirrors();
    void KeepWaiting();
    void AcknowledgeNews(const QStringList &ids);
    void InstallSetAside(const QString &shown);
    void Install(const QString &picked);
    QString Finish();
    bool Discard(QStringList &unfinished);
    void RevertSettings();
    void SetWaits(const QString &waits);

Q_SIGNALS:
    void callsChanged();

    void StepStarted(const QString &step);
    void DownloadProgress(qulonglong bytes, qulonglong total_bytes, uint files, uint total_files, qulonglong bytes_per_second);
    void PackageProgress(const QString &name, uint done, uint total);
    void Warning(const QString &message);

private:
    // Records the call, and fails it if the test said to; true if it went on.
    bool admit(const QString &call);
    // Holds the call's reply until finish(), as the service does for an operation.
    void begin(const QString &state);
    void propertiesChanged(const QVariantMap &changed, const QStringList &invalidated = {});
    QString read(const QString &file) const;

    QDBusConnection m_bus;
    QString m_state;
    QString m_plan;
    QString m_lastRun;
    bool m_scheduleEnabled = false;
    QString m_scheduleTime;
    qulonglong m_countdownEnds = 0;
    bool m_restartNeeded = false;
    bool m_servicesOutdated = false;
    bool m_updatesItself = false;
    bool m_asks = false;
    QString m_settingsProblem;
    QVariantMap m_waitDays;
    QStringList m_calls;
    QString m_refusal;
    QDBusMessage m_running;
    QDBusMessage m_asking;
};
