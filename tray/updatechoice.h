// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QAbstractListModel>
#include <QDateTime>
#include <QJsonArray>
#include <QJsonObject>
#include <QSet>
#include <qqmlintegration.h>

#include <array>
#include <functional>

// The plan's updates as a person chooses among them. The rows are the
// categories with anything in them, and under each that is open its choices:
// an update, or a set of them that install together, and under a set that is
// open its packages. What a choice needs is chosen with it, and what needs it
// is cleared with it. Under an update that needs one of several packages is
// each of those.
class UpdateChoice : public QAbstractListModel
{
    Q_OBJECT
    QML_ELEMENT
    QML_UNCREATABLE("Read from the plan")

    Q_PROPERTY(int count READ rowCount NOTIFY rowsChanged)
    // In each category, the largest download first rather than by name.
    Q_PROPERTY(bool bySize READ bySize WRITE setBySize NOTIFY orderChanged)
    Q_PROPERTY(bool reversed READ reversed WRITE setReversed NOTIFY orderChanged)
    Q_PROPERTY(Qt::CheckState checkState READ checkState NOTIFY selectionChanged)
    // Counted in packages.
    Q_PROPERTY(int selectedCount READ selectedCount NOTIFY selectionChanged)
    Q_PROPERTY(int selectableCount READ selectableCount NOTIFY selectionChanged)
    // Exactly what SaferUpdate would install by itself is chosen.
    Q_PROPERTY(bool recommended READ recommended NOTIFY selectionChanged)
    // Of what is chosen, in packages, what would install by itself, and
    // whether that is all that would.
    Q_PROPERTY(int validatedCount READ validatedCount NOTIFY selectionChanged)
    Q_PROPERTY(bool everyValidated READ everyValidated NOTIFY selectionChanged)
    // What the last click changed besides what was clicked, or empty.
    Q_PROPERTY(QString consequences READ consequences NOTIFY selectionChanged)
    // How many chosen would skip the wait of a core component, and how many
    // that of a package from the AUR, with a trait malware there has had and
    // with none known, in packages.
    Q_PROPERTY(int coreSkipped READ coreSkipped NOTIFY selectionChanged)
    Q_PROPERTY(int aurRisky READ aurRisky NOTIFY selectionChanged)
    Q_PROPERTY(int aurUnproven READ aurUnproven NOTIFY selectionChanged)

public:
    enum class Kind {
        Category,
        // Over the builds of one update, of which one can be chosen.
        Builds,
        Choice,
        Package,
        // One of several that provide what the update above needs.
        Provider,
    };
    Q_ENUM(Kind)

    enum Role {
        KindRole = Qt::UserRole + 1,
        TitleRole,
        // With the version it changes from, or empty for packages that differ.
        VersionRole,
        // Under the title, as rich text: how much of a category is chosen,
        // or a line for each reason a choice waits.
        DetailRole,
        // Empty when it is not known.
        SizeRole,
        CheckStateRole,
        SelectableRole,
        // Whether news that is not acknowledged holds any of it.
        AwaitsNewsRole,
        // How many packages are in it, when it opens to list them, or 0.
        MembersRole,
        OpenRole,
        // Every second row under a category.
        ShadedRole,
        // Whether it is one of the builds under a row of that kind.
        NestedRole,
        // Whether a person can install it only by itself, warned of what locks
        // it.
        LockedRole,
    };
    Q_ENUM(Role)

    // An entry of the plan's packages, foreign updates or older builds.
    struct Update {
        QJsonObject entry;
        // The version it shows, with what it changes from.
        QString version;
        // What it is, when it installs by itself.
        QString detail;
        // A build older than the one offered.
        bool older = false;
        // What it changes in how it is built.
        QStringList changes = {};
    };

    // Older builds that install only together, and the updates they install
    // only with, by name.
    struct Combination {
        QList<Update> older;
        QStringList with;
    };

    explicit UpdateChoice(QObject *parent = nullptr);

    int rowCount(const QModelIndex &parent = {}) const override;
    QVariant data(const QModelIndex &index, int role = Qt::DisplayRole) const override;
    QHash<int, QByteArray> roleNames() const override;

    bool bySize() const;
    void setBySize(bool bySize);
    bool reversed() const;
    void setReversed(bool reversed);
    Qt::CheckState checkState() const;
    int selectedCount() const;
    int selectableCount() const;
    bool recommended() const;
    int validatedCount() const;
    bool everyValidated() const;
    QString consequences() const;
    int coreSkipped() const;
    int aurRisky() const;
    int aurUnproven() const;

    // How many install by themselves, wait and may be chosen, and cannot be.
    int readyCount() const;
    int pendingCount() const;
    int blockedCount() const;
    // How many wait for a person to choose one of several packages.
    int questionCount() const;

