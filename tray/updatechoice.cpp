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
#include <QRegularExpression>
#include <QTextDocumentFragment>

#include <algorithm>
#include <numeric>

using namespace Qt::StringLiterals;

namespace
{
QString name(const UpdateChoice::Update &update)
{
    return update.entry.value(u"name").toString();
}

// Every reason an update waits, the first the plan's own.
QList<QJsonObject> reasons(const UpdateChoice::Update &update)
{
    if (update.archived || update.entry.value(u"status").toString() == u"install") {
        return {};
    }
    QList<QJsonObject> found{update.entry.value(u"reason").toObject()};
    for (const QJsonValue &also : update.entry.value(u"also").toArray()) {
        found << also.toObject();
    }
    return found;
}

// All that a person is shown of an update, to tell whether another plan has
// the same.
QString shown(const UpdateChoice::Update &update)
{
    QJsonArray why;
    for (const QJsonObject &reason : reasons(update)) {
        why << reason;
    }
    const QJsonArray all{name(update), update.entry.value(u"version"), update.archived, why};
    return QString::fromUtf8(QJsonDocument(all).toJson(QJsonDocument::Compact));
}

// The older builds, those that install only with one another together: whose
// newer builds are in one of the plan's sets, or that fit one another.
QList<QList<UpdateChoice::Update>> installedTogether(const QList<UpdateChoice::Update> &older, const QJsonArray &sets)
{
    QList<QList<UpdateChoice::Update>> groups;
    const auto tied = [&sets](const UpdateChoice::Update &one, const UpdateChoice::Update &other) {
        const auto fits = [](const UpdateChoice::Update &build, const QString &name) {
            const QJsonArray needs = build.entry.value(u"fits").toArray();
            return std::ranges::any_of(needs, [&name](const QJsonValue &need) {
                static const QRegularExpression version(u"[<>=]"_s);
                return need.toString().section(version, 0, 0) == name;
            });
        };
        return fits(one, name(other)) || fits(other, name(one)) || std::ranges::any_of(sets, [&one, &other](const QJsonValue &set) {
                   const QJsonArray packages = set.toObject().value(u"packages").toArray();
                   return packages.contains(name(one)) && packages.contains(name(other));
               });
    };
    for (const UpdateChoice::Update &build : older) {
        QList<UpdateChoice::Update> together{build};
        groups.removeIf([&together, &tied, &build](const QList<UpdateChoice::Update> &group) {
            const bool joins = std::ranges::any_of(group, [&tied, &build](const UpdateChoice::Update &other) {
                return tied(build, other);
            });
            if (joins) {
                together = group + together;
            }
            return joins;
        });
        groups << together;
    }
    return groups;
}

// What updates download, in bytes.
struct Download {
    // What is not downloaded yet.
    qint64 left = 0;
    // All of it, downloaded or not.
    qint64 size = 0;
    // Whether every update says how much it is.
    bool known = true;

    // What a person sees of it, or 0 when it is not known.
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

// A list that stays a line or two long, however many there are.
QString shortList(QStringList names)
{
    constexpr int most = 4;
    if (names.size() > most) {
        const int more = int(names.size()) - (most - 1);
        names.resize(most - 1);
        names << i18ncp("@item ends a list of names", "%1 more", "%1 more", more);
    }
    return QLocale().createSeparatedList(names);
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
}

UpdateChoice::UpdateChoice(QObject *parent)
    : QAbstractListModel(parent)
    , m_open{false, true, true, true, false}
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
            return row.category != Blocked;
        case MembersRole:
            return packagesIn(choices);
        case OpenRole:
            return m_open.at(row.category);
        default:
            return {};
        }
    }
    const Choice &choice = m_choices.at(row.choice);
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
        {MembersRole, "members"},
        {OpenRole, "open"},
        {ShadedRole, "shaded"},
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
    const Selection waiting = m_selected - matching(&Choice::installs);
    return withoutStrays(m_selected - withDependents(waiting));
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

