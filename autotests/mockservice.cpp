// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "mockservice.h"
#include "testdata.h"

#include "saferupdateadaptor.h"

#include <QDateTime>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>

using namespace Qt::StringLiterals;

namespace
{
const QString serviceName = u"com.gateiron.SaferUpdate1"_s;
const QString objectPath = u"/com/gateiron/SaferUpdate1"_s;

QString named(const QString &updates)
{
    QStringList names;
    for (const QJsonValue &update : QJsonDocument::fromJson(updates.toUtf8()).array()) {
        names << update[u"name"].toString() + u' ' + update[u"version"].toString();
    }
    return names.join(u", ");
}
}

MockService::MockService(const QString &address, QObject *parent)
    : QObject(parent)
    , m_bus(QDBusConnection::connectToBus(address, u"mock-service"_s))
{
    reset();
    new SaferUpdateAdaptor(this);
    if (!m_bus.registerObject(objectPath, this) || !m_bus.registerService(serviceName)) {
        qFatal("cannot register the mock service: %s", qPrintable(m_bus.lastError().message()));
    }
}

MockService::~MockService()
{
    m_bus.unregisterService(serviceName);
    QDBusConnection::disconnectFromBus(m_bus.name());
}

QString MockService::state() const
{
    return m_state;
}

QString MockService::plan() const
{
    return m_plan;
}

QString MockService::lastRun() const
{
    return m_lastRun;
}

bool MockService::scheduleEnabled() const
{
    return m_scheduleEnabled;
}

QString MockService::scheduleTime() const
{
    return m_scheduleTime;
}

qulonglong MockService::countdownEnds() const
{
    return m_countdownEnds;
}

bool MockService::restartNeeded() const
{
    return m_restartNeeded;
}

bool MockService::servicesOutdated() const
{
    return m_servicesOutdated;
}

QString MockService::settingsProblem() const
{
    return m_settingsProblem;
}

QString MockService::waits() const
{
    static const QList<std::pair<QString, int>> recommended{
        {u"kernels"_s, 14},
        {u"foundation"_s, 7},
        {u"desktop"_s, 7},
        {u"aur"_s, 14},
        {u"security_fixes"_s, 7},
        {u"later_versions"_s, 7},
    };
    QJsonArray waits;
    for (const auto &[name, days] : recommended) {
        const bool isSeries = name == u"foundation" || name == u"desktop";
        waits.append(QJsonObject{
            {u"name"_s, name},
            {u"days"_s, m_waitDays.value(name, days).toInt()},
            {u"recommended"_s, days},
            {u"least"_s, isSeries ? 1 : 0},
            {u"most"_s, 60},
        });
    }
    return QString::fromUtf8(QJsonDocument(waits).toJson(QJsonDocument::Compact));
}

QStringList MockService::calls() const
{
    return m_calls;
}

void MockService::reset()
{
    // A call left running by the last test would keep the client waiting.
    if (m_running.type() == QDBusMessage::MethodCallMessage) {
        m_bus.send(m_running.createErrorReply(u"com.gateiron.SaferUpdate1.Error.Cancelled"_s, u"the test ended"_s));
    }
    m_running = {};
    m_refusal.clear();
    m_calls.clear();
    Q_EMIT callsChanged();
    setState(u"idle"_s);
    setPlan({});
    setLastRun({});
    setScheduleState(false, u"03:00"_s);
    setWaitDays({});
    m_countdownEnds = 0;
    m_restartNeeded = false;
    m_servicesOutdated = false;
    m_updatesItself = false;
    m_asks = false;
    m_settingsProblem.clear();
    propertiesChanged({{u"CountdownEnds"_s, m_countdownEnds},
                       {u"RestartNeeded"_s, m_restartNeeded},
                       {u"ServicesOutdated"_s, m_servicesOutdated},
                       {u"SettingsProblem"_s, m_settingsProblem}});
}

void MockService::setState(const QString &state)
{
    m_state = state;
    propertiesChanged({{u"State"_s, m_state}});
}

