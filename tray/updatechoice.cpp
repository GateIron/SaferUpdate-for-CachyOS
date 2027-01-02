// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "updatechoice.h"

#include "holds.h"

#include <KFormat>
#include <KLocalizedString>

#include <QDate>
#include <QHash>
#include <QJsonDocument>
#include <QLocale>
#include <QTextDocumentFragment>

#include <algorithm>
#include <iterator>
#include <numeric>
#include <tuple>

using namespace Qt::StringLiterals;

namespace
{
QString name(const UpdateChoice::Update &update)
{
    return update.entry.value(u"name").toString();
}

// Whether it installs by itself. An older build says why only when it waits.
bool installs(const UpdateChoice::Update &update)
{
    return update.older ? !update.entry.contains(u"reason") : update.entry.value(u"status").toString() == u"install";
}

// A plan from before a person could choose says of none that waits that it may be.
bool mayBePicked(const UpdateChoice::Update &update)
{
    return installs(update) || update.older || update.entry.value(u"may_be_picked").toBool();
}

// Every reason an update waits, the first the plan's own.
QList<QJsonObject> reasons(const UpdateChoice::Update &update)
{
    if (installs(update)) {
        return {};
    }
    QList<QJsonObject> found{update.entry.value(u"reason").toObject()};
    for (const QJsonValue &also : update.entry.value(u"also").toArray()) {
        found << also.toObject();
    }
    return found;
}

// As the service's Install takes it.
QJsonObject pick(const UpdateChoice::Update &update)
{
    QJsonArray why;
    for (const QJsonObject &reason : reasons(update)) {
        why << reason;
    }
    return {{u"name"_s, name(update)}, {u"version"_s, update.entry.value(u"version")}, {u"reasons"_s, why}};
}

QJsonArray providers(const UpdateChoice::Update &update)
{
    return update.entry.value(u"providers").toArray();
}

// All that a person is shown of an update, to tell whether another plan has
// the same.
QString shown(const UpdateChoice::Update &update)
{
    QJsonArray why;
    for (const QJsonObject &reason : reasons(update)) {
        why << reason;
    }
    const QJsonArray all{name(update), update.entry.value(u"version"), update.older, why};
    return QString::fromUtf8(QJsonDocument(all).toJson(QJsonDocument::Compact));
}

QString shown(const QList<UpdateChoice::Update> &packages)
{
    QStringList all;
    for (const UpdateChoice::Update &package : packages) {
        all << shown(package);
    }
    all.sort();
    return all.join(u'\n');
}

// In bytes.
struct Download {
    qint64 left = 0;
    // Downloaded or not.
    qint64 size = 0;
    // Whether every update says how much it is.
    bool known = true;

    // 0 when it is not known.
    qint64 shown() const
    {
        return left > 0 ? left : known ? size : 0;
    }

    QString text() const
    {
        if (shown() == 0) {
            return {};
        }
        const QString size = KFormat().formatByteSize(double(shown()), 1);
        if (left == 0) {
            return i18nc("@info %1 is a size", "Downloaded (%1)", size);
        }
        return known ? size : i18nc("@info %1 is a size", "At least %1", size);
    }
};

Download download(const QList<UpdateChoice::Update> &updates)
{
    Download all;
    QSet<QString> builds;
    for (const UpdateChoice::Update &update : updates) {
        // The packages of one build from the AUR share its download.
        const QString build = update.entry.value(u"base").toString();
        if (!build.isEmpty() && builds.contains(build)) {
            continue;
        }
        builds << build;
        const qint64 size = update.entry.value(u"size").toInteger();
        const qint64 left = update.entry.value(u"downloaded").toBool() ? 0 : update.entry.value(u"download_size").toInteger(size);
        all.left += left;
        all.size += std::max(size, left);
        all.known = all.known && (size > 0 || left > 0);
    }
    return all;
}

// The places in items, which are by name: that way or the other, or by the
// size of the download, those of no known size last.
template<typename Item>
QList<int> inOrder(const QList<Item> &items, bool bySize, bool reversed, const std::function<Download(const Item &)> &downloadOf)
{
    QList<int> order(items.size());
    std::iota(order.begin(), order.end(), 0);
    if (bySize) {
        const auto size = [&items, &downloadOf](int place) {
            return downloadOf(items.at(place)).shown();
        };
        std::ranges::stable_sort(order, [&size, reversed](int one, int other) {
            const qint64 first = size(one);
            const qint64 second = size(other);
            if (first == 0 || second == 0) {
                return first > second;
            }
            return reversed ? first < second : first > second;
        });
    } else if (reversed) {
        std::ranges::reverse(order);
    }
    return order;
}

// What a set is called when its packages share no source or group.
QString setTitle(const QStringList &names)
{
    if (names.size() < 4) {
        return QLocale().createSeparatedList(names);
    }
    return i18ncp("@item a set of packages; %2 and %3 are the first two",
                  "%2, %3 and %1 more",
                  "%2, %3 and %1 more",
                  names.size() - 2,
                  names.at(0),
                  names.at(1));
}

// What a build of an update is called beside the others: each version once,
// with the shortest name of a package that has it, those that differ between
// the builds first.
QString buildTitle(const QList<UpdateChoice::Update> &packages, const QSet<QString> &differing)
{
    QStringList versions;
    QStringList labels;
    for (const bool differs : {true, false}) {
        QList<UpdateChoice::Update> found;
        std::ranges::copy_if(packages, std::back_inserter(found), [&differing, differs](const UpdateChoice::Update &package) {
            return differing.contains(name(package)) == differs;
        });
        std::ranges::stable_sort(found, {}, [](const UpdateChoice::Update &package) {
            return name(package).size();
        });
        for (const UpdateChoice::Update &package : std::as_const(found)) {
            const QString version = package.entry.value(u"version").toString();
            const QString upstream = version.section(u'-', 0, -2);
            if (!versions.contains(upstream)) {
                versions << upstream;
                labels << name(package) + u' ' + version;
            }
        }
    }
    return setTitle(labels);
}
}

