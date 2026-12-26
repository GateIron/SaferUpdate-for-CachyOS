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

QString text(const QJsonObject &reason, QStringView field)
{
    return reason.value(field).toString();
}

QString when(const QJsonValue &seconds)
{
    return KFormat().formatRelativeDateTime(QDateTime::fromSecsSinceEpoch(seconds.toInteger()), QLocale::ShortFormat);
}

QString list(const QJsonValue &values)
{
    QStringList items;
    for (const QJsonValue &value : values.toArray()) {
        items << (value.isDouble() ? u"#%1"_s.arg(value.toInteger()) : value.toString());
    }
    return QLocale().createSeparatedList(items);
}

// Why a package that no other needs may be of use all the same, in a phrase,
// or nothing when nothing says so.
QString keptFor(const QJsonObject &use)
{
    const QString kind = ::kind(use);
    if (kind == u"itself") {
        return i18nc("@info why a package may be of use", "installed for itself");
    }
    if (kind == u"configured") {
        return i18nc("@info why a package may be of use", "kept by pacman's settings");
    }
    if (kind == u"file") {
        return i18nc("@info why a package may be of use; %1 is a file", "/%1 may be in use", text(use, u"path"));
    }
    if (kind == u"optional") {
        return i18nc("@info why a package may be of use; %1 is another package", "%1 can use it", text(use, u"package"));
    }
    if (kind == u"linked") {
        return i18nc("@info why a package may be of use; %1 is another package", "%1 may link to it", text(use, u"package"));
    }
    return {};
}

// The time waits, which skipping the waiting period lifts.
bool isTimeWait(const QString &kind)
{
    return kind == u"new_boot_build" || kind == u"new_series" || kind == u"new_build";
}

// The package that, followed through what each waits for, holds this one:
// itself when it waits for a reason of its own.
const Holds::Held &root(const Holds::Held &held, const QHash<QString, const Holds::Held *> &byName)
{
    const Holds::Held *current = &held;
    // As many steps as there are packages, should the record ever hold a loop.
    for (qsizetype steps = byName.size(); steps > 0; --steps) {
        const auto next = byName.constFind(text(current->reason, u"waits_for"));
        if (next == byName.cend() || *next == current) {
            break;
        }
        current = *next;
    }
    return *current;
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
        const PackageList::Package row{package.name, package.version, describe(package.reason)};
        breakdown.all << row;
        const QString own = kind(package.reason);
        if (isTimeWait(own) || own == u"unchecked_boot_build") {
            breakdown.delayed << row;
        } else if (own == u"reported_boot_build") {
            breakdown.reported << row;
        }
        if (isTimeWait(kind(root(package, byName).reason))) {
            ++breakdown.liftedBySkip;
        }
        if (const QString why = approvable(package.reason); !why.isEmpty()) {
            breakdown.setAside << QVariantMap{{u"name"_s, package.name}, {u"why"_s, why}};
            shown << QJsonObject{{u"name"_s, package.name}, {u"version"_s, package.version}, {u"reason"_s, package.reason}};
        }
    }
    breakdown.setAsideShown = QString::fromUtf8(QJsonDocument(shown).toJson(QJsonDocument::Compact));
    return breakdown;
}

