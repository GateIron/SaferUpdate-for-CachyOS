// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "plan.h"

#include "holds.h"

#include <KLocalizedString>

#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLocale>

#include <algorithm>

using namespace Qt::StringLiterals;

namespace
{
constexpr int formatVersion = 1;

// The version an update shows, with what it changes from.
QString versions(const QJsonObject &package)
{
    const QString version = package.value(u"version").toString();
    const QString from = package.value(u"from").toString();
    if (from.isEmpty()) {
        return version;
    }
    // The same version built again, to go with a library or a language that
    // updates.
    return from == version ? i18nc("@item a version", "%1 (rebuilt)", version) : i18nc("@item a version change", "%1 → %2", from, version);
}

QString detail(const QJsonObject &package)
{
    const QString kind = package.value(u"change").toString();
    const QStringList replaces = package.value(u"replaces").toVariant().toStringList();
    if (kind == u"dependency") {
        return i18nc("@info a package new to the computer; %1 is the package that needs it",
                     "New, needed by %1.",
                     package.value(u"needed_by").toString().toHtmlEscaped());
    }
    if (!replaces.isEmpty()) {
        return i18ncp("@info %2 is one package or a list",
                      "Replaces %2, which has been renamed or retired.",
                      "Replaces %2, which have been renamed or retired.",
                      replaces.size(),
                      QLocale().createSeparatedList(replaces).toHtmlEscaped());
    }
    const QString origin = package.value(u"origin").toString();
    if (origin == u"aur") {
        return i18nc("@info where an update is from", "From the AUR.");
    }
    if (origin == u"gateiron") {
        return i18nc("@info where an update is from", "From GateIron.");
    }
    return {};
}

// The older builds that install, those that install only together as one:
// each names all the others.
QList<UpdateChoice::Combination> installing(const QJsonArray &archived)
{
    QList<UpdateChoice::Combination> combinations;
    for (const QJsonValue &value : archived) {
        const QJsonObject entry = value.toObject();
        const QString name = entry.value(u"name").toString();
        const UpdateChoice::Update build{entry, versions(entry), i18nc("@info", "A prior build that has passed the validation period."), true};
        const auto together = std::ranges::find_if(combinations, [&name](const UpdateChoice::Combination &combination) {
            return combination.with.contains(name);
        });
        if (together == combinations.end()) {
            combinations << UpdateChoice::Combination{{build}, entry.value(u"with").toVariant().toStringList()};
        } else {
            together->older << build;
            together->with.removeAll(name);
        }
    }
    return combinations;
}
}

Plan::Plan(QObject *parent)
    : QObject(parent)
    , m_updates(new UpdateChoice(this))
    , m_removals(new PackageList(this))
{
}

bool Plan::valid() const
{
    return m_valid;
}

bool Plan::complete() const
{
    return m_complete;
}

QDateTime Plan::created() const
{
    return m_created;
}

UpdateChoice *Plan::updates() const
{
    return m_updates;
}

PackageList *Plan::removals() const
{
    return m_removals;
}

QStringList Plan::warnings() const
{
    return m_warnings;
}

QVariantList Plan::news() const
{
    return m_news;
}

void Plan::load(const QString &json)
{
    const QJsonObject plan = QJsonDocument::fromJson(json.toUtf8()).object();
    m_valid = plan.value(u"format_version").toInt() == formatVersion;
    m_complete = m_valid && plan.contains(u"upcoming");

    QList<UpdateChoice::Update> updates;
    QList<UpdateChoice::Combination> combinations;
    QList<PackageList::Package> removals;
    if (m_valid) {
        for (const QStringView entries : {u"packages", u"foreign"}) {
            for (const QJsonValue &value : plan.value(entries).toArray()) {
                const QJsonObject entry = value.toObject();
                updates << UpdateChoice::Update{entry, versions(entry), detail(entry)};
            }
        }
        combinations = installing(plan.value(u"archived").toArray());
        for (const QJsonValue &value : plan.value(u"upcoming").toArray()) {
            const QJsonObject group = value.toObject();
            UpdateChoice::Combination combination{{}, group.value(u"with").toVariant().toStringList()};
            for (const QJsonValue &build : group.value(u"builds").toArray()) {
                const QJsonObject entry = build.toObject();
                combination.older << UpdateChoice::Update{entry, versions(entry), {}, true};
            }
            combinations << combination;
        }
        for (const QJsonValue &value : plan.value(u"removals").toArray()) {
            const QJsonObject entry = value.toObject();
            removals << PackageList::Package{entry.value(u"name").toString(), entry.value(u"version").toString(), Holds::describeRemoval()};
        }
    }

    m_created = m_valid ? QDateTime::fromSecsSinceEpoch(plan.value(u"created").toInteger()) : QDateTime();
    m_warnings = m_valid ? plan.value(u"warnings").toVariant().toStringList() : QStringList();
    m_news = m_valid ? plan.value(u"news").toArray().toVariantList() : QVariantList();
    m_updates->setUpdates(updates, combinations, plan.value(u"sets").toArray());
    m_removals->setPackages(removals);
    Q_EMIT changed();
}

#include "moc_plan.cpp"