UpdateChoice::UpdateChoice(QObject *parent)
    : QAbstractListModel(parent)
    , m_open{false, true, true, true, true, false}
{
    connect(this, &UpdateChoice::selectionChanged, this, [this] {
        if (!m_rows.isEmpty()) {
            Q_EMIT dataChanged(index(0), index(rowCount() - 1), {DetailRole, CheckStateRole});
        }
    });
}

int UpdateChoice::rowCount(const QModelIndex &parent) const
{
    return parent.isValid() ? 0 : int(m_rows.size());
}

QVariant UpdateChoice::data(const QModelIndex &index, int role) const
{
    if (!checkIndex(index, CheckIndexOption::IndexIsValid | CheckIndexOption::ParentIsInvalid)) {
        return {};
    }
    const Row &row = m_rows.at(index.row());
    if (role == KindRole) {
        return QVariant::fromValue(row.kind);
    }
    if (role == ShadedRole) {
        int above = index.row();
        while (m_rows.at(above).kind != Kind::Category) {
            --above;
        }
        return (index.row() - above) % 2 == 1;
    }
    if (role == NestedRole) {
        return row.nested;
    }
    if (row.kind == Kind::Category) {
        const Selection choices = in(row.category);
        switch (role) {
        case Qt::DisplayRole:
        case TitleRole:
            return categoryTitle(row.category);
        case VersionRole:
            return QString();
        case DetailRole:
            return categoryDetail(row.category);
        case SizeRole:
            return categorySize(row.category);
        case CheckStateRole:
            return stateOf(choices);
        case SelectableRole:
            return isSelectable(row.category);
        case MembersRole:
            return packagesIn(choices);
        case OpenRole:
            return m_open.at(row.category);
        default:
            return {};
        }
    }
    if (row.kind == Kind::Builds) {
        switch (role) {
        case Qt::DisplayRole:
        case TitleRole:
            return updateTitle(row);
        case DetailRole:
            return i18nc("@info", "Only one of these builds can be selected.");
        case VersionRole:
        case SizeRole:
            return QString();
        case CheckStateRole:
            return Qt::Unchecked;
        case SelectableRole:
        case OpenRole:
            return false;
        case MembersRole:
            return 0;
        default:
            return {};
        }
    }
    const Choice &choice = m_choices.at(row.choice);
    if (row.kind == Kind::Provider) {
        switch (role) {
        case Qt::DisplayRole:
        case TitleRole:
            return providerIn(row).value(u"name");
        case DetailRole:
            return providerDetail(row);
        case VersionRole:
        case SizeRole:
            return QString();
        case CheckStateRole:
            return Qt::Unchecked;
        case SelectableRole:
        case OpenRole:
            return false;
        case MembersRole:
            return 0;
        default:
            return {};
        }
    }
    if (row.kind == Kind::Package) {
        const Update &package = choice.packages.at(row.package);
        switch (role) {
        case Qt::DisplayRole:
        case TitleRole:
            return name(package);
        case VersionRole:
            return package.version;
        case DetailRole:
            return QString();
        case SizeRole:
            return download({package}).text();
        case CheckStateRole:
            return stateOf({row.choice});
        case SelectableRole:
        case OpenRole:
            return false;
        case MembersRole:
            return 0;
        default:
            return {};
        }
    }
    switch (role) {
    case Qt::DisplayRole:
    case TitleRole:
        return choice.title;
    case VersionRole:
        return choice.version;
    case DetailRole:
        return choice.lines.join(u"<br/>");
    case SizeRole:
        return download(choice.packages).text();
    case CheckStateRole:
        return stateOf({row.choice});
    case SelectableRole:
        return choice.selectable;
    case AwaitsNewsRole:
        return choice.awaitsNews;
    case MembersRole:
        return choice.packages.size() > 1 ? int(choice.packages.size()) : 0;
    case OpenRole:
        return choice.open;
    default:
        return {};
    }
}

QHash<int, QByteArray> UpdateChoice::roleNames() const
{
    return {
        {KindRole, "kind"},
        {TitleRole, "title"},
        {VersionRole, "version"},
        {DetailRole, "detail"},
        {SizeRole, "size"},
        {CheckStateRole, "checkState"},
        {SelectableRole, "selectable"},
        {AwaitsNewsRole, "awaitsNews"},
        {MembersRole, "members"},
        {OpenRole, "open"},
        {ShadedRole, "shaded"},
        {NestedRole, "nested"},
    };
}

bool UpdateChoice::bySize() const
{
    return m_bySize;
}

void UpdateChoice::setBySize(bool bySize)
{
    reorder(m_bySize, bySize);
}

bool UpdateChoice::reversed() const
{
    return m_reversed;
}

void UpdateChoice::setReversed(bool reversed)
{
    reorder(m_reversed, reversed);
}

void UpdateChoice::reorder(bool &setting, bool value)
{
    if (setting == value) {
        return;
    }
    beginResetModel();
    setting = value;
    m_rows = allRows();
    endResetModel();
    Q_EMIT orderChanged();
}

