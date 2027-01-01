// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "lastrun.h"

#include "holds.h"
#include "stamp.h"

#include <KConfigGroup>
#include <KLocalizedString>
#include <KSharedConfig>
#include <kconfig_version.h>

#include <QHash>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>

#include <algorithm>
#include <iterator>
#include <optional>

using namespace Qt::StringLiterals;

namespace
{
constexpr int formatVersion = 1;
// When the run started whose errors a person dismissed.
constexpr auto dismissedKey = "dismissed";

std::optional<LastRun::Outcome> outcomeFrom(const QString &outcome)
{
    static const QHash<QString, LastRun::Outcome> outcomes{
        {u"installed"_s, LastRun::Outcome::Installed},
        {u"nothing_to_install"_s, LastRun::Outcome::NothingToInstall},
        {u"cancelled"_s, LastRun::Outcome::Cancelled},
        {u"refused"_s, LastRun::Outcome::Refused},
        {u"failed"_s, LastRun::Outcome::Failed},
        {u"finished"_s, LastRun::Outcome::Finished},
        {u"interrupted"_s, LastRun::Outcome::Interrupted},
    };
    const auto found = outcomes.constFind(outcome);
    return found == outcomes.cend() ? std::nullopt : std::optional(*found);
}

QDateTime time(const QJsonObject &record, QStringView field)
{
    return QDateTime::fromSecsSinceEpoch(record.value(field).toInteger());
}

// Those of `older` on what no error of `newer` is about, as the service names
// it first, before a colon.
QStringList notIn(const QStringList &newer, const QStringList &older)
{
    const auto subject = [](const QString &error) {
        return error.section(u": "_s, 0, 0);
    };
    QStringList left;
    std::ranges::copy_if(older, std::back_inserter(left), [&](const QString &error) {
        return std::ranges::none_of(newer, [&](const QString &other) {
            return subject(other) == subject(error);
        });
    });
    return left;
}

KConfigGroup errorsState()
{
    return KSharedConfig::openStateConfig()->group(u"Errors"_s);
}
}

LastRun::LastRun(QObject *parent)
    : QObject(parent)
    , m_installed(new PackageList(this))
    , m_held(new PackageList(this))
    , m_delayed(new PackageList(this))
    , m_reported(new PackageList(this))
    , m_removals(new PackageList(this))
    , m_reviews(new PackageList(this))
{
}

bool LastRun::valid() const
{
    return m_valid;
}

LastRun::Outcome LastRun::outcome() const
{
    return m_outcome;
}

QDateTime LastRun::started() const
{
    return m_started;
}

QDateTime LastRun::finished() const
{
    return m_finished;
}

QString LastRun::when() const
{
    return stamp(m_finished);
}

bool LastRun::restart() const
{
    return m_restart;
}

PackageList *LastRun::installed() const
{
    return m_installed;
}

PackageList *LastRun::held() const
{
    return m_held;
}

PackageList *LastRun::delayed() const
{
    return m_delayed;
}

PackageList *LastRun::reported() const
{
    return m_reported;
}

PackageList *LastRun::removals() const
{
    return m_removals;
}

PackageList *LastRun::reviews() const
{
    return m_reviews;
}

QStringList LastRun::errors() const
{
    return m_errors;
}

bool LastRun::failedBeforeRestart() const
{
    return m_earlier || (m_valid && m_outcome == Outcome::Installed && !m_errors.isEmpty());
}

bool LastRun::dismissed() const
{
    return m_dismissed;
}

void LastRun::dismissErrors()
{
    errorsState().writeEntry(dismissedKey, m_started.toSecsSinceEpoch());
#if KCONFIG_VERSION >= QT_VERSION_CHECK(6, 33, 0)
    KSharedConfig::openStateConfig()->syncNow();
#else
    KSharedConfig::openStateConfig()->sync();
#endif
    m_dismissed = true;
    m_earlier = false;
    m_errors.clear();
    Q_EMIT changed();
}

void LastRun::load(const QString &json)
{
    const QJsonObject record = QJsonDocument::fromJson(json.toUtf8()).object();
    // An outcome added after this version is one it cannot describe.
    const std::optional<Outcome> outcome = outcomeFrom(record.value(u"outcome").toString());
    m_valid = record.value(u"format_version").toInt() == formatVersion && outcome;

    QList<PackageList::Package> installed;
    QList<Holds::Held> held;
    QList<PackageList::Package> removals;
    QList<PackageList::Package> reviews;
    if (m_valid) {
        for (const QJsonValue &value : record.value(u"installed").toArray()) {
            const QJsonObject package = value.toObject();
            const QString version = package.value(u"version").toString();
            const QJsonValue from = package.value(u"from");
            installed << PackageList::Package{package.value(u"name").toString(),
                                              from.isString() ? i18nc("@item a version change", "%1 → %2", from.toString(), version) : version,
                                              from.isString() ? QString() : i18nc("@info a package new to the computer", "New.")};
        }
        for (const QJsonValue &value : record.value(u"removed").toArray()) {
            const QJsonObject package = value.toObject();
            // One that another replaces has no reason of its own.
            if (const QJsonObject because = package.value(u"because").toObject(); !because.isEmpty()) {
                removals << PackageList::Package{package.value(u"name").toString(), package.value(u"version").toString(), Holds::describeRemoval(because)};
            }
        }
        for (const QJsonValue &value : record.value(u"held").toArray()) {
            const QJsonObject package = value.toObject();
            held << Holds::Held{package.value(u"name").toString(), package.value(u"version").toString(), package.value(u"reason").toObject()};
        }
        for (const QJsonValue &value : record.value(u"reviews").toArray()) {
            const QJsonObject review = value.toObject();
            reviews << PackageList::Package{review.value(u"name").toString(),
                                            review.value(u"version").toString(),
                                            review.value(u"changes").toString().toHtmlEscaped()};
        }
    }
    const Holds::Breakdown holds = Holds::breakDown(held);

    m_outcome = outcome.value_or(Outcome::NothingToInstall);
    m_started = m_valid ? time(record, u"started") : QDateTime();
    m_finished = m_valid ? time(record, u"finished") : QDateTime();
    m_restart = m_valid && record.value(u"restart").toBool();
    const qint64 dismissed = errorsState().readEntry(dismissedKey, qint64(0));
    m_dismissed = m_valid && dismissed == m_started.toSecsSinceEpoch();
    m_errors = m_valid && !m_dismissed ? record.value(u"errors").toVariant().toStringList() : QStringList();
    m_earlier = false;
    if (m_valid) {
        // From the newest, whose word on a package or a hook replaces those before.
        const QJsonArray earlier = record.value(u"earlier").toArray();
        for (qsizetype at = earlier.size(); at-- > 0;) {
            const QJsonValue value = earlier.at(at);
            if (value[u"started"].toInteger() > dismissed) {
                m_earlier = true;
                m_errors << notIn(m_errors, value[u"errors"].toVariant().toStringList());
            }
        }
    }
    m_installed->setPackages(installed);
    m_held->setPackages(holds.all);
    m_delayed->setPackages(holds.delayed);
    m_reported->setPackages(holds.reported);
    m_removals->setPackages(removals);
    m_reviews->setPackages(reviews);
    Q_EMIT changed();
}

#include "moc_lastrun.cpp"
