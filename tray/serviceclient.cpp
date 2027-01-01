// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "serviceclient.h"

#include "saferupdateinterface.h"

#include <KLocalizedString>

#include <QDBusPendingCallWatcher>
#include <QDBusPendingReply>
#include <QDBusServiceWatcher>
#include <QDBusVariant>
#include <QHash>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLoggingCategory>
#include <QTime>

#include <limits>
#include <optional>

using namespace Qt::StringLiterals;

Q_LOGGING_CATEGORY(SERVICE, "com.gateiron.saferupdate.service", QtInfoMsg)

namespace
{
const QString serviceName = u"com.gateiron.SaferUpdate1"_s;
const QString objectPath = u"/com/gateiron/SaferUpdate1"_s;
const QString propertiesInterface = u"org.freedesktop.DBus.Properties"_s;
const QString errorPrefix = u"com.gateiron.SaferUpdate1.Error."_s;
const QString scheduleFormat = u"HH:mm"_s;

// libdbus's DBUS_TIMEOUT_INFINITE. An operation replies only when it ends,
// and any call may first wait on a password prompt, either of which can
// outlast QtDBus's default of 25 seconds.
constexpr int noTimeout = std::numeric_limits<int>::max();
// A property read answers at once, once the service has started.
constexpr int readTimeout = 10000;

ServiceClient::State stateFrom(const QString &state)
{
    static const QHash<QString, ServiceClient::State> states{
        {u"checking"_s, ServiceClient::State::Checking},
        {u"countdown"_s, ServiceClient::State::Countdown},
        {u"updating"_s, ServiceClient::State::Updating},
        {u"updating_itself"_s, ServiceClient::State::UpdatingItself},
        {u"ranking_mirrors"_s, ServiceClient::State::RankingMirrors},
        {u"testing_mirrors"_s, ServiceClient::State::TestingMirrors},
        {u"keeping_updates"_s, ServiceClient::State::KeepingUpdates},
    };
    return states.value(state, ServiceClient::State::Idle);
}

std::optional<ServiceClient::Step> stepFrom(const QString &step)
{
    static const QHash<QString, ServiceClient::Step> steps{
        {u"planning"_s, ServiceClient::Step::Planning},
        {u"downloading"_s, ServiceClient::Step::Downloading},
        {u"testing_mirrors"_s, ServiceClient::Step::TestingMirrors},
        {u"ranking_mirrors"_s, ServiceClient::Step::RankingMirrors},
        {u"checking"_s, ServiceClient::Step::Checking},
        {u"installing"_s, ServiceClient::Step::Installing},
        {u"building"_s, ServiceClient::Step::Building},
    };
    const auto found = steps.constFind(step);
    return found == steps.cend() ? std::nullopt : std::optional(*found);
}

// Whether the operation runs an update, whose record says how it ended.
bool runsUpdate(ServiceClient::Operation operation)
{
    return operation == ServiceClient::Operation::Update || operation == ServiceClient::Operation::Install;
}

// Why a call failed, for a person to read; empty when it was no failure,
// as when it was asked to stop or there was nothing to stop, and when the
// update's own record says why.
QString describe(ServiceClient::Operation operation, const QDBusError &error)
{
    const QString name = error.name();
    if (name == errorPrefix + u"Cancelled" || name == errorPrefix + u"Idle") {
        return {};
    }
    if (runsUpdate(operation) && (name == errorPrefix + u"Refused" || name == errorPrefix + u"Failed")) {
        return {};
    }
    if (error.type() == QDBusError::AccessDenied || name == u"org.freedesktop.DBus.Error.InteractiveAuthorizationRequired") {
        return i18nc("@info",
                     "This needs an administrator's password. You can try again. If you don't have one, ask someone who manages this computer to enter "
                     "theirs.");
    }
    if (error.type() == QDBusError::InvalidArgs) {
        return i18nc("@info %1 is why, as the service says it", "Not done: %1.", error.message());
    }
    if (name == errorPrefix + u"Busy") {
        return i18nc("@info", "Another check or update is running. Try again once it ends.");
    }
    if (name == errorPrefix + u"Refused") {
        return i18nc("@info %1 is why, as the service says it", "The update was refused before anything changed: %1", error.message());
    }
    if (name == errorPrefix + u"Failed") {
        return i18nc("@info %1 is what failed, as the service says it", "%1. The system journal says why: journalctl -u saferupdated", error.message());
    }
    return i18nc("@info %1 is the error", "SaferUpdate's service could not be reached: %1", error.message());
}
}