Qt::CheckState UpdateChoice::checkState() const
{
    return m_selected.isEmpty() ? Qt::Unchecked : m_selected == everything() ? Qt::Checked : Qt::PartiallyChecked;
}

int UpdateChoice::selectedCount() const
{
    return packagesIn(m_selected);
}

int UpdateChoice::selectableCount() const
{
    return packagesIn(matching(&Choice::selectable));
}

bool UpdateChoice::recommended() const
{
    return m_selected == matching(&Choice::installs);
}

UpdateChoice::Selection UpdateChoice::validated() const
{
    return withoutStrays(supported(m_selected & matching(&Choice::installs)));
}

int UpdateChoice::validatedCount() const
{
    return packagesIn(validated());
}

bool UpdateChoice::everyValidated() const
{
    return validated() == matching(&Choice::installs);
}

QString UpdateChoice::consequences() const
{
    return m_consequences;
}

int UpdateChoice::coreSkipped() const
{
    return total(m_selected, &Choice::skipsCore);
}

int UpdateChoice::aurRisky() const
{
    return total(m_selected, &Choice::aurRisky);
}

int UpdateChoice::aurUnproven() const
{
    return total(m_selected, &Choice::aurUnproven);
}

int UpdateChoice::readyCount() const
{
    return packagesIn(in(Ready));
}

int UpdateChoice::pendingCount() const
{
    return packagesIn(in(Core)) + packagesIn(in(Aur)) + packagesIn(in(Removal));
}

int UpdateChoice::blockedCount() const
{
    return packagesIn(in(Blocked));
}

int UpdateChoice::questionCount() const
{
    return packagesIn(in(Question));
}