void MockService::setPlan(const QString &file)
{
    m_plan = read(file);
    propertiesChanged({}, {u"Plan"_s});
}

void MockService::setPlanJustMade(const QString &file, int secondsAgo)
{
    QJsonObject plan = QJsonDocument::fromJson(read(file).toUtf8()).object();
    plan[u"created"_s] = QDateTime::currentSecsSinceEpoch() - secondsAgo;
    m_plan = QString::fromUtf8(QJsonDocument(plan).toJson(QJsonDocument::Compact));
    propertiesChanged({}, {u"Plan"_s});
}

void MockService::setLastRun(const QString &file)
{
    m_lastRun = read(file);
    propertiesChanged({}, {u"LastRun"_s});
}

void MockService::setLastRunJustFinished(const QString &file, int secondsAgo)
{
    QJsonObject record = QJsonDocument::fromJson(read(file).toUtf8()).object();
    const qint64 now = QDateTime::currentSecsSinceEpoch() - secondsAgo;
    record[u"started"_s] = now - 60;
    record[u"finished"_s] = now;
    m_lastRun = QString::fromUtf8(QJsonDocument(record).toJson(QJsonDocument::Compact));
    propertiesChanged({}, {u"LastRun"_s});
}

void MockService::setSettingsProblem(const QString &problem)
{
    m_settingsProblem = problem;
    propertiesChanged({{u"SettingsProblem"_s, m_settingsProblem}});
}

void MockService::editSettings(const QString &problem)
{
    m_settingsProblem = problem;
}

void MockService::setRestartNeeded(bool needed)
{
    m_restartNeeded = needed;
    propertiesChanged({{u"RestartNeeded"_s, m_restartNeeded}});
}

void MockService::setServicesOutdated(bool outdated)
{
    m_servicesOutdated = outdated;
    propertiesChanged({{u"ServicesOutdated"_s, m_servicesOutdated}});
}

void MockService::setScheduleState(bool enabled, const QString &time)
{
    m_scheduleEnabled = enabled;
    m_scheduleTime = time;
    propertiesChanged({{u"ScheduleEnabled"_s, m_scheduleEnabled}, {u"ScheduleTime"_s, m_scheduleTime}});
}

void MockService::startCountdown(int seconds)
{
    m_countdownEnds = qulonglong(QDateTime::currentSecsSinceEpoch() + seconds);
    m_state = u"countdown"_s;
    propertiesChanged({{u"State"_s, m_state}, {u"CountdownEnds"_s, m_countdownEnds}});
}

void MockService::emitStep(const QString &step)
{
    Q_EMIT StepStarted(step);
}

void MockService::emitDownload(qulonglong bytes, qulonglong totalBytes, uint files, uint totalFiles, qulonglong bytesPerSecond)
{
    Q_EMIT DownloadProgress(bytes, totalBytes, files, totalFiles, bytesPerSecond);
}

void MockService::emitPackage(const QString &name, uint done, uint total)
{
    Q_EMIT PackageProgress(name, done, total);
}

void MockService::emitWarning(const QString &message)
{
    Q_EMIT Warning(message);
}

void MockService::finish(const QString &error)
{
    if (m_running.type() == QDBusMessage::MethodCallMessage) {
        const bool updatedItself = m_running.member() == u"UpdateItself"_s;
        m_bus.send(error.isEmpty() ? m_running.createReply(updatedItself ? QVariantList{true} : QVariantList())
                                   : m_running.createErrorReply(u"com.gateiron.SaferUpdate1.Error."_s + error, u"the test made it fail"_s));
    }
    m_running = {};
    setState(u"idle"_s);
}

void MockService::setAsks(bool asks)
{
    m_asks = asks;
}

void MockService::answer()
{
    m_bus.send(m_asking.createReply());
}

void MockService::refuseNext(const QString &errorName)
{
    m_refusal = errorName;
}

