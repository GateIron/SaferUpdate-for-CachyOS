// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "holds.h"

#include <KFormat>
#include <KLocalizedString>

#include <QDateTime>
#include <QHash>
#include <QJsonArray>
#include <QJsonDocument>
#include <QLocale>

using namespace Qt::StringLiterals;

namespace
{
QString kind(const QJsonObject &reason)
{
    return reason.value(u"kind").toString();
}

// The day a wait ends on, and as which begins it is over, whatever the
// hour: the service counts the same (Rules::counting_days_in).
QDate endDay(const QJsonObject &reason)
{
    return QDateTime::fromSecsSinceEpoch(reason.value(u"qualifies").toInteger()).date();
}

QString day(const QJsonObject &reason)
{
    return QLocale().toString(endDay(reason), QLocale::ShortFormat);
}

// Text from elsewhere, for a sentence shown as rich text.
QString text(const QJsonObject &reason, QStringView field)
{
    return reason.value(field).toString().toHtmlEscaped();
}

QString link(const QString &address, const QString &label)
{
    return u"<a href=\"%1\">%2</a>"_s.arg(address.toHtmlEscaped(), label);
}

QString when(const QJsonValue &seconds)
{
    return KFormat().formatRelativeDateTime(QDateTime::fromSecsSinceEpoch(seconds.toInteger()), QLocale::ShortFormat);
}

QString list(const QJsonValue &values)
{
    QStringList items;
    for (const QJsonValue &value : values.toArray()) {
        items << value.toString().toHtmlEscaped();
    }
    return QLocale().createSeparatedList(items);
}

// Reports in CachyOS's kernel tracker, each a link to itself.
QString issues(const QJsonValue &numbers)
{
    QStringList items;
    for (const QJsonValue &value : numbers.toArray()) {
        const QString number = QString::number(value.toInteger());
        items << link(u"https://github.com/CachyOS/linux-cachyos/issues/"_s + number, u'#' + number);
    }
    return QLocale().createSeparatedList(items);
}

// What a package that starts the computer is, to a person.
QString bootPart(const QString &name)
{
    if (name.contains(u"nvidia")) {
        return i18nc("@info what a package is", "The graphics driver.");
    }
    if (name == u"grub" || name == u"limine" || name == u"refind") {
        return i18nc("@info what a package is", "The boot manager.");
    }
    return i18nc("@info what a package is", "The core OS.");
}

// The two halves of a note: what a package is or what happened to it, and
// what is done about it.
QString note(const QString &what, const QString &then)
{
    return i18nc("@info two sentences, one after the other", "%1 %2", what, then);
}

QString dependentOn(const QString &packages)
{
    return i18nc("@info why a package waits; %1 is one package or a list", "Held as dependent on %1.", packages);
}

// Whether the wait that ends at the reason's "qualifies" is over.
bool waited(const QJsonObject &reason)
{
    return endDay(reason) <= QDate::currentDate();
}

// Why a package from the AUR waits until it can be trusted, or nothing when
// that is not why it waits.
QString untrusted(const QJsonObject &reason)
{
    const QString kind = ::kind(reason);
    if (kind == u"flagged") {
        return i18nc("@info why a package waits",
                     "It is new here or its maintainer changed recently, and users have flagged it. Both are recurring malware risk factors. Held until "
                     "the flag is cleared.");
    }
    if (kind == u"new_from_aur") {
        const QString neededBy = text(reason, u"needed_by");
        const QJsonArray alternatives = reason.value(u"alternatives").toArray();
        const QString what = alternatives.isEmpty() ? i18nc("@info what a package is; %1 is a package", "A dependency of %1.", neededBy)
                                                    : i18nc("@info what a package is; %1 is a package, %2 a list of packages",
                                                            "A dependency of %1 (%2 would also work).",
                                                            neededBy,
                                                            list(alternatives));
        return note(what,
                    waited(reason) ? i18nc("@info", "To be installed automatically with the next update.")
                                   : i18nc("@info %1 is a date", "Holding it until %1 to validate it.", day(reason)));
    }
    QString what;
    if (kind == u"maintainer_changed") {
        what = i18nc("@info why a package waits", "Its maintainer has changed, which is a recurring malware risk factor.");
    } else if (kind == u"co_maintainers_added") {
        what = i18nc("@info why a package waits", "It has new co-maintainers, which is a recurring malware risk factor.");
    } else if (kind == u"orphaned") {
        what = i18nc("@info why a package waits", "It has no maintainer, which is a recurring malware risk factor.");
    } else if (kind == u"on_probation") {
        what = i18nc("@info why a package waits", "It is new here or its maintainer changed recently, which are recurring malware risk factors.");
    } else if (kind == u"record_lost") {
        what = i18nc("@info why a package waits", "Its maintainer history could not be read, so we cannot rule out a recurring malware risk factor.");
    } else {
        return {};
    }
    return note(what,
                waited(reason) ? i18nc("@info", "It has been validated, and installs automatically with the next update.")
                               : i18nc("@info %1 is a date", "Holding update until %1 to validate it.", day(reason)));
}

// What an update would remove, and why that needs a person, or nothing
// when that is not why it waits.
QString removing(const QJsonObject &reason)
{
    if (kind(reason) != u"in_the_way") {
        return {};
    }
    QStringList names;
    QStringList users;
    for (const QJsonValue &value : reason.value(u"removes").toArray()) {
        const QJsonObject package = value.toObject();
        names << text(package, u"name");
        const QJsonObject use = package.value(u"kept_for").toObject();
        if (const QString user = text(use, u"package"); !user.isEmpty()) {
            users << user;
        }
    }
    const QString what = i18nc("@info %1 is one package or a list",
                               "Requires removal of %1, which appears to have nothing depending on it. But we cannot confirm it is unused.",
                               QLocale().createSeparatedList(names));
    users.removeDuplicates();
    return users.isEmpty() ? what : note(what, i18nc("@info %1 is one package or a list", "It may be used by %1.", QLocale().createSeparatedList(users)));
}

// The time waits, which skipping the waiting period lifts.
bool isTimeWait(const QString &kind)
{
    return kind == u"new_boot_build" || kind == u"new_series" || kind == u"new_build";
}

// The core components' own reasons: a wait, or reports that it does not
// start the computer.
bool isCore(const QString &kind)
{
    return isTimeWait(kind) || kind == u"unchecked_boot_build" || kind == u"reported_boot_build";
}

QString json(const QJsonArray &entries)
{
    return QString::fromUtf8(QJsonDocument(entries).toJson(QJsonDocument::Compact));
}

// The packages a package waits for: any of several it could use, or one.
QStringList waitsFor(const QJsonObject &reason)
{
    if (kind(reason) == u"held_dependency") {
        return reason.value(u"held").toVariant().toStringList();
    }
    return {reason.value(u"waits_for").toString()};
}

// Whether the package waits for a reason that is one of kinds, its own or
// that of a package it waits for, however many are between.
bool waitsOn(const Holds::Held &held, bool (*kinds)(const QString &), const QHash<QString, const Holds::Held *> &byName)
{
    QList<const Holds::Held *> found{&held};
    for (qsizetype next = 0; next < found.size(); ++next) {
        if (kinds(kind(found.at(next)->reason))) {
            return true;
        }
        for (const QString &name : waitsFor(found.at(next)->reason)) {
            const Holds::Held *other = byName.value(name);
            if (other && !found.contains(other)) {
                found << other;
            }
        }
    }
    return false;
}
}