void UpdateChoice::setUpdates(const QList<Update> &updates, const QList<Combination> &combinations, const QJsonArray &sets)
{
    QHash<QString, Update> offered;
    for (const Update &update : updates) {
        offered.insert(name(update), update);
    }

    QList<Choice> choices;
    const auto add = [&choices](const QList<Update> &packages, const QString &title) {
        QStringList names;
        QStringList versions;
        for (const Update &package : packages) {
            names << name(package);
            versions << package.version;
        }
        versions.removeDuplicates();
        Choice choice;
        choice.title = title.isEmpty() ? setTitle(names) : title;
        choice.version = versions.size() == 1 ? versions.first() : QString();
        choice.packages = packages;
        choices << choice;
    };
    // What is shown in a choice of its own, or with an older build that
    // installs.
    QSet<QString> placed;
    for (const Combination &combination : combinations) {
        QList<Update> packages = combination.older;
        for (const QString &with : combination.with) {
            if (const auto found = offered.constFind(with); found != offered.cend()) {
                packages << *found;
            }
        }
        add(packages, {});
        if (std::ranges::all_of(packages, installs)) {
            for (const Update &package : std::as_const(packages)) {
                if (!package.older) {
                    placed << name(package);
                }
            }
        }
    }
    for (const QJsonValue &value : sets) {
        const QJsonObject set = value.toObject();
        QList<Update> packages;
        for (const QJsonValue &package : set.value(u"packages").toArray()) {
            if (const auto found = offered.constFind(package.toString()); found != offered.cend()) {
                packages << *found;
            }
        }
        const bool isPlaced = std::ranges::all_of(packages, [&placed](const Update &package) {
            return placed.contains(name(package));
        });
        if (!isPlaced) {
            // What of it installs without the rest is chosen without it.
            QList<Update> ready;
            std::ranges::copy_if(packages, std::back_inserter(ready), [&placed](const Update &package) {
                return installs(package) && !placed.contains(name(package));
            });
            QList<Update> rest = packages;
            if (ready.size() < packages.size()) {
                rest.removeIf([&placed](const Update &package) {
                    return installs(package) && !placed.contains(name(package));
                });
                if (!ready.isEmpty()) {
                    add(ready, {});
                }
            }
            // So is what of it can be picked when the rest cannot.
            QList<Update> pickable;
            std::ranges::copy_if(rest, std::back_inserter(pickable), mayBePicked);
            if (pickable.size() < rest.size()) {
                rest.removeIf(mayBePicked);
                const bool isShown = std::ranges::all_of(pickable, [&placed](const Update &package) {
                    return placed.contains(name(package));
                });
                if (!isShown) {
                    add(pickable, {});
                }
            }
            add(rest, set.value(u"name").toString());
            for (const Update &package : std::as_const(packages)) {
                placed << name(package);
            }
        }
    }
    for (const Update &update : std::as_const(offered)) {
        if (!placed.contains(name(update))) {
            add({update}, name(update));
        }
    }
    std::ranges::sort(choices, [](const Choice &one, const Choice &other) {
        return QString::localeAwareCompare(one.title, other.title) < 0;
    });

    // Which choices the build offered of each package is in, and why each that
    // waits does.
    QHash<QString, QSet<int>> places;
    QHash<QString, QJsonObject> why;
    QSet<QString> awaited;
    for (int place = 0; place < choices.size(); ++place) {
        for (const Update &package : choices.at(place).packages) {
            if (!package.older) {
                places[name(package)] << place;
                if (const QList<QJsonObject> found = reasons(package); !found.isEmpty()) {
                    why.insert(name(package), found.first());
                    for (const QString &other : Holds::waitsFor(found.first())) {
                        awaited << other;
                    }
                }
            }
        }
    }
    const auto has = [](const Choice &choice, const QString &wanted) {
        return std::ranges::any_of(choice.packages, [&wanted](const Update &package) {
            return name(package) == wanted;
        });
    };
    for (Choice &choice : choices) {
        // What installs together waits for the last of it.
        qint64 last = 0;
        for (const Update &package : std::as_const(choice.packages)) {
            for (const QJsonObject &reason : reasons(package)) {
                last = std::max(last, reason.value(u"qualifies").toInteger());
            }
        }
        const auto amongIts = [&has, &choice](const QJsonObject &reason) {
            return std::ranges::any_of(Holds::waitsFor(reason), [&has, &choice](const QString &other) {
                return has(choice, other);
            });
        };
        // One whose wait is over is not validated while another is held.
        const bool held = std::ranges::any_of(choice.packages, [&amongIts](const Update &package) {
            return std::ranges::any_of(reasons(package), [&amongIts](const QJsonObject &reason) {
                return reason.value(u"qualifies").toInteger() == 0 && !amongIts(reason);
            });
        });
        QList<QPair<Holds::Concern, QString>> lines;
        choice.installs = true;
        choice.selectable = true;
        choice.dependency = true;
        for (const Update &package : std::as_const(choice.packages)) {
            const bool installs = ::installs(package);
            choice.older = choice.older || package.older;
            choice.dependency = choice.dependency && package.entry.value(u"change").toString() == u"dependency";
            choice.installs = choice.installs && installs;
            choice.selectable = choice.selectable && mayBePicked(package);
            if (installs && !package.detail.isEmpty()) {
                lines << qMakePair(Holds::Concern::None, package.detail);
            }
            for (const QString &change : package.changes) {
                lines << qMakePair(Holds::Concern::None, change);
            }
            for (const QJsonValue &needed : package.entry.value(u"needs").toArray()) {
                const QSet<int> others = places.value(needed.toString());
                if (!others.isEmpty() && !has(choice, needed.toString()) && !choice.needs.contains(others)) {
                    choice.needs << others;
                }
            }
            bool skipsCore = false;
            bool skipsAur = false;
            bool risky = false;
            QList<QJsonObject> own = reasons(package);
            for (QJsonObject &reason : own) {
                const bool waits = Holds::until(reason).isValid();
                if (reason.value(u"qualifies").toInteger() > 0) {
                    reason[u"qualifies"] = last;
                }
                choice.awaitsNews = choice.awaitsNews || reason.value(u"kind").toString() == u"unread_news";
                // What waits only for another of the set is shown with it.
                const QStringList others = Holds::waitsFor(reason);
                const bool over = reason.value(u"qualifies").toInteger() > 0 && !Holds::until(reason).isValid();
                if (amongIts(reason) || (held && over)) {
                    continue;
                }
                const Holds::Concern concern = Holds::concern(reason, why);
                lines << qMakePair(concern, Holds::describe(name(package), reason, awaited.contains(name(package))));
                const QDateTime until = Holds::until(reason);
                if (until.isValid()) {
                    choice.until << until;
                }
                // Neither one that waits only for another, nor one whose wait is over.
                const bool skips = others.isEmpty() && (waits || !reason.contains(u"qualifies"));
                skipsCore = skipsCore || (skips && concern == Holds::Concern::Core);
                skipsAur = skipsAur || (skips && concern == Holds::Concern::Aur);
                risky = risky || (skips && Holds::isRiskFactor(reason));
            }
            choice.skipsCore += int(skipsCore);
            choice.aurRisky += int(skipsAur && risky);
            choice.aurUnproven += int(skipsAur && !risky);
        }
        // The most serious first, and each line once.
        std::ranges::stable_sort(lines, {}, &QPair<Holds::Concern, QString>::first);
        for (const auto &[concern, line] : std::as_const(lines)) {
            choice.lines << line;
        }
        choice.lines.removeDuplicates();
        // It can be picked, to try it again, though it skips no validation.
        const bool failed = std::ranges::all_of(choice.packages, [](const Update &package) {
            const QList<QJsonObject> why = reasons(package);
            return why.isEmpty() || Holds::isFailedBuild(why.first());
        });
        if (choice.installs) {
            choice.category = Ready;
        } else if (failed) {
            choice.category = Blocked;
        } else if (!choice.selectable) {
            const bool asks = std::ranges::any_of(choice.packages, [](const Update &package) {
                return !providers(package).isEmpty();
            });
            choice.category = asks ? Question : Blocked;
        } else {
            const Holds::Concern worst = lines.isEmpty() ? Holds::Concern::Core : lines.first().first;
            choice.category = worst == Holds::Concern::Aur ? Aur : worst == Holds::Concern::Removal ? Removal : Core;
        }
    }

    numberUpdates(choices);

    beginResetModel();
    const QHash<QString, bool> chosen = recommended() ? QHash<QString, bool>() : chosenBefore();
    m_choices = choices;
    m_selected = keeping(chosen);
    m_consequences.clear();
    m_rows = allRows();
    endResetModel();
    Q_EMIT rowsChanged();
    Q_EMIT selectionChanged();
}

// Gives the choices that share a package, themselves or through others, the
// same number, and names the builds in each that differ by their versions.
void UpdateChoice::numberUpdates(QList<Choice> &choices)
{
    QHash<QString, QList<int>> having;
    for (int place = 0; place < choices.size(); ++place) {
        for (const Update &package : std::as_const(choices[place].packages)) {
            having[name(package)] << place;
        }
    }
    int updates = 0;
    for (int first = 0; first < choices.size(); ++first) {
        QList<int> next{first};
        while (!next.isEmpty()) {
            const int place = next.takeLast();
            for (const Update &package : std::as_const(choices[place].packages)) {
                const QList<int> sharing = having.value(name(package));
                for (const int other : sharing) {
                    if (other != place && choices.at(other).update < 0) {
                        choices[other].update = updates;
                        next << other;
                    }
                }
            }
        }
        ++updates;
    }
    for (Choice &choice : choices) {
        if (choice.update >= 0 && choice.version.isEmpty()) {
            choice.title = buildTitle(choice.packages, differing(choices, choice.update));
        }
    }
}