QString Holds::describe(const QJsonObject &reason)
{
    const QString kind = ::kind(reason);
    if (kind == u"ignored") {
        return i18nc("@info why a package waits", "pacman's settings ignore it (IgnorePkg or IgnoreGroup).");
    }
    if (kind == u"missing_dependency") {
        return i18nc("@info why a package waits; %1 is a package, %2 what it needs",
                     "%1 needs %2, which no repository offers.",
                     text(reason, u"needed_by"),
                     text(reason, u"dependency"));
    }
    if (kind == u"ambiguous_dependency") {
        return i18nc("@info why a package waits; %1 is a package, %2 what it needs, %3 a list of packages",
                     "%1 needs %2, which more than one package provides: %3.",
                     text(reason, u"needed_by"),
                     text(reason, u"dependency"),
                     list(reason.value(u"providers")));
    }
    if (kind == u"held_dependency") {
        return i18nc("@info why a package waits; %1 is a package, %2 what it needs, %3 a list of packages",
                     "%1 needs %2, which only packages that wait provide: %3.",
                     text(reason, u"needed_by"),
                     text(reason, u"dependency"),
                     list(reason.value(u"held")));
    }
    if (kind == u"conflict") {
        return i18nc("@info why a package waits; %1 and %2 are packages",
                     "%1 conflicts with %2, which stays.",
                     text(reason, u"package"),
                     text(reason, u"with"));
    }
    if (kind == u"new_boot_build") {
        return i18nc("@info why a package waits; %1 is a date",
                     "Starts the computer. Waits until %1 for any reports that this build fails to boot.",
                     when(reason.value(u"qualifies")));
    }
    if (kind == u"reported_boot_build") {
        return i18nc("@info why a package waits; %1 is a list of issue numbers",
                     "Starts the computer, and this build is reported to fail to boot: %1.",
                     list(reason.value(u"reports")));
    }
    if (kind == u"unchecked_boot_build") {
        const QJsonValue readable = reason.value(u"readable_from");
        if (readable.isDouble()) {
            return i18nc("@info why a package waits; %1 is a date",
                         "Starts the computer, and CachyOS's kernel tracker could not be read to check this build for reports that it fails to "
                         "boot. It can be read again %1.",
                         when(readable));
        }
        return i18nc("@info why a package waits",
                     "Starts the computer, and CachyOS's kernel tracker could not be read to check this build for reports that it fails to boot.");
    }
    if (kind == u"new_series") {
        return i18nc("@info why a package waits; %1 is a version series such as 6.33, %2 a date",
                     "Begins the new %1 series. Waits until %2 for it to settle.",
                     text(reason, u"series"),
                     when(reason.value(u"qualifies")));
    }
    if (kind == u"new_build") {
        return i18nc("@info why a package waits; %1 is a date", "A new build. Waits until %1 for it to settle.", when(reason.value(u"qualifies")));
    }
    if (kind == u"same_source") {
        return i18nc("@info why a package waits; %1 is a package", "Built from the same source as %1, which waits.", text(reason, u"waits_for"));
    }
    if (kind == u"same_group") {
        return i18nc("@info why a package waits; %1 is a package, %2 a group of packages",
                     "Released together with %1 in %2, and waits with it.",
                     text(reason, u"waits_for"),
                     text(reason, u"group"));
    }
    if (kind == u"depends_on_held") {
        return i18nc("@info why a package waits; %1 is a package, %2 the dependency as it is stated",
                     "Built against the new %1 (%2), which waits.",
                     text(reason, u"waits_for"),
                     text(reason, u"dependency"));
    }
    if (kind == u"needed_by_held") {
        return i18nc("@info why a package waits; %1 is a package, %2 the dependency as it is stated",
                     "%1 waits, and still needs this package as it is (%2).",
                     text(reason, u"waits_for"),
                     text(reason, u"dependency"));
    }
    if (kind == u"everything_waits") {
        return i18nc("@info why a package waits; %1 is a package", "Every update waits while %1 waits.", text(reason, u"waits_for"));
    }
    if (kind == u"build_needs_held") {
        return i18nc("@info why a package waits; %1 is a package, %2 the build dependency as it is stated",
                     "Building it needs the new %1 (%2), which waits.",
                     text(reason, u"waits_for"),
                     text(reason, u"dependency"));
    }
    if (kind == u"unread_news") {
        return i18nc("@info why a package waits; %1 is the title of a news item",
                     "Every update waits until the news “%1” is read and acknowledged: it asks for manual steps with this update.",
                     text(reason, u"title"));
    }
    if (kind == u"unsupported_gpu") {
        return i18nc("@info why a package waits; %1 is a driver series such as 590, %2 a graphics card's id, %3 a driver to install instead",
                     "The %1 driver no longer supports this computer's graphics card (%2). Install %3 in its place: sudo chwd -i %3",
                     text(reason, u"series"),
                     text(reason, u"device"),
                     text(reason, u"instead"));
    }
    if (const QString why = approvable(reason); !why.isEmpty()) {
        return i18nc("@info why a package waits; %1 is why, in a phrase", "%1.", why);
    }
    if (kind == u"aur_unread") {
        return i18nc("@info why a package waits; %1 is the dependency as it is stated",
                     "Needs %1, which no repository has, and the AUR could not be read to look for it. It waits until the next check.",
                     text(reason, u"dependency"));
    }
    if (kind == u"changed_in_aur") {
        return i18nc("@info why a package waits; %1 says what changed",
                     "Its build in the AUR changed after it was planned: %1. It waits until the next check.",
                     text(reason, u"now"));
    }
    if (kind == u"srcinfo_differs") {
        return i18nc("@info why a package waits", "Its .SRCINFO in the AUR does not say what its PKGBUILD builds. It waits until its maintainer corrects it.");
    }
    if (kind == u"no_builder") {
        const QString missing = text(reason, u"missing");
        if (missing == u"account") {
            return i18nc("@info why a package waits",
                         "The account saferupdate-build, which builds packages from the AUR, is missing. Reinstalling SaferUpdate makes it.");
        }
        return i18nc("@info why a package waits; %1 is a package to install",
                     "Building it needs %1, which is not installed.",
                     missing == u"base_devel" ? u"base-devel"_s : missing);
    }
    if (kind == u"unsigned_release") {
        const QString problem = text(reason, u"problem");
        if (problem == u"no_key") {
            return i18nc("@info why a package waits", "SaferUpdate's rules give no key to check GateIron's releases with.");
        }
        if (problem == u"no_signature") {
            return i18nc("@info why a package waits", "Its release from GateIron is not signed.");
        }
        if (problem == u"keyring_required") {
            return i18nc("@info why a package waits",
                         "pacman's LocalFileSigLevel accepts only packages signed by a key in pacman's keyring, which GateIron's is not. Install it by hand, "
                         "or relax that setting.");
        }
        return i18nc("@info why a package waits", "Its release from GateIron is not signed with GateIron's key.");
    }
    return i18nc("@info why a package waits, for a reason added after this version", "Waits for a reason this version of SaferUpdate does not know.");
}