ServiceClient::ServiceClient(const QDBusConnection &bus, QObject *parent)
    : QObject(parent)
    , m_bus(bus)
    , m_service(new ComGateironSaferUpdate1Interface(serviceName, objectPath, bus, this))
{
    m_service->setTimeout(noTimeout);
    m_service->setInteractiveAuthorizationAllowed(true);

    connect(m_service, &ComGateironSaferUpdate1Interface::StepStarted, this, [this](const QString &name) {
        if (const auto step = stepFrom(name)) {
            Q_EMIT stepStarted(*step);
        }
    });
    connect(m_service, &ComGateironSaferUpdate1Interface::DownloadProgress, this, &ServiceClient::downloadProgress);
    connect(m_service, &ComGateironSaferUpdate1Interface::PackageProgress, this, &ServiceClient::packageProgress);
    connect(m_service, &ComGateironSaferUpdate1Interface::Warning, this, [this](const QString &message) {
        m_warnings << message;
        Q_EMIT warningsChanged();
    });

    m_bus.connect(serviceName, objectPath, propertiesInterface, u"PropertiesChanged"_s, this, SLOT(onPropertiesChanged(QString, QVariantMap, QStringList)));

    // The service starts when called and stops once idle: it is read again
    // whenever it starts. Reading it here starts it at every login, because
    // the tray's icon has to say from the start whether updates or a restart
    // wait.
    auto *watcher = new QDBusServiceWatcher(serviceName, m_bus, QDBusServiceWatcher::WatchForOwnerChange, this);
    connect(watcher, &QDBusServiceWatcher::serviceOwnerChanged, this, [this](const QString &, const QString &, const QString &owner) {
        if (owner.isEmpty()) {
            setState(State::Idle);
        } else {
            refresh();
        }
    });

    refresh();
}

ServiceClient::~ServiceClient() = default;

ServiceClient::State ServiceClient::state() const
{
    return m_state;
}

bool ServiceClient::idle() const
{
    return m_state == State::Idle || m_state == State::KeepingUpdates;
}

QString ServiceClient::plan() const
{
    return m_plan;
}

QString ServiceClient::lastRun() const
{
    return m_lastRun;
}

bool ServiceClient::scheduleEnabled() const
{
    return m_scheduleEnabled;
}

int ServiceClient::scheduleTime() const
{
    return m_scheduleTime;
}

QVariantList ServiceClient::waits() const
{
    return m_waits;
}

QDateTime ServiceClient::countdownEnds() const
{
    return m_countdownEnds;
}

bool ServiceClient::restartNeeded() const
{
    return m_restartNeeded;
}

bool ServiceClient::servicesOutdated() const
{
    return m_servicesOutdated;
}

QString ServiceClient::settingsProblem() const
{
    return m_settingsProblem;
}

QStringList ServiceClient::warnings() const
{
    return m_warnings;
}

bool ServiceClient::pending() const
{
    return m_pending > 0;
}

QString ServiceClient::error() const
{
    return m_error;
}

void ServiceClient::check()
{
    call(Operation::Check, m_service->Check());
}

void ServiceClient::recheck()
{
    clearWarnings();
    onReply(callUnasked(u"Check"_s), [](QDBusPendingCallWatcher *watcher) {
        if (watcher->isError()) {
            qCInfo(SERVICE) << "cannot check again:" << watcher->error().message();
        }
    });
}

void ServiceClient::update(bool skipWait)
{
    call(Operation::Update, m_service->Update(skipWait));
}