// The packages that the builds of an update have in different versions.
QSet<QString> UpdateChoice::differing(const QList<Choice> &choices, int update)
{
    QHash<QString, QSet<QString>> versions;
    for (const Choice &choice : choices) {
        if (choice.update == update) {
            for (const Update &package : choice.packages) {
                versions[name(package)] << package.entry.value(u"version").toString();
            }
        }
    }
    QSet<QString> names;
    for (const auto &[package, found] : std::as_const(versions).asKeyValueRange()) {
        if (found.size() > 1) {
            names << package;
        }
    }
    return names;
}

// In the order their waits end.
QList<int> UpdateChoice::buildsIn(Category category, int choice) const
{
    const int update = m_choices.at(choice).update;
    if (update < 0) {
        return {choice};
    }
    const Selection found = matching([category, update](const Choice &other) {
        return other.category == category && other.update == update;
    });
    QList<int> builds(found.cbegin(), found.cend());
    std::ranges::sort(builds, [this](int one, int other) {
        const auto rank = [this](int place) {
            const Choice &build = m_choices.at(place);
            return std::tuple(waitOver(build), !build.older, place);
        };
        return rank(one) < rank(other);
    });
    return builds;
}

QString UpdateChoice::updateTitle(const Row &row) const
{
    const QSet<QString> found = differing(m_choices, m_choices.at(row.choice).update);
    QStringList names(found.cbegin(), found.cend());
    names.sort();
    return setTitle(names);
}

// When its last wait ends, or the first of all when it waits for none.
QDateTime UpdateChoice::waitOver(const Choice &choice)
{
    return choice.until.isEmpty() ? QDateTime() : *std::ranges::max_element(choice.until);
}

// Whether each package a person chose among was chosen, and each choice, by
// all that they were shown of it.
QHash<QString, bool> UpdateChoice::chosenBefore() const
{
    QHash<QString, bool> chosen;
    for (int choice = 0; choice < m_choices.size(); ++choice) {
        const bool selected = m_selected.contains(choice);
        for (const Update &package : m_choices.at(choice).packages) {
            bool &any = chosen[shown(package)];
            any = any || selected;
        }
        chosen.insert(shown(m_choices.at(choice).packages), selected);
    }
    return chosen;
}

// What is recommended, but for what is as it was when a person chose.
UpdateChoice::Selection UpdateChoice::keeping(const QHash<QString, bool> &chosen) const
{
    Selection selected = matching(&Choice::installs);
    if (chosen.isEmpty()) {
        return selected;
    }
    Selection kept;
    for (int choice = 0; choice < m_choices.size(); ++choice) {
        const QList<Update> &packages = m_choices.at(choice).packages;
        const bool same = std::ranges::all_of(packages, [&chosen](const Update &package) {
            return chosen.contains(shown(package));
        });
        if (!same) {
            continue;
        }
        const bool all = std::ranges::all_of(packages, [&chosen](const Update &package) {
            return chosen.value(shown(package));
        });
        if (chosen.value(shown(packages), all) && m_choices.at(choice).selectable) {
            kept << choice;
        } else {
            selected.remove(choice);
        }
    }
    kept = atOnce(kept);
    for (const int choice : atOnce(selected)) {
        if (!rivalsAny(choice, kept)) {
            kept << choice;
        }
    }
    return withoutStrays(supported(kept));
}

// selected without what is new here and nothing chosen needs.
UpdateChoice::Selection UpdateChoice::withoutStrays(const Selection &selected) const
{
    const Selection dependencies = matching(&Choice::dependency);
    return selected - (dependencies - withNeeds(selected - dependencies, selected));
}

void UpdateChoice::toggle(int row)
{
    if (row < 0 || row >= m_rows.size()) {
        return;
    }
    const Row &clicked = m_rows.at(row);
    if (clicked.kind == Kind::Category) {
        if (isSelectable(clicked.category)) {
            const Selection choices = in(clicked.category);
            cycle(choices, atOnce(choices));
        }
    } else if (clicked.kind == Kind::Choice && m_choices.at(clicked.choice).selectable) {
        const Selection choice{clicked.choice};
        if (m_selected.contains(clicked.choice)) {
            change({}, choice);
        } else {
            change(choice, {});
        }
    }
}

void UpdateChoice::toggleAll()
{
    cycle(matching(&Choice::selectable), everything());
}

void UpdateChoice::cycle(const Selection &scope, const Selection &all)
{
    const Selection chosen = scope & m_selected;
    const Selection recommended = scope & matching(&Choice::installs);
    if (chosen == all) {
        change({}, scope);
    } else if (chosen.isEmpty() && !recommended.isEmpty() && recommended != all) {
        change(recommended, {});
    } else {
        change(all, {});
    }
}