void MockService::Check()
{
    if (admit(u"Check"_s)) {
        begin(u"checking"_s);
    }
}

void MockService::Update(bool skip_wait)
{
    if (admit(u"Update(%1)"_s.arg(skip_wait ? u"true" : u"false"))) {
        begin(u"updating"_s);
    }
}

void MockService::Cancel()
{
    admit(u"Cancel"_s);
}

void MockService::SetSchedule(bool enabled, const QString &time)
{
    if (admit(enabled ? u"SetSchedule(true, %1)"_s.arg(time) : u"SetSchedule(false)"_s)) {
        setScheduleState(enabled, enabled ? time : m_scheduleTime);
    }
}

void MockService::AcknowledgeNews(const QStringList &ids)
{
    admit(u"AcknowledgeNews(%1)"_s.arg(ids.join(u", ")));
}

void MockService::InstallSetAside(const QString &shown)
{
    if (admit(u"InstallSetAside(%1)"_s.arg(named(shown)))) {
        begin(u"updating"_s);
    }
}

void MockService::Install(const QString &picked)
{
    if (!admit(u"Install(%1)"_s.arg(named(picked)))) {
        return;
    }
    if (m_asks) {
        setDelayedReply(true);
        m_asking = message();
    } else {
        begin(u"updating"_s);
    }
}

void MockService::Postpone()
{
    admit(u"Postpone"_s);
}

QString MockService::Finish()
{
    admit(u"Finish"_s);
    return u"nothing"_s;
}

void MockService::RevertSettings()
{
    m_settingsProblem.clear();
    admit(u"RevertSettings"_s);
}

void MockService::SetWaits(const QString &waits)
{
    if (admit(u"SetWaits(%1)"_s.arg(waits))) {
        QVariantMap days = m_waitDays;
        days.insert(QJsonDocument::fromJson(waits.toUtf8()).toVariant().toMap());
        setWaitDays(days);
    }
}

void MockService::setWaitDays(const QVariantMap &days)
{
    m_waitDays = days;
    propertiesChanged({{u"Waits"_s, waits()}});
}

bool MockService::Discard(QStringList &unfinished)
{
    admit(u"Discard"_s);
    unfinished.clear();
    return false;
}

void MockService::setUpdatesItself(bool updates)
{
    m_updatesItself = updates;
}

bool MockService::UpdateItself()
{
    if (admit(u"UpdateItself"_s) && m_updatesItself) {
        begin(u"updating_itself"_s);
    }
    return false;
}

QString MockService::RunSchedule()
{
    admit(u"RunSchedule"_s);
    return u"nothing_to_install"_s;
}

void MockService::RankMirrors()
{
    admit(u"RankMirrors"_s);
}

void MockService::TestMirrors()
{
    admit(u"TestMirrors"_s);
}

void MockService::KeepWaiting()
{
    admit(u"KeepWaiting"_s);
}

bool MockService::admit(const QString &call)
{
    m_calls << call;
    Q_EMIT callsChanged();
    if (!m_settingsProblem.isEmpty()) {
        sendErrorReply(u"com.gateiron.SaferUpdate1.Error.Refused"_s, m_settingsProblem);
        return false;
    }
    if (m_refusal.isEmpty()) {
        return true;
    }
    sendErrorReply(m_refusal, u"the test refused it"_s);
    m_refusal.clear();
    return false;
}

void MockService::begin(const QString &state)
{
    setDelayedReply(true);
    m_running = message();
    setState(state);
}

void MockService::propertiesChanged(const QVariantMap &changed, const QStringList &invalidated)
{
    QDBusMessage signal = QDBusMessage::createSignal(objectPath, u"org.freedesktop.DBus.Properties"_s, u"PropertiesChanged"_s);
    signal << u"com.gateiron.SaferUpdate1"_s << changed << invalidated;
    m_bus.send(signal);
}

QString MockService::read(const QString &file) const
{
    return file.isEmpty() ? QString() : testData(file);
}