void UpdateChoice::setUpdates(const QList<Update> &updates, const QJsonArray &sets)
{
    QHash<QString, Update> waiting;
    QList<Update> older;
    for (const Update &update : updates) {
        if (update.archived) {
            older << update;
        } else {
            waiting.insert(name(update), update);
        }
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
    for (const QList<Update> &together : installedTogether(older, sets)) {
        add(together, {});
    }
    for (const QJsonValue &value : sets) {
        const QJsonObject set = value.toObject();
        QList<Update> packages;
        for (const QJsonValue &package : set.value(u"packages").toArray()) {
            if (const auto found = waiting.constFind(package.toString()); found != waiting.cend()) {
                packages << *found;
                waiting.erase(found);
            }
        }
        if (!packages.isEmpty()) {
            add(packages, set.value(u"name").toString());
        }
    }
    for (const Update &update : waiting) {
        add({update}, name(update));
    }
    std::ranges::sort(choices, [](const Choice &one, const Choice &other) {
        return QString::localeAwareCompare(one.title, other.title) < 0;
    });

    // Which choice each package is in, and why each that waits does.
    QHash<QString, int> places;
    QHash<QString, QJsonObject> why;
    for (int place = 0; place < choices.size(); ++place) {
        for (const Update &package : choices.at(place).packages) {
            if (!package.archived) {
                places.insert(name(package), place);
                if (const QList<QJsonObject> found = reasons(package); !found.isEmpty()) {
                    why.insert(name(package), found.first());
                }
            }
        }
    }
    for (int place = 0; place < choices.size(); ++place) {
        Choice &choice = choices[place];
        QList<QPair<Holds::Concern, QString>> lines;
        choice.installs = true;
        choice.selectable = true;
        choice.dependency = true;
        for (const Update &package : std::as_const(choice.packages)) {
            const bool installs = package.archived || package.entry.value(u"status").toString() == u"install";
            choice.archived = choice.archived || package.archived;
            choice.dependency = choice.dependency && package.entry.value(u"change").toString() == u"dependency";
            choice.installs = choice.installs && installs;
            // A plan from before a person could choose says of none that waits that it may be.
            choice.selectable = choice.selectable && (installs || package.entry.value(u"may_be_picked").toBool());
            if (installs && !package.detail.isEmpty()) {
                lines << qMakePair(Holds::Concern::None, package.detail);
            }
            for (const QJsonValue &needed : package.entry.value(u"needs").toArray()) {
                if (const int other = places.value(needed.toString(), place); other != place) {
                    choice.needs << other;
                }
            }
            bool skipsCore = false;
            bool skipsAur = false;
            bool risky = false;
            const QList<QJsonObject> own = reasons(package);
            for (const QJsonObject &reason : own) {
                // What waits only for another of the set is shown with it.
                const QStringList others = Holds::waitsFor(reason);
                if (std::ranges::any_of(others, [&places, place](const QString &other) {
                        return places.value(other, -1) == place;
                    })) {
                    continue;
                }
                const Holds::Concern concern = Holds::concern(reason, why);
                lines << qMakePair(concern, Holds::describe(name(package), reason));
                const QDate until = Holds::until(reason);
                if (until.isValid()) {
                    choice.until << until;
                }
                // Neither one that waits only for another, nor one whose wait is over.
                const bool skips = others.isEmpty() && (until.isValid() || !reason.contains(u"qualifies"));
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
        if (choice.installs) {
            choice.category = Ready;
        } else if (!choice.selectable) {
            choice.category = Blocked;
        } else {
            const Holds::Concern worst = lines.isEmpty() ? Holds::Concern::Core : lines.first().first;
            choice.category = worst == Holds::Concern::Aur ? Aur : worst == Holds::Concern::Removal ? Removal : Core;
        }
    }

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

// Whether each package a person chose among was chosen, by all that they
// were shown of it.
QHash<QString, bool> UpdateChoice::chosenBefore() const
{
    QHash<QString, bool> chosen;
    for (int choice = 0; choice < m_choices.size(); ++choice) {
        for (const Update &package : m_choices.at(choice).packages) {
            chosen.insert(shown(package), m_selected.contains(choice));
        }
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
        if (all && m_choices.at(choice).selectable) {
            selected << choice;
        } else {
            selected.remove(choice);
        }
    }
    const Selection older = selected & matching(&Choice::archived);
    for (const int choice : older) {
        if (std::ranges::any_of(selected, [this, choice](int other) {
                return rivals(choice, other);
            })) {
            selected.remove(choice);
        }
    }
    selected -= withDependents(matching([](const Choice &) {
                                   return true;
                               })
                               - selected);
    return withoutStrays(selected);
}

// selected without what is new here and nothing chosen needs.
UpdateChoice::Selection UpdateChoice::withoutStrays(const Selection &selected) const
{
    const Selection dependencies = matching(&Choice::dependency);
    return selected - (dependencies - withNeeds(selected - dependencies));
}

void UpdateChoice::toggle(int row)
{
    if (row < 0 || row >= m_rows.size()) {
        return;
    }
    const Row &clicked = m_rows.at(row);
    if (clicked.kind == Kind::Category) {
        if (clicked.category != Blocked) {
            const Selection choices = in(clicked.category);
            cycle(choices, choices);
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
    } else if (chosen.isEmpty() && !recommended.isEmpty()) {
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
        const Selection best = needing & matching(&Choice::installs);
        wanted << *std::ranges::min_element(best.isEmpty() ? needing : best);
    }
    wanted = withNeeds(wanted);
    Selection outdone;
    for (const int choice : std::as_const(m_selected)) {
        if (!wanted.contains(choice) && std::ranges::any_of(wanted, [this, choice](int other) {
                return rivals(choice, other);
            })) {
            outdone << choice;
        }
    }
    m_selected -= withDependents(cleared + outdone);
    m_selected += wanted;
    m_selected = withoutStrays(m_selected);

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

// The rows under row as they are while it is open.
QList<UpdateChoice::Row> UpdateChoice::rowsUnder(const Row &row) const
{
    QList<Row> under;
    if (row.kind == Kind::Category) {
        const QList<int> choices = inOrder<Choice>(m_choices, m_bySize, m_reversed, [](const Choice &choice) {
            return download(choice.packages);
        });
        for (const int choice : choices) {
            if (m_choices.at(choice).category == row.category) {
                const Row next{Kind::Choice, row.category, choice};
                under << next;
                if (m_choices.at(choice).open) {
                    under << rowsUnder(next);
                }
            }
        }
    } else if (row.kind == Kind::Choice && m_choices.at(row.choice).packages.size() > 1) {
        const QList<int> packages = inOrder<Update>(m_choices.at(row.choice).packages, m_bySize, m_reversed, [](const Update &package) {
            return download({package});
        });
        for (const int package : packages) {
            under << Row{Kind::Package, row.category, row.choice, package};
        }
    }
    return under;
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
            QJsonArray why;
            for (const QJsonObject &reason : reasons(package)) {
                why << reason;
            }
            picked << QJsonObject{{u"name"_s, name(package)}, {u"version"_s, package.entry.value(u"version")}, {u"reasons"_s, why}};
        }
    }
    return QString::fromUtf8(QJsonDocument(picked).toJson(QJsonDocument::Compact));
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

UpdateChoice::Selection UpdateChoice::everything() const
{
    Selection all = matching(&Choice::selectable);
    const Selection older = all & matching(&Choice::archived);
    for (const int choice : older) {
        if (std::ranges::any_of(all, [this, choice](int other) {
                return rivals(choice, other);
            })) {
            all.remove(choice);
        }
    }
    return all;
}

UpdateChoice::Selection UpdateChoice::withNeeds(const Selection &choices) const
{
    Selection found = choices;
    QList<int> next(choices.cbegin(), choices.cend());
    while (!next.isEmpty()) {
        for (const int needed : m_choices.at(next.takeLast()).needs) {
            if (!found.contains(needed)) {
                found << needed;
                next << needed;
            }
        }
    }
    return found;
}

UpdateChoice::Selection UpdateChoice::withDependents(const Selection &choices) const
{
    return matching([this, &choices, place = 0](const Choice &) mutable {
        return withNeeds({place++}).intersects(choices);
    });
}

bool UpdateChoice::rivals(int one, int other) const
{
    if (m_choices.at(one).archived == m_choices.at(other).archived) {
        return false;
    }
    return std::ranges::any_of(m_choices.at(one).packages, [this, other](const Update &package) {
        return std::ranges::any_of(m_choices.at(other).packages, [&package](const Update &rival) {
            return name(rival) == name(package);
        });
    });
}

int UpdateChoice::packagesIn(const Selection &choices) const
{
    return total(choices, [](const Choice &choice) {
        return int(choice.packages.size());
    });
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
            // An older build has the name of the one it stands in for.
            names << (named.archived && !named.version.isEmpty() ? named.title + u' ' + named.version : named.title);
        }
    }
    return shortList(names);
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
        // Where the days differ, each choice says its own.
        QSet<QDate> days;
        for (const int choice : choices) {
            days += m_choices.at(choice).until;
        }
        more = days.size() == 1 ? i18nc("@info %1 is a date", "Until %1", QLocale().toString(*days.cbegin(), QLocale::ShortFormat)) : QString();
    }
    const QString count = category == Blocked ? i18ncp("@info", "%1 update", "%1 updates", packages)
                                              : i18nc("@info how many updates are chosen", "%1 of %2 selected", packagesIn(choices & m_selected), packages);
    return more.isEmpty() ? count : i18nc("@info two notes, side by side", "%1 · %2", count, more);
}

QString UpdateChoice::categorySize(Category category) const
{
    QList<Update> updates;
    const Selection choices = in(category);
    for (const int choice : choices) {
        updates << m_choices.at(choice).packages;
    }
    return download(updates).text();
}

#include "moc_updatechoice.cpp"