void UpdateChoice::change(const Selection &chosen, const Selection &cleared)
{
    const Selection before = m_selected;
    Selection wanted = chosen;
    for (const int choice : chosen) {
        if (!m_choices.at(choice).dependency) {
            continue;
        }
        // By itself nothing needs it, so it comes with what does.
        const Selection needing = withDependents({choice}) & matching([](const Choice &other) {
                                      return other.selectable && !other.dependency;
                                  });
        if (needing.isEmpty() || needing.intersects(before + chosen)) {
            continue;
        }
        wanted << *std::ranges::min_element(needing, [this](int one, int other) {
            return better(one, other);
        });
    }
    wanted = withNeeds(wanted, m_selected - cleared);
    Selection outdone;
    for (const int choice : std::as_const(m_selected)) {
        if (!wanted.contains(choice) && rivalsAny(choice, wanted)) {
            outdone << choice;
        }
    }
    m_selected -= cleared + outdone;
    m_selected = withoutStrays(supported(m_selected + wanted));

    const Selection added = m_selected - before - chosen;
    const Selection removed = before - m_selected - cleared - outdone - matching(&Choice::dependency);
    QStringList consequences;
    if (!added.isEmpty()) {
        consequences << i18ncp("@info %2 is one update or a list",
                               "Also selected, because it is needed: %2.",
                               "Also selected, because they are needed: %2.",
                               added.size(),
                               names(added));
    }
    if (!removed.isEmpty()) {
        consequences << i18ncp("@info %2 is one update or a list",
                               "Also cleared, because it needs what you cleared: %2.",
                               "Also cleared, because they need what you cleared: %2.",
                               removed.size(),
                               names(removed));
    }
    // One whose every build is still chosen, in another choice, is not lost.
    outdone.removeIf([this](int choice) {
        return std::ranges::all_of(m_choices.at(choice).packages, [this](const Update &package) {
            return std::ranges::any_of(m_selected, [this, &package](int other) {
                return std::ranges::any_of(m_choices.at(other).packages, [&package](const Update &chosen) {
                    return shown(chosen) == shown(package);
                });
            });
        });
    });
    if (!outdone.isEmpty()) {
        consequences << i18nc("@info %1 is one update or a list", "Also cleared, because you selected another build: %1.", names(outdone));
    }
    m_consequences = consequences.join(u'\n');
    Q_EMIT selectionChanged();
}

void UpdateChoice::toggleOpen(int row)
{
    if (row < 0 || row >= m_rows.size()) {
        return;
    }
    const Row clicked = m_rows.at(row);
    bool *open = clicked.kind == Kind::Category ? &m_open.at(clicked.category) : clicked.kind == Kind::Choice ? &m_choices[clicked.choice].open : nullptr;
    if (!open) {
        return;
    }
    const QList<Row> under = rowsUnder(clicked);
    if (under.isEmpty()) {
        return;
    }
    const int first = row + 1;
    if (*open) {
        beginRemoveRows({}, first, row + int(under.size()));
        m_rows.remove(first, under.size());
        *open = false;
        endRemoveRows();
    } else {
        beginInsertRows({}, first, row + int(under.size()));
        for (qsizetype next = 0; next < under.size(); ++next) {
            m_rows.insert(first + next, under.at(next));
        }
        *open = true;
        endInsertRows();
    }
    Q_EMIT dataChanged(index(row), index(row), {OpenRole});
    Q_EMIT dataChanged(index(row), index(rowCount() - 1), {ShadedRole});
    Q_EMIT rowsChanged();
}

QList<UpdateChoice::Row> UpdateChoice::allRows() const
{
    QList<Row> rows;
    for (int category = Ready; category < Categories; ++category) {
        const Row row{Kind::Category, Category(category)};
        if (!in(row.category).isEmpty()) {
            rows << row;
            if (m_open.at(category)) {
                rows << rowsUnder(row);
            }
        }
    }
    return rows;
}

QList<UpdateChoice::Row> UpdateChoice::rowsUnder(const Row &row) const
{
    QList<Row> under;
    if (row.kind == Kind::Category) {
        const QList<int> choices = inOrder<Choice>(m_choices, m_bySize, m_reversed, [](const Choice &choice) {
            return download(choice.packages);
        });
        QSet<int> listed;
        for (const int choice : choices) {
            const int update = m_choices.at(choice).update;
            if (m_choices.at(choice).category != row.category || listed.contains(update)) {
                continue;
            }
            if (update >= 0) {
                listed << update;
            }
            const QList<int> builds = buildsIn(row.category, choice);
            const bool nested = builds.size() > 1;
            if (nested) {
                under << Row{Kind::Builds, row.category, choice};
            }
            for (const int build : builds) {
                const Row next{Kind::Choice, row.category, build, -1, nested};
                under << next;
                if (m_choices.at(build).open) {
                    under << rowsUnder(next);
                }
                if (row.category == Question) {
                    under << providerRows(build);
                }
            }
        }
    } else if (row.kind == Kind::Choice && m_choices.at(row.choice).packages.size() > 1) {
        const QList<int> packages = inOrder<Update>(m_choices.at(row.choice).packages, m_bySize, m_reversed, [](const Update &package) {
            return download({package});
        });
        for (const int package : packages) {
            under << Row{Kind::Package, row.category, row.choice, package, row.nested};
        }
    }
    return under;
}

QList<UpdateChoice::Row> UpdateChoice::providerRows(int choice) const
{
    QList<Row> rows;
    const QList<Update> &packages = m_choices.at(choice).packages;
    for (int package = 0; package < packages.size(); ++package) {
        for (int provider = 0; provider < providers(packages.at(package)).size(); ++provider) {
            rows << Row{Kind::Provider, Question, choice, package, false, provider};
        }
    }
    return rows;
}