Holds::Breakdown Holds::breakDown(const QList<Held> &held)
{
    QHash<QString, const Held *> byName;
    for (const Held &package : held) {
        byName.insert(package.name, &package);
    }

    Breakdown breakdown;
    QJsonArray shown;
    for (const Held &package : held) {
        const PackageList::Package row{package.name, package.version, describe(package.name, package.reason)};
        breakdown.all << row;
        const QString own = kind(package.reason);
        if (isCore(own)) {
            (own == u"reported_boot_build" ? breakdown.reported : breakdown.delayed) << row;
        } else {
            (waitsOn(package, isCore, byName) ? breakdown.dependent : breakdown.other) << row;
        }
        if (own == u"ignored") {
            ++breakdown.blocked;
        }
        if (waitsOn(package, isTimeWait, byName)) {
            ++breakdown.liftedBySkip;
        }
        const QJsonObject entry{{u"name"_s, package.name}, {u"version"_s, package.version}, {u"reason"_s, package.reason}};
        if (const QString why = untrusted(package.reason); !why.isEmpty()) {
            breakdown.setAside << QVariantMap{{u"name"_s, package.name}, {u"why"_s, why}};
            shown << entry;
        } else if (const QString why = removing(package.reason); !why.isEmpty()) {
            breakdown.inTheWay << QVariantMap{{u"name"_s, package.name}, {u"why"_s, why}, {u"shown"_s, json({entry})}};
        }
    }
    breakdown.setAsideShown = json(shown);
    return breakdown;
}