QString Holds::approvable(const QJsonObject &reason)
{
    const QString kind = ::kind(reason);
    if (kind == u"flagged") {
        return i18nc("@info why a package waits; %1 is a date",
                     "Changed hands or was new to this computer not long ago, and is flagged in the AUR since %1, which can warn that it is harmful; waits "
                     "until the flag is cleared",
                     when(reason.value(u"since")));
    }
    if (kind == u"in_the_way") {
        QStringList removes;
        for (const QJsonValue &value : reason.value(u"removes").toArray()) {
            const QJsonObject package = value.toObject();
            const QString name = package.value(u"name").toString();
            const QString use = keptFor(package.value(u"kept_for").toObject());
            removes << (use.isEmpty() ? name : i18nc("@item %1 is a package, %2 why it may be of use", "%1 (%2)", name, use));
        }
        return i18nc("@info why a package waits; %1 is a list of packages, each with why it may be of use",
                     "Installing it removes %1, which no other package needs",
                     QLocale().createSeparatedList(removes));
    }
    QString why;
    if (kind == u"maintainer_changed") {
        const QString from = text(reason, u"from");
        why = from.isEmpty()
            ? i18nc("@info why a package waits; %1 is an AUR account", "Had no maintainer in the AUR, and %1 maintains it now", text(reason, u"to"))
            : i18nc("@info why a package waits; %1 and %2 are AUR accounts", "Its maintainer in the AUR changed from %1 to %2", from, text(reason, u"to"));
    } else if (kind == u"co_maintainers_added") {
        why = i18nc("@info why a package waits; %1 is a list of AUR accounts", "New co-maintainers in the AUR: %1", list(reason.value(u"names")));
    } else if (kind == u"record_lost") {
        why = i18nc("@info why a package waits", "SaferUpdate's record of who maintains it could not be read, so it waits as after a change of hands");
    } else if (kind == u"on_probation") {
        why = i18nc("@info why a package waits", "Changed hands or was new to this computer not long ago, so each new build of it waits");
    } else if (kind == u"orphaned") {
        why = i18nc("@info why a package waits", "Has no maintainer in the AUR");
    } else if (kind == u"new_from_aur") {
        const QJsonArray alternatives = reason.value(u"alternatives").toArray();
        why = alternatives.isEmpty() ? i18nc("@info why a package waits; %1 is a package", "New to this computer, needed by %1", text(reason, u"needed_by"))
                                     : i18nc("@info why a package waits; %1 is a package, %2 what it needs, %3 a list of packages",
                                             "New to this computer, needed by %1 for %2, which %3 can also provide",
                                             text(reason, u"needed_by"),
                                             text(reason, u"dependency"),
                                             list(alternatives));
    } else {
        return {};
    }
    // Whole days, rounded up, so that the last day counts as one rather
    // than none.
    const qint64 left = reason.value(u"qualifies").toInteger() - QDateTime::currentSecsSinceEpoch();
    const qint64 days = (left + 86'399) / 86'400;
    return days > 0 ? i18ncp("@info %2 is why a package waits", "%2; installs by itself in %1 day", "%2; installs by itself in %1 days", days, why)
                    : i18nc("@info %1 is why a package waited", "%1; installs by itself at the next update", why);
}

QString Holds::describeRemoval(const QJsonObject &because)
{
    const QString kind = ::kind(because);
    if (kind == u"conflict") {
        return i18nc("@info why a package is removed; %1 is a package", "No package needs it, and %1 conflicts with it.", text(because, u"with"));
    }
    if (kind == u"obsolete") {
        return i18nc("@info why a package is removed; %1 is the dependency as it is stated",
                     "No package needs it, it is no longer offered anywhere, and it needs %1, which the update replaces.",
                     text(because, u"dependency"));
    }
    return i18nc("@info why a package is removed, for a reason added after this version", "It is in the way of an update.");
}
