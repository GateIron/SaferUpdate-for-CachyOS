// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "holds.h"

#include <KLocalizedString>

#include <QJsonArray>
#include <QLocale>
#include <QSet>

using namespace Qt::StringLiterals;

namespace
{
QString kind(const QJsonObject &reason)
{
    return reason.value(u"kind").toString();
}

QDateTime end(const QJsonObject &reason, QStringView field = u"qualifies")
{
    return QDateTime::fromSecsSinceEpoch(reason.value(field).toInteger());
}

// The minute by which the wait is over.
QString endTime(const QJsonObject &reason, QStringView field = u"qualifies")
{
    return QLocale().toString(end(reason, field).addSecs(59), QLocale::ShortFormat);
}

QString day(const QJsonObject &reason, QStringView field)
{
    return QLocale().toString(end(reason, field).date(), QLocale::ShortFormat);
}

// Escaped, for a sentence shown as rich text.
QString text(const QJsonObject &reason, QStringView field)
{
    return reason.value(field).toString().toHtmlEscaped();
}

QString link(const QString &address, const QString &label)
{
    return u"<a href=\"%1\">%2</a>"_s.arg(address.toHtmlEscaped(), label);
}

QString list(const QJsonValue &values)
{
    QStringList items;
    for (const QJsonValue &value : values.toArray()) {
        items << value.toString().toHtmlEscaped();
    }
    return QLocale().createSeparatedList(items);
}

QString issues(const QJsonValue &numbers)
{
    QStringList items;
    for (const QJsonValue &value : numbers.toArray()) {
        const QString number = QString::number(value.toInteger());
        items << link(u"https://github.com/CachyOS/linux-cachyos/issues/"_s + number, u'#' + number);
    }
    return QLocale().createSeparatedList(items);
}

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

QString titled(const QJsonObject &item)
{
    const QString address = item.value(u"link").toString();
    const QString title = text(item, u"title");
    return address.startsWith(u"https://") ? link(address, title) : title;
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

bool waited(const QJsonObject &reason)
{
    return end(reason) <= QDateTime::currentDateTime();
}

QString validation(const QJsonObject &reason)
{
    return waited(reason) ? i18nc("@info", "It has been validated, and installs automatically with the next update.")
                          : i18nc("@info %1 is a date and time", "Held for safety validation until %1.", endTime(reason));
}

// Empty when it waits for anything but to be trusted.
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
                                   : i18nc("@info %1 is a date and time", "Holding it until %1 to validate it.", endTime(reason)));
    }
    QString what;
    if (kind == u"maintainer_changed") {
        const QString from = text(reason, u"from");
        const QString to = text(reason, u"to");
        what = from.isEmpty()
            ? i18nc("@info why a package waits; %1 is a person's account", "Its maintainer has changed to %1, which is a recurring malware risk factor.", to)
            : i18nc("@info why a package waits; %1 and %2 are people's accounts",
                    "Its maintainer has changed from %1 to %2, which is a recurring malware risk factor.",
                    from,
                    to);
        if (reason.contains(u"active_since")) {
            what = note(what, i18nc("@info %1 is a person's account, %2 a date", "%1 has made changes to it since %2.", to, day(reason, u"active_since")));
        }
    } else if (kind == u"co_maintainers_added") {
        what = i18nc("@info why a package waits", "It has new co-maintainers, which is a recurring malware risk factor.");
    } else if (kind == u"orphaned") {
        what = i18nc("@info why a package waits", "It has no maintainer, which is a recurring malware risk factor.");
    } else if (kind == u"on_probation") {
        const QJsonValue changedHands = reason.value(u"changed_hands");
        what = !changedHands.isBool()
            ? i18nc("@info why a package waits", "It is new here or its maintainer changed recently, which are recurring malware risk factors.")
            : changedHands.toBool() ? i18nc("@info why a package waits", "Its maintainers changed recently, which is a recurring malware risk factor.")
                                    : i18nc("@info why a package waits; %1 is a date", "SaferUpdate first saw it on %1.", day(reason, u"since"));
    } else if (kind == u"record_lost") {
        what = i18nc("@info why a package waits", "Its maintainer history could not be read, so we cannot rule out a recurring malware risk factor.");
    } else {
        return {};
    }
    return note(what,
                waited(reason) ? i18nc("@info", "It has been validated, and installs automatically with the next update.")
                               : i18nc("@info %1 is a date and time", "Holding update until %1 to validate it.", endTime(reason)));
}