void ServiceClient::cancel()
{
    call(Operation::Cancel, m_service->Cancel());
}

void ServiceClient::postpone()
{
    call(Operation::Postpone, m_service->Postpone());
}

void ServiceClient::setSchedule(bool enabled, int time)
{
    call(Operation::SetSchedule, m_service->SetSchedule(enabled, QTime(0, 0).addSecs(time * 60).toString(scheduleFormat)));
}

void ServiceClient::acknowledgeNews(const QStringList &ids)
{
    call(Operation::AcknowledgeNews, m_service->AcknowledgeNews(ids), [this] {
        check();
    });
}

void ServiceClient::acknowledgeNewsAndUpdate(const QStringList &ids)
{
    call(Operation::AcknowledgeNews, m_service->AcknowledgeNews(ids), [this] {
        update(false);
    });
}

void ServiceClient::revertSettings()
{
    call(Operation::RevertSettings, m_service->RevertSettings(), [this] {
        check();
    });
}

void ServiceClient::setWaits(const QVariantMap &waits)
{
    const QByteArray json = QJsonDocument(QJsonObject::fromVariantMap(waits)).toJson(QJsonDocument::Compact);
    call(Operation::SetWaits, m_service->SetWaits(QString::fromUtf8(json)), [this] {
        check();
    });
}

void ServiceClient::install(const QString &picked)
{
    call(Operation::Install, m_service->Install(picked));
}

void ServiceClient::updateItself()
{
    onReply(callUnasked(u"UpdateItself"_s), [this](QDBusPendingCallWatcher *watcher) {
        const QDBusPendingReply<bool> reply = *watcher;
        if (reply.isError()) {
            qCInfo(SERVICE) << "SaferUpdate did not update itself:" << reply.error().message();
        }
        Q_EMIT updatedItself(!reply.isError() && reply.value());
    });
}

void ServiceClient::onPropertiesChanged(const QString &interface, const QVariantMap &changed, const QStringList &invalidated)
{
    if (interface != QLatin1StringView(ComGateironSaferUpdate1Interface::staticInterfaceName())) {
        return;
    }
    apply(changed);
    for (const QString &property : invalidated) {
        read(property);
    }
}

// Not with the generated getters: each blocks until the service answers, which
// it may first have to start for.
void ServiceClient::refresh()
{
    if (m_refreshing) {
        return;
    }
    m_refreshing = true;
    QDBusMessage message = QDBusMessage::createMethodCall(serviceName, objectPath, propertiesInterface, u"GetAll"_s);
    message << QString::fromLatin1(ComGateironSaferUpdate1Interface::staticInterfaceName());
    onReply(m_bus.asyncCall(message, readTimeout), [this](QDBusPendingCallWatcher *watcher) {
        m_refreshing = false;
        const QDBusPendingReply<QVariantMap> reply = *watcher;
        if (reply.isError()) {
            qCInfo(SERVICE) << "cannot read the service:" << reply.error().message();
            return;
        }
        apply(reply.value());
        Q_EMIT refreshed();
    });
}

void ServiceClient::read(const QString &property)
{
    QDBusMessage message = QDBusMessage::createMethodCall(serviceName, objectPath, propertiesInterface, u"Get"_s);
    message << QString::fromLatin1(ComGateironSaferUpdate1Interface::staticInterfaceName()) << property;
    onReply(m_bus.asyncCall(message, readTimeout), [this, property](QDBusPendingCallWatcher *watcher) {
        const QDBusPendingReply<QDBusVariant> reply = *watcher;
        if (reply.isError()) {
            qCInfo(SERVICE) << "cannot read" << property << reply.error().message();
            return;
        }
        apply({{property, reply.value().variant()}});
    });
}