QString Holds::describe(const QString &name, const QJsonObject &reason)
{
    const QString kind = ::kind(reason);
    if (kind == u"ignored") {
        return i18nc("@info why a package waits", "Blocked from install by your custom pacman 'IgnorePkg' or 'IgnoreGroup' config settings.");
    }
    if (kind == u"missing_dependency") {
        return i18nc("@info why a package waits; %1 is what it needs",
                     "Held as dependent on %1, which is not available yet. This usually resolves itself within days.",
                     text(reason, u"dependency"));
    }
    if (kind == u"ambiguous_dependency") {
        return i18nc("@info why a package waits; %1 is a list of packages",
                     "Held as dependent on one of: %1. Install any one of them and this can proceed.",
                     list(reason.value(u"providers")));
    }
    if (kind == u"held_dependency") {
        return dependentOn(list(reason.value(u"held")));
    }
    if (kind == u"conflict") {
        return i18nc("@info why a package waits; %1 and %2 are packages",
                     "Blocked as incompatible with '%2'. If %1 is needed, you must remove '%2' to install it.",
                     text(reason, u"package"),
                     text(reason, u"with"));
    }
    if (kind == u"new_boot_build") {
        return note(bootPart(name), i18nc("@info %1 is a date", "Held for safety validation until %1.", day(reason)));
    }
    if (kind == u"reported_boot_build") {
        return note(bootPart(name),
                    i18ncp("@info %2 is a list of links to reports",
                           "Skipped due to report of system-breaking failure, issue %2.",
                           "Skipped due to reports of system-breaking failure, issues %2.",
                           reason.value(u"reports").toArray().size(),
                           issues(reason.value(u"reports"))));
    }
    if (kind == u"unchecked_boot_build") {
        const QJsonValue readable = reason.value(u"readable_from");
        const QString again =
            readable.isDouble() ? i18nc("@info %1 is a date", "Trying again %1.", when(readable)) : i18nc("@info", "Trying again at the next check.");
        return note(bootPart(name), note(i18nc("@info why a package waits", "Held because we could not check it for problem reports."), again));
    }
    if (kind == u"new_series") {
        const QString what = name == u"grub" || name == u"limine" || name == u"refind"
            ? bootPart(name)
            : i18nc("@info what a package is", "A significant update that impacts many programs.");
        return note(what, i18nc("@info %1 is a date", "Held for safety validation until %1.", day(reason)));
    }
    if (kind == u"new_build") {
        return i18nc("@info %1 is a date", "Held for safety validation until %1.", day(reason));
    }
    if (kind == u"same_source" || kind == u"same_group" || kind == u"depends_on_held" || kind == u"everything_waits" || kind == u"build_needs_held") {
        return dependentOn(text(reason, u"waits_for"));
    }
    if (kind == u"needed_by_held") {
        return i18nc("@info why a package waits; %1 is a package", "Held as a dependency of %1.", text(reason, u"waits_for"));
    }
    if (kind == u"unread_news") {
        const QString title = text(reason, u"title");
        const QString address = reason.value(u"link").toString();
        return i18nc("@info why a package waits; %1 is the title of a news item",
                     "Held pending handling of manual steps from %1.",
                     address.startsWith(u"https://") ? link(address, title) : title);
    }
    if (kind == u"unsupported_gpu") {
        return i18nc("@info why a package waits; %1 is the name of a driver",
                     "Blocked because this driver no longer supports your graphics card, which needs the %1 driver instead.",
                     text(reason, u"instead"));
    }
    if (const QString why = untrusted(reason); !why.isEmpty()) {
        return why;
    }
    if (const QString why = removing(reason); !why.isEmpty()) {
        return why;
    }
    if (kind == u"aur_unread") {
        return i18nc("@info why a package waits", "Not installed because the source became unreachable. We will try again next time.");
    }
    if (kind == u"changed_in_aur") {
        return i18nc("@info why a package waits", "Changed while we were preparing it. Held until the next check.");
    }
    if (kind == u"srcinfo_differs") {
        return i18nc("@info why a package waits", "Held due to potential signs of tampering. SaferUpdate will not install this until it is fixed.");
    }
    if (kind == u"no_builder") {
        const QString missing = text(reason, u"missing");
        if (missing == u"account") {
            return i18nc("@info why a package waits", "SaferUpdate cannot proceed due to one or more missing components. Reinstall SaferUpdate to resume.");
        }
        return i18nc("@info why a package waits; %1 is a package to install",
                     "Held due to a missing build dependency: %1.",
                     missing == u"base_devel" ? u"base-devel"_s : missing);
    }
    if (kind == u"unsigned_release") {
        if (text(reason, u"problem") == u"keyring_required") {
            return i18nc("@info why a package waits", "Blocked from install by your custom pacman 'LocalFileSigLevel' config setting.");
        }
        return i18nc("@info why a package waits",
                     "Blocked because we could not verify the publisher. This may resolve itself if it is due to an expired certificate.");
    }
    return i18nc("@info why a package waits, for a reason added after this version", "Held for a reason this version of SaferUpdate does not know.");
}

QString Holds::describeRemoval()
{
    return i18nc("@info why a package is removed", "Unused and incompatible with software to be installed.");
}