// Empty when it waits for anything but what it would remove.
QString removing(const QString &name, const QJsonObject &reason, bool awaited)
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
    QString what = i18ncp("@info %2 is the package that waits, %3 what it removes: one package or a list",
                          "%2 can't be updated until %3 is removed. %3 looks unused, but that can't be confirmed, and something you use could stop working.",
                          "%2 can't be updated until %3 are removed. They look unused, but that can't be confirmed, and something you use could stop working.",
                          names.size(),
                          name,
                          QLocale().createSeparatedList(names));
    users.removeDuplicates();
    if (!users.isEmpty()) {
        what = note(what,
                    i18ncp("@info %2 is one package or a list",
                           "It may be used by %2.",
                           "They may be used by %2.",
                           names.size(),
                           QLocale().createSeparatedList(users)));
    }
    return note(what,
                awaited ? i18nc("@info %1 is a package", "If you leave it, everything else still updates and only %1 and what needs it wait.", name)
                        : i18nc("@info %1 is a package", "If you leave it, everything else still updates and only %1 waits.", name));
}

// The waits a person may skip but for those of the AUR: for time to pass, or
// for a package to be checked or a problem with it fixed.
bool isDelay(const QString &kind)
{
    return kind == u"new_boot_build" || kind == u"new_series" || kind == u"new_build" || kind == u"unchecked_boot_build" || kind == u"reported_problem";
}
}

Holds::Breakdown Holds::breakDown(const QList<Held> &held)
{
    Breakdown breakdown;
    QSet<QString> awaited;
    for (const Held &package : held) {
        for (const QString &other : waitsFor(package.reason)) {
            awaited << other;
        }
    }
    for (const Held &package : held) {
        const PackageList::Package row{package.name, package.version, describe(package.name, package.reason, awaited.contains(package.name))};
        breakdown.all << row;
        const QString kind = ::kind(package.reason);
        if (kind == u"reported_boot_build" || kind == u"reported_problem") {
            breakdown.reported << row;
        } else if (isDelay(kind)) {
            breakdown.delayed << row;
        }
    }
    return breakdown;
}

bool Holds::isRiskFactor(const QJsonObject &reason)
{
    static const QSet<QString> factors{u"flagged"_s, u"maintainer_changed"_s, u"co_maintainers_added"_s, u"orphaned"_s};
    return factors.contains(kind(reason)) || (kind(reason) == u"on_probation" && reason.value(u"changed_hands").toBool(true));
}

bool Holds::isFailedBuild(const QJsonObject &reason)
{
    return kind(reason) == u"build_failed" || kind(reason) == u"update_build_failed";
}

Holds::Concern Holds::concern(const QJsonObject &reason, const QHash<QString, QJsonObject> &why)
{
    QStringList next = waitsFor(reason);
    if (next.isEmpty()) {
        const QString kind = ::kind(reason);
        return !untrusted(reason).isEmpty() ? Concern::Aur : kind == u"in_the_way" ? Concern::Removal : isDelay(kind) ? Concern::Core : Concern::Blocked;
    }
    QSet<QString> seen;
    while (!next.isEmpty()) {
        const QString name = next.takeLast();
        const auto found = why.constFind(name);
        if (seen.contains(name) || found == why.cend()) {
            continue;
        }
        seen << name;
        if (const QStringList further = waitsFor(*found); !further.isEmpty()) {
            next << further;
        } else if (const Concern root = concern(*found, why); root == Concern::Aur || root == Concern::Removal) {
            return root;
        }
    }
    return Concern::Core;
}

QStringList Holds::waitsFor(const QJsonObject &reason)
{
    if (kind(reason) == u"held_dependency") {
        return reason.value(u"held").toVariant().toStringList();
    }
    const QString other = reason.value(u"waits_for").toString();
    return other.isEmpty() ? QStringList() : QStringList{other};
}

QDateTime Holds::until(const QJsonObject &reason)
{
    return reason.contains(u"qualifies") && !waited(reason) ? end(reason) : QDateTime();
}