void ServiceClient::apply(const QVariantMap &properties)
{
    for (const auto &[name, value] : properties.asKeyValueRange()) {
        if (name == u"State") {
            setState(stateFrom(value.toString()));
        } else if (name == u"Plan" && value.toString() != m_plan) {
            m_plan = value.toString();
            Q_EMIT planChanged();
        } else if (name == u"LastRun" && value.toString() != m_lastRun) {
            m_lastRun = value.toString();
            Q_EMIT lastRunChanged();
        } else if (name == u"ScheduleEnabled" && value.toBool() != m_scheduleEnabled) {
            m_scheduleEnabled = value.toBool();
            Q_EMIT scheduleChanged();
        } else if (name == u"ScheduleTime") {
            const QTime time = QTime::fromString(value.toString(), scheduleFormat);
            if (time.isValid() && time.msecsSinceStartOfDay() / 60000 != m_scheduleTime) {
                m_scheduleTime = time.msecsSinceStartOfDay() / 60000;
                Q_EMIT scheduleChanged();
            }
        } else if (name == u"Waits") {
            const QVariantList waits = QJsonDocument::fromJson(value.toString().toUtf8()).toVariant().toList();
            if (waits != m_waits) {
                m_waits = waits;
                Q_EMIT waitsChanged();
            }
        } else if (name == u"RestartNeeded" && value.toBool() != m_restartNeeded) {
            m_restartNeeded = value.toBool();
            Q_EMIT restartNeededChanged();
        } else if (name == u"ServicesOutdated" && value.toBool() != m_servicesOutdated) {
            m_servicesOutdated = value.toBool();
            Q_EMIT servicesOutdatedChanged();
        } else if (name == u"SettingsProblem" && value.toString() != m_settingsProblem) {
            m_settingsProblem = value.toString();
            Q_EMIT settingsProblemChanged();
        } else if (name == u"CountdownEnds") {
            const qulonglong seconds = value.toULongLong();
            const QDateTime ends = seconds == 0 ? QDateTime() : QDateTime::fromSecsSinceEpoch(qint64(seconds));
            if (ends != m_countdownEnds) {
                m_countdownEnds = ends;
                Q_EMIT countdownEndsChanged();
            }
        }
    }
}

QDBusPendingCall ServiceClient::callUnasked(const QString &method)
{
    return m_bus.asyncCall(QDBusMessage::createMethodCall(serviceName, objectPath, serviceName, method), noTimeout);
}

void ServiceClient::clearWarnings()
{
    if (!m_warnings.isEmpty()) {
        m_warnings.clear();
        Q_EMIT warningsChanged();
    }
}

void ServiceClient::call(Operation operation, const QDBusPendingCall &pending, const std::function<void()> &succeeded)
{
    setError({});
    if (operation == Operation::Check || runsUpdate(operation)) {
        clearWarnings();
    }
    if (m_pending++ == 0) {
        Q_EMIT pendingChanged();
    }
    onReply(pending, [this, operation, succeeded](QDBusPendingCallWatcher *watcher) {
        if (--m_pending == 0) {
            Q_EMIT pendingChanged();
        }
        if (!watcher->isError()) {
            if (succeeded) {
                succeeded();
            }
            return;
        }
        // The service says why before it replies, and the window shows it
        // for as long as it holds.
        if (!m_settingsProblem.isEmpty() && watcher->error().message() == m_settingsProblem) {
            return;
        }
        const QString message = describe(operation, watcher->error());
        if (!message.isEmpty()) {
            setError(message);
            Q_EMIT failed(operation, message);
        }
    });
}

void ServiceClient::onReply(const QDBusPendingCall &pending, const std::function<void(QDBusPendingCallWatcher *)> &done)
{
    auto *watcher = new QDBusPendingCallWatcher(pending, this);
    connect(watcher, &QDBusPendingCallWatcher::finished, this, [done](QDBusPendingCallWatcher *watcher) {
        done(watcher);
        watcher->deleteLater();
    });
}

void ServiceClient::setState(State state)
{
    if (state != m_state) {
        m_state = state;
        Q_EMIT stateChanged();
    }
}

void ServiceClient::setError(const QString &error)
{
    if (error != m_error) {
        m_error = error;
        Q_EMIT errorChanged();
    }
}

#include "moc_serviceclient.cpp"
