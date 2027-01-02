// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "plan.h"

#include "holds.h"
#include "stamp.h"

#include <KLocalizedString>

#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLocale>
#include <QRegularExpression>
#include <QSettings>
#include <QStandardPaths>

#include <algorithm>

using namespace Qt::StringLiterals;

namespace
{
constexpr int formatVersion = 1;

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

QStringList buildChanges(const QJsonObject &package)
{
    QStringList changes;
    for (const QJsonValue &value : package.value(u"build_changes").toArray()) {
        if (value == u"download_address"_s) {
            changes << i18nc("@info about an update from the AUR", "This update changes where it downloads from.");
        } else if (value == u"script"_s) {
            changes << i18nc("@info about an update from the AUR", "This update changes its build script.");
        }
    }
    return changes;
}

// The older builds that install. Those that install only together are one
// combination: each names all the others.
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

// Which builds conflict: another of either is another conflict.
QString builds(const QVariantMap &conflict)
{
    const QStringList both{conflict.value(u"package"_s).toString(),
                           conflict.value(u"version"_s).toString(),
                           conflict.value(u"with"_s).toString(),
                           conflict.value(u"with_version"_s).toString()};
    return both.join(u' ');
}

QVariantList conflictsIn(const QJsonObject &plan)
{
    QVariantList conflicts;
    for (const QJsonValue &value : plan.value(u"conflicts").toArray()) {
        QVariantMap conflict = value.toObject().toVariantMap();
        const QStringList both{conflict.value(u"package"_s).toString(), conflict.value(u"with"_s).toString()};
        QVariantList choices;
        for (const QJsonValue &choice : value.toObject().value(u"choices").toArray()) {
            QVariantMap told = choice.toObject().toVariantMap();
            told.insert(u"needing"_s, Holds::shortList(told.value(u"needed_by"_s).toStringList()));
            QStringList also = told.value(u"installs"_s).toStringList() + told.value(u"brings"_s).toMap().keys();
            also.removeIf([&both](const QString &name) {
                return both.contains(name);
            });
            told.insert(u"also"_s, Holds::shortList(also));
            const QString keeps = both.at(told.value(u"removes"_s) == both.first() ? 1 : 0);
            told.insert(u"keeps"_s, keeps);
            QStringList blocked;
            for (const QString &other : told.value(u"blocked_by"_s).toStringList()) {
                blocked << Holds::describe(keeps, {{u"kind"_s, u"conflict"_s}, {u"package"_s, keeps}, {u"with"_s, other}}, false);
            }
            told.insert(u"blocked"_s, blocked.join(u"<br/>"));
            choices << told;
        }
        conflict.insert(u"choices"_s, choices);
        conflicts << conflict;
    }
    return conflicts;
}

// What waits until a news item is acknowledged, or empty for a plan from
// 0.9.3 or before, which does not say.
QString held(const QJsonObject &notice)
{
    if (!notice.contains(u"packages")) {
        return {};
    }
    if (notice.value(u"holds_everything").toBool()) {
        return i18nc("@info of a news item", "Holds every update.");
    }
    const QStringList packages = notice.value(u"packages").toVariant().toStringList();
    if (packages.isEmpty()) {
        return i18nc("@info of a news item", "Holds no update.");
    }
    return i18nc("@info of a news item; %1 is a package or a list", "Holds %1.", Holds::shortList(packages));
}

QVariantList newsIn(const QJsonObject &plan)
{
    QVariantList news;
    for (const QJsonValue &value : plan.value(u"news").toArray()) {
        const QString link = value[u"link"].toString();
        const QString title = value[u"title"].toString().toHtmlEscaped();
        // A feed's links are opened only on the web, never as a file or a
        // program's own scheme.
        const QString page = link.startsWith("https://"_L1) ? link : QString();
        news << QVariantMap{
            {u"id"_s, value[u"digest"].toString(value[u"id"].toString())},
            {u"publisher"_s, link.startsWith("https://cachyos.org/"_L1) ? u"CachyOS"_s : u"Arch Linux"_s},
            {u"day"_s, QLocale().toString(QDateTime::fromSecsSinceEpoch(value[u"published"].toInteger()).date(), QLocale::LongFormat)},
            {u"heading"_s, page.isEmpty() ? title : u"<a href=\"%1\">%2</a>"_s.arg(page.toHtmlEscaped(), title)},
            {u"holds"_s, held(value.toObject())},
        };
    }
    return news;
}

const QString skippedKey = u"SkippedConflicts"_s;

QSettings settings()
{
    return QSettings(QStandardPaths::writableLocation(QStandardPaths::GenericConfigLocation) + u"/saferupdate-trayrc"_s, QSettings::IniFormat);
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

QString Plan::when() const
{
    return stamp(m_created);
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

bool Plan::snapshots() const
{
    return m_snapshots;
}

bool Plan::asksAbout(const QString &message) const
{
    static const QRegularExpression notInNames(uR"([^\w@.+-]+)"_s);
    const QStringList words = message.split(notInNames, Qt::SkipEmptyParts);
    return std::ranges::any_of(m_conflicts, [&words](const QVariant &conflict) {
        const QVariantMap packages = conflict.toMap();
        return words.contains(packages.value(u"package"_s).toString()) && words.contains(packages.value(u"with"_s).toString());
    });
}

QVariantList Plan::conflicts() const
{
    const QStringList skipped = settings().value(skippedKey).toStringList();
    QVariantList asked = m_conflicts;
    asked.removeIf([&skipped](const QVariant &conflict) {
        return skipped.contains(builds(conflict.toMap()));
    });
    return asked;
}

QString Plan::pickedFor(const QVariantMap &choice) const
{
    QJsonArray picked = m_updates->picks(QJsonArray::fromVariantList(choice.value(u"installs"_s).toList()));
    picked << QJsonObject{{u"name"_s, choice.value(u"removes"_s).toString()},
                          {u"version"_s, choice.value(u"version"_s).toString()},
                          {u"remove"_s, true},
                          {u"keeps"_s, choice.value(u"keeps"_s).toString()},
                          {u"brings"_s, QJsonObject::fromVariantMap(choice.value(u"brings"_s).toMap())}};
    return QString::fromUtf8(QJsonDocument(picked).toJson(QJsonDocument::Compact));
}

void Plan::skip(const QVariantMap &conflict)
{
    QSettings kept = settings();
    kept.setValue(skippedKey, kept.value(skippedKey).toStringList() << builds(conflict));
    Q_EMIT conflictsChanged();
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
                updates << UpdateChoice::Update{entry, versions(entry), detail(entry), false, buildChanges(entry)};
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
            removals << PackageList::Package{entry.value(u"name").toString(),
                                             entry.value(u"version").toString(),
                                             Holds::describeRemoval(entry.value(u"because").toObject())};
        }
    }

    m_created = m_valid ? QDateTime::fromSecsSinceEpoch(plan.value(u"created").toInteger()) : QDateTime();
    m_warnings = m_valid ? plan.value(u"warnings").toVariant().toStringList() : QStringList();
    m_news = m_valid ? newsIn(plan) : QVariantList();
    m_snapshots = m_valid && plan.value(u"snapshots").toBool();
    // Unchanged, they stay as they are under the pointer: a change makes their
    // buttons again.
    const QVariantList conflicts = m_valid ? conflictsIn(plan) : QVariantList();
    const bool conflictsDiffer = conflicts != m_conflicts;
    m_conflicts = conflicts;
    m_updates->setUpdates(updates, combinations, plan.value(u"sets").toArray());
    m_removals->setPackages(removals);
    Q_EMIT changed();
    if (conflictsDiffer) {
        Q_EMIT conflictsChanged();
    }
}

#include "moc_plan.cpp"