QString UpdateChoice::picked() const
{
    return described(m_selected);
}

QString UpdateChoice::pickedValidated() const
{
    return described(validated());
}

QString UpdateChoice::described(const Selection &choices) const
{
    QJsonArray picked;
    for (int choice = 0; choice < m_choices.size(); ++choice) {
        if (!choices.contains(choice)) {
            continue;
        }
        for (const Update &package : m_choices.at(choice).packages) {
            picked << pick(package);
        }
    }
    return QString::fromUtf8(QJsonDocument(picked).toJson(QJsonDocument::Compact));
}

QString UpdateChoice::pickedWith(int row) const
{
    const Row &chosen = m_rows.at(row);
    const QJsonObject provider = providerIn(chosen);
    const Update &update = m_choices.at(chosen.choice).packages.at(chosen.package);
    QJsonObject with = pick(update);
    with.insert(u"provider"_s, provider.value(u"name"));
    QJsonArray picked = picks(provider.value(u"needs").toArray());
    picked.prepend(with);
    return QString::fromUtf8(QJsonDocument(picked).toJson(QJsonDocument::Compact));
}

QJsonArray UpdateChoice::picks(const QJsonArray &names) const
{
    QJsonArray picked;
    QSet<QString> listed;
    for (const Choice &choice : m_choices) {
        for (const Update &package : choice.packages) {
            if (!package.older && names.contains(name(package)) && !listed.contains(name(package))) {
                listed << name(package);
                picked << pick(package);
            }
        }
    }
    return picked;
}

QJsonObject UpdateChoice::providerIn(const Row &row) const
{
    return providers(m_choices.at(row.choice).packages.at(row.package)).at(row.provider).toObject();
}

QString UpdateChoice::providerDetail(const Row &row) const
{
    const QJsonObject provider = providerIn(row);
    QStringList lines;
    if (const QString description = provider.value(u"description").toString(); !description.isEmpty()) {
        lines << description.toHtmlEscaped();
    }
    if (provider.value(u"usual").toBool()) {
        lines << i18nc("@info of several packages that would do", "This is the usual choice.");
    }
    QStringList others = provider.value(u"needs").toVariant().toStringList();
    for (const Update &package : m_choices.at(row.choice).packages) {
        others.removeAll(name(package));
    }
    if (!others.isEmpty()) {
        lines << i18nc("@info %1 is one update or a list", "Also installs %1.", Holds::shortList(others).toHtmlEscaped());
    }
    return lines.join(u"<br/>");
}

QString UpdateChoice::text() const
{
    QStringList lines;
    for (int category = Ready; category < Categories; ++category) {
        const Row heading{Kind::Category, Category(category)};
        if (in(heading.category).isEmpty()) {
            continue;
        }
        lines << i18nc("@item a category and what is in it, such as Ready to Install (3 of 4 selected)",
                       "%1 (%2)",
                       categoryTitle(heading.category),
                       categoryDetail(heading.category));
        const QList<Row> rows = rowsUnder(heading);
        for (const Row &row : rows) {
            if (row.kind == Kind::Provider) {
                lines << i18nc("@item a package, and what it is",
                               "      %1: %2",
                               providerIn(row).value(u"name").toString(),
                               QTextDocumentFragment::fromHtml(providerDetail(row)).toPlainText().replace(u'\n', u' '));
            }
            if (row.kind != Kind::Choice) {
                continue;
            }
            const Choice &choice = m_choices.at(row.choice);
            for (const Update &package : choice.packages) {
                const QString size = download({package}).text();
                lines << u"  %1  %2"_s.arg(name(package), package.version) + (size.isEmpty() ? QString() : u"  "_s + size);
            }
            for (const QString &line : choice.lines) {
                lines << u"      "_s + QTextDocumentFragment::fromHtml(line).toPlainText();
            }
        }
    }
    return lines.join(u'\n');
}

UpdateChoice::Selection UpdateChoice::matching(const std::function<bool(const Choice &)> &wanted) const
{
    Selection found;
    for (int choice = 0; choice < m_choices.size(); ++choice) {
        if (wanted(m_choices.at(choice))) {
            found << choice;
        }
    }
    return found;
}

UpdateChoice::Selection UpdateChoice::in(Category category) const
{
    return matching([category](const Choice &choice) {
        return choice.category == category;
    });
}

bool UpdateChoice::isSelectable(Category category)
{
    return category != Question && category != Blocked;
}

UpdateChoice::Selection UpdateChoice::atOnce(const Selection &choices) const
{
    QList<int> order(choices.cbegin(), choices.cend());
    std::ranges::sort(order, [this](int one, int other) {
        const Choice &first = m_choices.at(one);
        const Choice &second = m_choices.at(other);
        return first.older == second.older ? better(one, other) : second.older;
    });
    Selection all;
    for (const int choice : std::as_const(order)) {
        if (!rivalsAny(choice, all)) {
            all << choice;
        }
    }
    return all;
}

UpdateChoice::Selection UpdateChoice::everything() const
{
    return supported(atOnce(matching(&Choice::selectable)));
}

UpdateChoice::Selection UpdateChoice::withNeeds(const Selection &wanted, const Selection &chosen) const
{
    Selection found = wanted;
    QList<int> next(wanted.cbegin(), wanted.cend());
    while (!next.isEmpty()) {
        for (const Selection &needed : m_choices.at(next.takeLast()).needs) {
            if (needed.intersects(found)) {
                continue;
            }
            Selection fitting;
            for (const int choice : needed) {
                if (m_choices.at(choice).selectable && !rivalsAny(choice, found)) {
                    fitting << choice;
                }
            }
            if (fitting.intersects(chosen)) {
                fitting &= chosen;
            }
            if (!fitting.isEmpty()) {
                const int best = *std::ranges::min_element(fitting, [this](int one, int other) {
                    return better(one, other);
                });
                found << best;
                next << best;
            }
        }
    }
    return found;
}