    // sets is the plan's own list. What a person chose stays, for each update
    // that is as it was when they did.
    void setUpdates(const QList<Update> &updates, const QList<Combination> &combinations, const QJsonArray &sets);

    // Chooses or clears a row. A category, and everything, goes from all to
    // none to what is recommended.
    Q_INVOKABLE void toggle(int row);
    Q_INVOKABLE void toggleAll();
    Q_INVOKABLE void toggleOpen(int row);

    // As the service's Install takes it.
    Q_INVOKABLE QString picked() const;
    Q_INVOKABLE QString pickedValidated() const;
    // The update that the provider in a row is for, with that provider and
    // the other updates it installs with.
    Q_INVOKABLE QString pickedWith(int row) const;
    // What a person is told of the locked choice in a row before they install
    // it: its title, a line for each reason that it or what it needs waits as
    // reasons, whether it may keep the computer from starting as mayNotStart,
    // what installs with it as also, and all of it, as picked.
    Q_INVOKABLE QVariantMap unlocking(int row) const;
    // The updates named, as they are picked.
    QJsonArray picks(const QJsonArray &names) const;
    Q_INVOKABLE QString text() const;

Q_SIGNALS:
    void rowsChanged();
    void orderChanged();
    void selectionChanged();

private:
    enum Category {
        Ready,
        Core,
        Aur,
        Removal,
        Question,
        Blocked,
        Categories,
    };

    struct Choice {
        QString title;
        QString version;
        // Why it waits, a line for each reason, or what it is.
        QStringList lines;
        QList<Update> packages;
        Category category = Ready;
        // When its own waits end.
        QSet<QDateTime> until;
        // What it needs of the other choices, by their place: one of each.
        QList<QSet<int>> needs;
        bool installs = false;
        bool selectable = false;
        bool awaitsNews = false;
        bool locked = false;
        bool older = false;
        // The builds of the same update have the same number, and an update
        // of one build none.
        int update = -1;
        // New to the computer, so chosen only while something needs it.
        bool dependency = false;
        // How many of its packages would skip a wait.
        int skipsCore = 0;
        int aurRisky = 0;
        int aurUnproven = 0;
        bool open = false;
    };

    struct Row {
        Kind kind;
        Category category;
        int choice = -1;
        int package = -1;
        bool nested = false;
        int provider = -1;
    };

    using Selection = QSet<int>;

    Selection matching(const std::function<bool(const Choice &)> &wanted) const;
    Selection in(Category category) const;
    // Whether its updates can be selected.
    static bool isSelectable(Category category);
    // Of choices, all that can be chosen at once: one build of an update.
    Selection atOnce(const Selection &choices) const;
    Selection everything() const;
    // wanted and one of each choice it needs: of those that would do, one of
    // chosen if any is.
    Selection withNeeds(const Selection &wanted, const Selection &chosen) const;
    // choices and all that could need them.
    Selection withDependents(const Selection &choices) const;
    // Those of choices that have what they need among the rest.
    Selection supported(Selection choices) const;
    // Of what is chosen, what installs by itself and needs nothing that waits.
    Selection validated() const;
    // Whether both have a build of the same package, so only one installs.
    bool rivals(int one, int other) const;
    bool rivalsAny(int choice, const Selection &others) const;
    // Whether what installs by itself comes first, then the build offered,
    // then the soonest.
    bool better(int one, int other) const;
    // Counts each package once.
    int packagesIn(const Selection &choices) const;
    int total(const Selection &choices, const std::function<int(const Choice &)> &count) const;

    static void numberUpdates(QList<Choice> &choices);
    static QSet<QString> differing(const QList<Choice> &choices, int update);
    static QDateTime waitOver(const Choice &choice);
    QList<int> buildsIn(Category category, int choice) const;
    QString updateTitle(const Row &row) const;

    QHash<QString, bool> chosenBefore() const;
    Selection keeping(const QHash<QString, bool> &chosen) const;
    Selection withoutStrays(const Selection &selected) const;

    // Moves what is chosen of scope on: from all of it that can be chosen at
    // once to none, to what is recommended.
    void cycle(const Selection &scope, const Selection &all);
    void change(const Selection &chosen, const Selection &cleared);
    QString names(const Selection &choices) const;
    QString described(const Selection &choices) const;
    QJsonObject providerIn(const Row &row) const;
    QString providerDetail(const Row &row) const;

    void reorder(bool &setting, bool value);
    QList<Row> allRows() const;
    QList<Row> rowsUnder(const Row &row) const;
    QList<Row> providerRows(int choice) const;
    QString categorySize(Category category) const;
    QString categoryTitle(Category category) const;
    QString categoryDetail(Category category) const;
    Qt::CheckState stateOf(const Selection &choices) const;

    QList<Choice> m_choices;
    QList<Row> m_rows;
    Selection m_selected;
    QString m_consequences;
    bool m_bySize = false;
    bool m_reversed = false;
    std::array<bool, Categories> m_open;
};