QString Holds::describe(const QString &name, const QJsonObject &reason, bool awaited)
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
                     shortList(reason.value(u"providers").toVariant().toStringList()).toHtmlEscaped());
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
    if (kind == u"computer_needs") {
        return i18nc("@info why a package waits; %1 and %2 are packages",
                     "Blocked because %1 is incompatible with '%2', which the computer needs.",
                     text(reason, u"package"),
                     text(reason, u"with"));
    }
    if (kind == u"new_boot_build") {
        return note(bootPart(name), validation(reason));
    }
    if (kind == u"reported_boot_build") {
        return note(bootPart(name),
                    i18ncp("@info %2 is a list of links to reports",
                           "Skipped due to report of system-breaking failure, issue %2.",
                           "Skipped due to reports of system-breaking failure, issues %2.",
                           reason.value(u"reports").toArray().size(),
                           issues(reason.value(u"reports"))));
    }
    if (kind == u"reported_problem") {
        QStringList problems;
        for (const QJsonValue &problem : reason.value(u"problems").toArray()) {
            problems << titled(problem.toObject());
        }
        const QString reports = QLocale().createSeparatedList(problems);
        if (Holds::until(reason).isValid()) {
            return i18ncp("@info why a package waits; %2 is a link to a report or a list of them, %3 a date",
                          "Held until %3 due to a problem reported in the version before it: %2.",
                          "Held until %3 due to problems reported in the version before it: %2.",
                          problems.size(),
                          reports,
                          endTime(reason));
        }
        return i18ncp("@info why a package waits; %2 is a link to a report or a list of them",
                      "Held due to a reported problem: %2.",
                      "Held due to reported problems: %2.",
                      problems.size(),
                      reports);
    }
    if (kind == u"unchecked_boot_build") {
        const QString again = reason.value(u"readable_from").isDouble()
            ? i18nc("@info %1 is a date and time", "Trying again %1.", endTime(reason, u"readable_from"))
            : i18nc("@info", "Trying again at the next check.");
        return note(bootPart(name), note(i18nc("@info why a package waits", "Held because we could not check it for problem reports."), again));
    }
    if (kind == u"new_series") {
        const QString what = name == u"grub" || name == u"limine" || name == u"refind"
            ? bootPart(name)
            : i18nc("@info what a package is", "A significant update that impacts many programs.");
        return note(what, validation(reason));
    }
    if (kind == u"new_build") {
        return validation(reason);
    }
    if (kind == u"same_source" || kind == u"same_group" || kind == u"depends_on_held" || kind == u"everything_waits" || kind == u"build_needs_held") {
        return dependentOn(text(reason, u"waits_for"));
    }
    if (kind == u"needed_by_held") {
        return i18nc("@info why a package waits; %1 is a package", "Held as a dependency of %1.", text(reason, u"waits_for"));
    }
    if (kind == u"needs_module") {
        return i18nc("@info why a kernel waits; %1 is a package", "Held until %1 can be built for this kernel.", text(reason, u"waits_for"));
    }
    if (isFailedBuild(reason)) {
        const QString builtFor = text(reason, u"built_for");
        const QString why = kind == u"update_build_failed" ? i18nc("@info why a package waits", "Held because it could not be built.")
            : builtFor.isEmpty() ? i18nc("@info why a package waits", "Held because it could not be built for the new kernel.")
                                 : i18nc("@info why a package waits; %1 is a package", "Held because it could not be built for the new %1.", builtFor);
        return note(why,
                    end(reason, u"again") <= QDateTime::currentDateTime()
                        ? i18nc("@info", "Trying again at the next check.")
                        : i18nc("@info %1 is a date and time", "Trying again %1.", endTime(reason, u"again")));
    }
    if (kind == u"unread_news") {
        return i18nc("@info why a package waits; %1 is the title of a news item", "Held pending handling of manual steps from %1.", titled(reason));
    }
    if (kind == u"unsupported_gpu") {
        return i18nc("@info why a package waits; %1 is the name of a driver",
                     "Blocked because this driver no longer supports your graphics card, which needs the %1 driver instead.",
                     text(reason, u"instead"));
    }
    if (const QString why = untrusted(reason); !why.isEmpty()) {
        return why;
    }
    if (const QString why = removing(name, reason, awaited); !why.isEmpty()) {
        return why;
    }
    if (kind == u"not_picked") {
        return i18nc("@info why a package waits", "It was not selected.");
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

QString Holds::shortList(QStringList names)
{
    constexpr int most = 4;
    if (names.size() > most) {
        const int more = int(names.size()) - (most - 1);
        names.resize(most - 1);
        names << i18ncp("@item ends a list of names", "%1 more", "%1 more", more);
    }
    return QLocale().createSeparatedList(names);
}

QString Holds::describeRemoval(const QJsonObject &because)
{
    if (::kind(because) == u"chosen") {
        return i18nc("@info why a package is removed; %1 is a package", "Incompatible with %1.", text(because, u"with"));
    }
    return i18nc("@info why a package is removed", "Unused and incompatible with software to be installed.");
}
