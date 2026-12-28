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
    , m_dependent(new PackageList(this))
    , m_other(new PackageList(this))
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

PackageList *Plan::dependent() const
{
    return m_dependent;
}

PackageList *Plan::other() const
{
    return m_other;
}

int Plan::readyCount() const
{
    return m_ready->rowCount() + m_foreign->rowCount() + m_gateiron->rowCount();
}

int Plan::liftedBySkip() const
{
    return m_liftedBySkip;
}

int Plan::pendingCount() const
{
    return m_held->rowCount() - m_blockedCount;
}

int Plan::blockedCount() const
{
    return m_blockedCount;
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

QVariantList Plan::inTheWay() const
{
    return m_inTheWay;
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
                                          i18nc("@info", "A prior build that has passed the validation period.")};
        }
        for (const QJsonValue &value : plan.value(u"removals").toArray()) {
            const QJsonObject entry = value.toObject();
            removals << PackageList::Package{entry.value(u"name").toString(), entry.value(u"version").toString(), Holds::describeRemoval()};
        }
        for (const QJsonValue &value : plan.value(u"foreign").toArray()) {
            const QJsonObject entry = value.toObject();
            const QString name = entry.value(u"name").toString();
            if (installs(entry)) {
                const QString version = entry.value(u"version").toString();
                const QString from = entry.value(u"from").toString();
                // The same version built again, to go with a library or a
                // language that updates.
                const QString versions = from.isEmpty() ? version
                    : from == version                   ? i18nc("@item a version", "%1 (rebuilt)", version)
                                                        : i18nc("@item a version change", "%1 → %2", from, version);
                const PackageList::Package package{name, versions, QString()};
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
    m_inTheWay = holds.inTheWay;
    m_liftedBySkip = holds.liftedBySkip;
    m_blockedCount = holds.blocked;
    m_ready->setPackages(ready);
    m_foreign->setPackages(foreign);
    m_gateiron->setPackages(gateiron);
    m_removals->setPackages(removals);
    m_held->setPackages(holds.all);
    m_delayed->setPackages(holds.delayed);
    m_reported->setPackages(holds.reported);
    m_dependent->setPackages(holds.dependent);
    m_other->setPackages(holds.other);
    Q_EMIT changed();
}

#include "moc_plan.cpp"