UpdateChoice::Selection UpdateChoice::withDependents(const Selection &choices) const
{
    Selection found = choices;
    for (qsizetype before = -1; before != found.size();) {
        before = found.size();
        found += matching([&found](const Choice &choice) {
            return std::ranges::any_of(choice.needs, [&found](const Selection &needed) {
                return needed.intersects(found);
            });
        });
    }
    return found;
}

UpdateChoice::Selection UpdateChoice::supported(Selection choices) const
{
    for (qsizetype before = -1; before != choices.size();) {
        before = choices.size();
        const Selection rest = choices;
        choices.removeIf([this, &rest](int choice) {
            return !std::ranges::all_of(m_choices.at(choice).needs, [&rest](const Selection &needed) {
                return needed.intersects(rest);
            });
        });
    }
    return choices;
}

bool UpdateChoice::rivals(int one, int other) const
{
    return one != other && m_choices.at(one).update >= 0 && std::ranges::any_of(m_choices.at(one).packages, [this, other](const Update &package) {
               return std::ranges::any_of(m_choices.at(other).packages, [&package](const Update &rival) {
                   return name(rival) == name(package);
               });
           });
}

bool UpdateChoice::rivalsAny(int choice, const Selection &others) const
{
    return std::ranges::any_of(others, [this, choice](int other) {
        return rivals(choice, other);
    });
}

bool UpdateChoice::better(int one, int other) const
{
    const auto rank = [this](int place) {
        const Choice &choice = m_choices.at(place);
        return std::tuple(!choice.installs, choice.older, waitOver(choice), place);
    };
    return rank(one) < rank(other);
}

int UpdateChoice::packagesIn(const Selection &choices) const
{
    QSet<QString> packages;
    for (const int choice : choices) {
        for (const Update &package : m_choices.at(choice).packages) {
            packages << name(package);
        }
    }
    return int(packages.size());
}

int UpdateChoice::total(const Selection &choices, const std::function<int(const Choice &)> &count) const
{
    int total = 0;
    for (const int choice : choices) {
        total += count(m_choices.at(choice));
    }
    return total;
}

QString UpdateChoice::names(const Selection &choices) const
{
    QStringList names;
    for (int choice = 0; choice < m_choices.size(); ++choice) {
        if (choices.contains(choice)) {
            const Choice &named = m_choices.at(choice);
            // The other builds of the same update have its name.
            const bool oneVersion = named.update >= 0 && !named.version.isEmpty();
            names << (oneVersion ? named.title + u' ' + named.packages.first().entry.value(u"version").toString() : named.title);
        }
    }
    return Holds::shortList(names);
}

Qt::CheckState UpdateChoice::stateOf(const Selection &choices) const
{
    const Selection chosen = choices & m_selected;
    if (chosen.isEmpty()) {
        return Qt::Unchecked;
    }
    return chosen == choices ? Qt::Checked : Qt::PartiallyChecked;
}

QString UpdateChoice::categoryTitle(Category category) const
{
    switch (category) {
    case Ready:
        return i18nc("@title a category of updates", "Ready to Install");
    case Core:
        return i18nc("@title a category of updates", "Core Components Held for Safety Validation");
    case Aur:
        return i18nc("@title a category of updates", "AUR Updates Held for Malware Risk");
    case Removal:
        return i18nc("@title a category of updates", "Updates That Remove a Package");
    case Question:
        return i18nc("@title a category of updates", "Updates That Need Your Choice");
    default:
        return i18nc("@title a category of updates", "Blocked");
    }
}

QString UpdateChoice::categoryDetail(Category category) const
{
    const Selection choices = in(category);
    const int packages = packagesIn(choices);
    QString more;
    if (category == Blocked) {
        // One cause for all of them is said once, here.
        const bool ignored = std::ranges::all_of(choices, [this](int choice) {
            return std::ranges::all_of(m_choices.at(choice).packages, [](const Update &package) {
                return package.entry.value(u"reason").toObject().value(u"kind").toString() == u"ignored";
            });
        });
        more = ignored ? i18nc("@info why updates are blocked", "By your custom pacman 'IgnorePkg' setting") : QString();
    } else {
        // Where they differ, each choice says its own.
        QSet<QString> ends;
        for (const int choice : choices) {
            for (const QDateTime &end : m_choices.at(choice).until) {
                ends << QLocale().toString(end.addSecs(59), QLocale::ShortFormat);
            }
        }
        more = ends.size() == 1 ? i18nc("@info %1 is a date and time", "Until %1", *ends.cbegin()) : QString();
    }
    const QString count = !isSelectable(category) ? i18ncp("@info", "%1 update", "%1 updates", packages)
                                                  : i18nc("@info how many updates are chosen", "%1 of %2 selected", packagesIn(choices & m_selected), packages);
    return more.isEmpty() ? count : i18nc("@info two notes, side by side", "%1 · %2", count, more);
}

QString UpdateChoice::categorySize(Category category) const
{
    QList<Update> updates;
    const Selection choices = atOnce(in(category));
    for (const int choice : choices) {
        updates << m_choices.at(choice).packages;
    }
    return download(updates).text();
}

#include "moc_updatechoice.cpp"
