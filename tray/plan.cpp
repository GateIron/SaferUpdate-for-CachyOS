// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "plan.h"

#include "holds.h"

#include <KLocalizedString>

#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLocale>

using namespace Qt::StringLiterals;

namespace
{
constexpr int formatVersion = 1;

QString change(const QJsonObject &package)
{
    const QString version = package.value(u"version").toString();
    const QString kind = package.value(u"change").toString();
    if (kind == u"upgrade") {
        return i18nc("@item a version change", "%1 → %2", package.value(u"from").toString(), version);
    }
    return version;
}

QString detail(const QJsonObject &package)
{
    const QString kind = package.value(u"change").toString();
    const QStringList replaces = package.value(u"replaces").toVariant().toStringList();
    if (kind == u"dependency") {
        return i18nc("@info a package new to the computer; %1 is the package that needs it", "New, needed by %1.", package.value(u"needed_by").toString());
    }
    if (!replaces.isEmpty()) {
        return i18nc("@info %1 is a list of packages", "Replaces %1.", QLocale().createSeparatedList(replaces));
    }
    return {};
}

// Why a package from the AUR is built again, if it is.
QString rebuilt(const QJsonObject &rebuild)
{
    const QString kind = rebuild.value(u"kind").toString();
    if (kind == u"dropped") {
        return i18nc("@info %1 is a package", "Built again for the new %1.", rebuild.value(u"library").toString());
    }
    if (kind == u"unresolved") {
        return i18nc("@info %1 is a library file", "Built again: nothing installed provides %1.", rebuild.value(u"soname").toString());
    }
    if (kind == u"language") {
        return i18nc("@info %1 is a language such as python, %2 its version",
                     "Built again for %1 %2.",
                     rebuild.value(u"package").toString(),
                     rebuild.value(u"to").toString());
    }
    return {};
}

bool installs(const QJsonObject &entry)
{
    return entry.value(u"status").toString() == u"install";
}
}

Plan::Plan(QObject *parent)
    : QObject(parent)
    , m_ready(new PackageList(this))
    , m_foreign(new PackageList(this))
    , m_gateiron(new PackageList(this))
    , m_removals(new PackageList(this))
    , m_held(new PackageList(this))
    , m_delayed(new PackageList(this))
    , m_reported(new PackageList(this))
{
}

bool Plan::valid() const
{
    return m_valid;
}

QDateTime Plan::created() const
{
    return m_created;
}

PackageList *Plan::ready() const
{
    return m_ready;
}

PackageList *Plan::foreign() const
{
    return m_foreign;
}

PackageList *Plan::gateiron() const
{
    return m_gateiron;
}

PackageList *Plan::removals() const
{
    return m_removals;
}

PackageList *Plan::held() const
{
    return m_held;
}

PackageList *Plan::delayed() const
{
    return m_delayed;
}

PackageList *Plan::reported() const
{
    return m_reported;
}

int Plan::readyCount() const
{
    return m_ready->rowCount() + m_foreign->rowCount() + m_gateiron->rowCount();
}

int Plan::liftedBySkip() const
{
    return m_liftedBySkip;
}

QStringList Plan::warnings() const
{
    return m_warnings;
}

QVariantList Plan::news() const
{
    return m_news;
}

QVariantList Plan::setAside() const
{
    return m_setAside;
}

QString Plan::setAsideShown() const
{
    return m_setAsideShown;
}

void Plan::load(const QString &json)
{
    const QJsonObject plan = QJsonDocument::fromJson(json.toUtf8()).object();
    m_valid = plan.value(u"format_version").toInt() == formatVersion;

    QList<PackageList::Package> ready;
    QList<PackageList::Package> foreign;
    QList<PackageList::Package> gateiron;
    QList<PackageList::Package> removals;
    QList<Holds::Held> held;
    if (m_valid) {
        for (const QJsonValue &value : plan.value(u"packages").toArray()) {
            const QJsonObject entry = value.toObject();
            const QString name = entry.value(u"name").toString();
            if (installs(entry)) {
                ready << PackageList::Package{name, change(entry), detail(entry)};
            } else {
                held << Holds::Held{name, entry.value(u"version").toString(), entry.value(u"reason").toObject()};
            }
        }
        for (const QJsonValue &value : plan.value(u"archived").toArray()) {
            const QJsonObject entry = value.toObject();
            ready << PackageList::Package{entry.value(u"name").toString(),
                                          entry.value(u"version").toString(),
                                          i18nc("@info", "An older build from CachyOS's archive, in place of the one that waits.")};
        }
        for (const QJsonValue &value : plan.value(u"removals").toArray()) {
            const QJsonObject entry = value.toObject();
            removals << PackageList::Package{entry.value(u"name").toString(),
                                             entry.value(u"version").toString(),
                                             Holds::describeRemoval(entry.value(u"because").toObject())};
        }
        for (const QJsonValue &value : plan.value(u"foreign").toArray()) {
            const QJsonObject entry = value.toObject();
            const QString name = entry.value(u"name").toString();
            if (installs(entry)) {
                const QString version = entry.value(u"version").toString();
                const QString from = entry.value(u"from").toString();
                const QString versions = from.isEmpty() || from == version ? version : i18nc("@item a version change", "%1 → %2", from, version);
                const PackageList::Package package{name, versions, rebuilt(entry.value(u"rebuild").toObject())};
                (entry.value(u"origin").toString() == u"gateiron" ? gateiron : foreign) << package;
            } else {
                held << Holds::Held{name, entry.value(u"version").toString(), entry.value(u"reason").toObject()};
            }
        }
    }
    const Holds::Breakdown holds = Holds::breakDown(held);

    m_created = m_valid ? QDateTime::fromSecsSinceEpoch(plan.value(u"created").toInteger()) : QDateTime();
    m_warnings = m_valid ? plan.value(u"warnings").toVariant().toStringList() : QStringList();
    m_news = m_valid ? plan.value(u"news").toArray().toVariantList() : QVariantList();
    m_setAside = holds.setAside;
    m_setAsideShown = holds.setAsideShown;
    m_liftedBySkip = holds.liftedBySkip;
    m_ready->setPackages(ready);
    m_foreign->setPackages(foreign);
    m_gateiron->setPackages(gateiron);
    m_removals->setPackages(removals);
    m_held->setPackages(holds.all);
    m_delayed->setPackages(holds.delayed);
    m_reported->setPackages(holds.reported);
    Q_EMIT changed();
}

#include "moc_plan.cpp"
