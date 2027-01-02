// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "plan.h"
#include "testdata.h"
#include "updatechoice.h"

#include <KLocalizedString>

#include <QAbstractItemModelTester>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLocale>
#include <QSignalSpy>
#include <QTest>

using namespace Qt::StringLiterals;

class ChoiceTest : public QObject
{
    Q_OBJECT

private:
    // The same with change made to each of its packages, archived builds
    // and foreign updates.
    void load(const QString &file, const std::function<void(QJsonObject &)> &change)
    {
        QJsonObject changed = QJsonDocument::fromJson(testData(file).toUtf8()).object();
        for (const QString &list : {u"packages"_s, u"archived"_s, u"foreign"_s}) {
            QJsonArray entries = changed[list].toArray();
            for (QJsonValueRef value : entries) {
                QJsonObject entry = value.toObject();
                change(entry);
                value = entry;
            }
            changed[list] = entries;
        }
        load(changed);
    }

    void load(const QJsonObject &plan)
    {
        m_plan->load(QString::fromUtf8(QJsonDocument(plan).toJson()));
        QVERIFY(m_plan->valid());
    }

    void load(const QString &file)
    {
        m_plan->load(testData(file));
        QVERIFY(m_plan->valid());
    }

    int row(const QString &title) const
    {
        for (int row = 0; row < m_updates->rowCount(); ++row) {
            if (m_updates->index(row).data(UpdateChoice::TitleRole).toString() == title) {
                return row;
            }
        }
        return -1;
    }

    QVariant value(const QString &title, UpdateChoice::Role role) const
    {
        return m_updates->index(row(title)).data(role);
    }

    Qt::CheckState state(const QString &title) const
    {
        return value(title, UpdateChoice::CheckStateRole).value<Qt::CheckState>();
    }

    static QStringList named(const QString &picked)
    {
        QStringList names;
        const QJsonArray updates = QJsonDocument::fromJson(picked.toUtf8()).array();
        for (const QJsonValue &update : updates) {
            names << update[u"name"].toString() + u' ' + update[u"version"].toString();
        }
        names.sort();
        return names;
    }

    QStringList picked() const
    {
        return named(m_updates->picked());
    }

    QStringList validated() const
    {
        return named(m_updates->pickedValidated());
    }

    Plan *m_plan = nullptr;
    UpdateChoice *m_updates = nullptr;

    const QString m_core = u"Core Components Held for Safety Validation"_s;
    const QString m_aur = u"AUR Updates Held for Malware Risk"_s;

private Q_SLOTS:
    void initTestCase()
    {
        KLocalizedString::setApplicationDomain("saferupdate-tray");
        QLocale::setDefault(QLocale(QLocale::English, QLocale::UnitedStates));
    }

    void init()
    {
        m_plan = new Plan(this);
        m_updates = m_plan->updates();
        new QAbstractItemModelTester(m_updates, QAbstractItemModelTester::FailureReportingMode::QtTest, m_plan);
    }

    void cleanup()
    {
        delete m_plan;
    }

    void anUpdateThatRemovesAPackageSaysWhatEitherChoiceMeans()
    {
        QJsonObject plan = QJsonDocument::fromJson(testData(u"removals.plan.json"_s).toUtf8()).object();
        QJsonArray packages = plan[u"packages"].toArray();
        QJsonObject player = packages[1].toObject();
        const QJsonObject optional{{u"kind"_s, u"optional"_s}, {u"package"_s, u"firefox"_s}};
        player[u"reason"_s] = QJsonObject{
            {u"kind"_s, u"in_the_way"_s},
            {u"removes"_s,
             QJsonArray{QJsonObject{{u"name"_s, u"example-codec"_s}, {u"kept_for"_s, optional}},
                        QJsonObject{{u"name"_s, u"example-skin"_s}, {u"kept_for"_s, QJsonObject{{u"kind"_s, u"itself"_s}}}}}},
        };
        packages[1] = player;
        plan[u"packages"_s] = packages;
        load(plan);
        const QString what =
            u"example-player can't be updated until example-codec and example-skin are removed. They look unused, but that can't be confirmed, and "
            u"something you use could stop working. They may be used by firefox. If you leave it, everything else still updates and only example-player "_s;
        QCOMPARE(value(u"example-player"_s, UpdateChoice::DetailRole).toString(), what + u"waits."_s);

        QJsonObject addon = player;
        addon[u"name"_s] = u"example-player-addon"_s;
        addon[u"reason"_s] = QJsonObject{
            {u"kind"_s, u"depends_on_held"_s},
            {u"waits_for"_s, u"example-player"_s},
            {u"dependency"_s, u"example-player"_s},
        };
        packages << addon;
        plan[u"packages"_s] = packages;
        load(plan);
        QCOMPARE(value(u"example-player"_s, UpdateChoice::DetailRole).toString(), what + u"and what needs it wait."_s);
    }

    void whatInstallsByItselfIsChosenFirst()
    {
        load(u"held.plan.json"_s);

        QVERIFY(m_updates->recommended());
        QCOMPARE(m_updates->selectedCount(), 6);
        QCOMPARE(m_updates->selectableCount(), 14);
        QCOMPARE(m_updates->checkState(), Qt::PartiallyChecked);
        QCOMPARE(state(u"Ready to Install"_s), Qt::Checked);
        QCOMPARE(state(m_core), Qt::Unchecked);
        QCOMPARE(m_updates->coreSkipped(), 0);
        QCOMPARE(m_updates->aurRisky() + m_updates->aurUnproven(), 0);
        QCOMPARE(m_updates->consequences(), QString());
        QCOMPARE(picked(),
                 QStringList({u"example-tool 1.4-1"_s,
                              u"example-viewer 3.2-1"_s,
                              u"firefox 146.0.1-1"_s,
                              u"linux-cachyos 7.3.8-1"_s,
                              u"logout-screen-plus 0.8.0-1"_s,
                              u"mesa 1:26.0.2-1"_s}));
    }

    void eachUpdateIsInOneCategory()
    {
        load(u"held.plan.json"_s);

        QCOMPARE(value(m_core, UpdateChoice::DetailRole).toString(), u"0 of 6 selected"_s);
        QVERIFY(value(m_aur, UpdateChoice::DetailRole).toString().startsWith(u"0 of 3 selected · Until "));
        QCOMPARE(value(u"Blocked"_s, UpdateChoice::DetailRole).toString(), u"4 updates"_s);
        QCOMPARE(m_updates->readyCount(), 6);
        QCOMPARE(m_updates->pendingCount(), 9);
        QCOMPARE(m_updates->blockedCount(), 4);
        // Both a new hand and a library that waits: the first is the worse.
        QVERIFY(row(u"example-app-bin"_s) > row(m_aur));
        const QString why = value(u"example-app-bin"_s, UpdateChoice::DetailRole).toString();
        QVERIFY2(why.startsWith(u"Its maintainers changed recently, "), qPrintable(why));
        QVERIFY2(why.endsWith(u"<br/>Held as dependent on qt6-base."), qPrintable(why));
        const QString changes = value(u"example-helper"_s, UpdateChoice::DetailRole).toString();
        QVERIFY2(changes.endsWith(u"<br/>This update changes where it downloads from.<br/>This update changes its build script."), qPrintable(changes));
    }

    void whatIsNeededIsChosenAndWhatNeedsItCleared()
    {
        load(u"held.plan.json"_s);

        m_updates->toggle(row(u"example-app-bin"_s));
        QCOMPARE(state(u"example-app-bin"_s), Qt::Checked);
        QCOMPARE(state(u"qt6"_s), Qt::Checked);
        QCOMPARE(state(u"kwin"_s), Qt::Unchecked);
        QCOMPARE(m_updates->selectedCount(), 10);
        QCOMPARE(m_updates->consequences(), u"Also selected, because it is needed: qt6."_s);
        QCOMPARE(m_updates->coreSkipped(), 1);
        QCOMPARE(m_updates->aurRisky(), 1);

        m_updates->toggle(row(u"kwin"_s));
        QCOMPARE(m_updates->consequences(), QString());
        m_updates->toggle(row(u"qt6"_s));
        QCOMPARE(state(u"example-app-bin"_s), Qt::Unchecked);
        QCOMPARE(state(u"kwin"_s), Qt::Unchecked);
        QCOMPARE(m_updates->consequences(), u"Also cleared, because they need what you cleared: example-app-bin and kwin."_s);
        QVERIFY(m_updates->recommended());
    }

    // It waits only with what it is built on, and its installed build stays
    // if it does not fit: that skips no wait.
    void onlySkippingAWaitOfItsOwnIsARisk()
    {
        load(u"held.plan.json"_s, [](QJsonObject &entry) {
            if (entry[u"name"] == u"kwin"_s) {
                entry[u"needs"] = QJsonArray();
            }
        });

        m_updates->toggle(row(u"kwin"_s));

        QCOMPARE(state(u"kwin"_s), Qt::Checked);
        QCOMPARE(m_updates->coreSkipped(), 0);
    }

    void onlyOneBuildOfAPackageIsChosen()
    {
        load(u"held.plan.json"_s);
        m_updates->toggleOpen(row(u"Ready to Install"_s));
        const int older = row(u"linux-cachyos"_s);
        const int newer = row(m_core) + 2;
        QCOMPARE(m_updates->index(newer).data(UpdateChoice::MembersRole).toInt(), 2);

        m_updates->toggle(newer);
        QCOMPARE(m_updates->index(older).data(UpdateChoice::CheckStateRole).value<Qt::CheckState>(), Qt::Unchecked);
        QCOMPARE(m_updates->consequences(), u"Also cleared, because you selected another build: linux-cachyos 7.3.8-1."_s);
        QVERIFY(picked().contains(u"linux-cachyos 7.3.9-1"_s));
        QVERIFY(!picked().contains(u"linux-cachyos 7.3.8-1"_s));

        m_updates->toggle(older);
        QVERIFY(m_updates->recommended());
        QCOMPARE(m_updates->consequences(), u"Also cleared, because you selected another build: linux-cachyos 7.3.9-1."_s);
    }

    void aNewPackageComesAndGoesWithWhatNeedsIt()
    {
        load(u"held.plan.json"_s);

        m_updates->toggle(row(u"example-codec"_s));
        QCOMPARE(state(u"example-helper"_s), Qt::Checked);
        QCOMPARE(m_updates->consequences(), u"Also selected, because it is needed: example-helper."_s);

        m_updates->toggle(row(u"example-helper"_s));
        QCOMPARE(state(u"example-codec"_s), Qt::Unchecked);
        QCOMPARE(m_updates->consequences(), QString());

        load(u"ready.plan.json"_s);
        m_updates->toggleOpen(row(u"Ready to Install"_s));
        m_updates->toggle(row(u"python-zstandard"_s));
        QCOMPARE(m_updates->consequences(), u"Also cleared, because it needs what you cleared: firefox."_s);
    }

    // The kernel's older build is among what installs by itself, and the
    // newer one cannot be chosen with it.
    void noMoreIsSelectedThanThereIs()
    {
        load(u"held.plan.json"_s, [](QJsonObject &entry) {
            // As a reported kernel is: only its older build installs.
            if (entry[u"name"].toString().startsWith(u"linux-cachyos") && entry[u"status"] == u"hold"_s) {
                entry[u"may_be_picked"] = false;
            }
        });
        QVERIFY(m_updates->selectedCount() <= m_updates->selectableCount());
        m_updates->toggleAll();
        QCOMPARE(m_updates->selectedCount(), m_updates->selectableCount());
        load(u"held.plan.json"_s);
        m_updates->toggleAll();
        QCOMPARE(m_updates->selectedCount(), m_updates->selectableCount());
    }

    void olderBuildsAreChosenTogetherOnlyWhenTheyMustBe()
    {
        QJsonObject older = QJsonDocument::fromJson(testData(u"held.plan.json"_s).toUtf8()).object();
        const auto build = [](const QString &name, const QJsonArray &with = {}) {
            return QJsonObject{{u"name"_s, name}, {u"version"_s, u"1-1"_s}, {u"with"_s, with}};
        };
        older[u"archived"] = QJsonArray{
            build(u"glibc"_s),
            build(u"kernel-module"_s, {u"driver"_s}),
            build(u"driver"_s, {u"kernel-module"_s}),
        };
        load(older);
        m_updates->toggleOpen(row(u"Ready to Install"_s));

        const auto members = [this](const QString &title) {
            return value(title, UpdateChoice::MembersRole).toInt();
        };
        QVERIFY(row(u"glibc"_s) > 0);
        QCOMPARE(members(u"glibc"_s), 0);
        QCOMPARE(members(u"kernel-module and driver"_s), 2);
    }

    // The driver installs with either kernel, and with neither it does not.
    void anUpdateIsChosenWithTheOlderBuildItNeeds()
    {
        load(u"kernels.plan.json"_s);
        const QString ready = u"linux-cachyos 7.3.8-1 and nvidia-utils 625.10.02-1"_s;
        const QStringList driver{u"lib32-nvidia-utils 625.10.02-1"_s, u"nvidia-utils 625.10.02-1"_s};
        const auto kernel = [&driver](const QString &version) {
            QStringList all = driver;
            for (const QString &name : {u"linux-cachyos"_s, u"linux-cachyos-headers"_s, u"linux-cachyos-nvidia-open"_s}) {
                all << name + u' ' + version;
            }
            all.sort();
            return all;
        };
        const QStringList renderer{u"example-renderer 4.1-1"_s};
        m_updates->toggleOpen(row(u"Ready to Install"_s));
        QCOMPARE(picked(), renderer + kernel(u"7.3.8-1"_s));
        QCOMPARE(validated(), picked());

        m_updates->toggle(row(ready));
        QCOMPARE(picked(), QStringList());
        QCOMPARE(m_updates->consequences(), u"Also cleared, because it needs what you cleared: example-renderer."_s);

        m_updates->toggle(row(u"example-renderer"_s));
        QCOMPARE(picked(), renderer + kernel(u"7.3.8-1"_s));

        m_updates->toggle(row(u"linux-cachyos 7.3.9-1 and nvidia-utils 625.10.02-1"_s));
        QCOMPARE(picked(), renderer + kernel(u"7.3.9-1"_s));
        QCOMPARE(validated(), QStringList());
        QCOMPARE(m_updates->coreSkipped(), 1);
        QCOMPARE(m_updates->consequences(), u"Also cleared, because you selected another build: "_s + ready + u'.');

        m_updates->toggle(row(u"linux-cachyos 7.3.11-1 and nvidia-utils 625.10.02-1"_s));
        QCOMPARE(picked(), renderer + kernel(u"7.3.11-1"_s));
    }

    void theBuildsOfAnUpdateAreListedTogether()
    {
        load(u"kernels.plan.json"_s);
        const int heading = row(u"linux-cachyos, linux-cachyos-headers, and linux-cachyos-nvidia-open"_s);
        QVERIFY(heading > row(m_core));
        const auto at = [this](int row, UpdateChoice::Role role) {
            return m_updates->index(row).data(role);
        };
        QCOMPARE(at(heading, UpdateChoice::KindRole).value<UpdateChoice::Kind>(), UpdateChoice::Kind::Builds);
        QCOMPARE(at(heading, UpdateChoice::DetailRole).toString(), u"Only one of these builds can be selected."_s);
        for (const bool bySize : {false, true}) {
            m_updates->setBySize(bySize);
            const int first = row(u"linux-cachyos, linux-cachyos-headers, and linux-cachyos-nvidia-open"_s) + 1;
            QStringList titles;
            for (int row = first; row < m_updates->rowCount() && at(row, UpdateChoice::NestedRole).toBool(); ++row) {
                titles << at(row, UpdateChoice::TitleRole).toString();
            }
            QCOMPARE(titles,
                     QStringList({u"linux-cachyos 7.3.9-1 and nvidia-utils 625.10.02-1"_s,
                                  u"linux-cachyos 7.3.10-2 and nvidia-utils 625.10.02-1"_s,
                                  u"linux-cachyos 7.3.11-1 and nvidia-utils 625.10.02-1"_s}));
        }
        QCOMPARE(m_updates->pendingCount(), 7);
        QCOMPARE(m_updates->selectableCount(), 8);

        m_updates->setBySize(false);
        m_updates->toggle(heading);
        QVERIFY(m_updates->recommended());
        m_updates->toggle(row(m_core));
        QCOMPARE(m_updates->selectedCount(), 8);
        QVERIFY(picked().contains(u"linux-cachyos 7.3.11-1"_s));
    }

    // As it installs by itself: the rest is blocked, and an app needs it.
    void theReadyPartOfASetIsChosenWithoutTheRest()
    {
        load(u"held.plan.json"_s, [](QJsonObject &entry) {
            const QString name = entry[u"name"].toString();
            if (name == u"qt6-base") {
                entry[u"status"] = u"install"_s;
                entry[u"needs"] = QJsonArray();
                entry.remove(u"reason"_s);
            } else if (name.startsWith(u"qt6-")) {
                entry[u"may_be_picked"] = false;
            } else if (name == u"mesa") {
                entry[u"needs"] = QJsonArray{u"qt6-base"_s};
            }
        });

        QVERIFY(m_updates->recommended());
        QVERIFY(picked().contains(u"qt6-base 6.13.0-1"_s));
        QCOMPARE(validated(), picked());
        m_updates->toggleOpen(row(u"Blocked"_s));
        QCOMPARE(value(u"qt6"_s, UpdateChoice::MembersRole).toInt(), 2);
        QVERIFY(!value(u"qt6"_s, UpdateChoice::SelectableRole).toBool());
        m_updates->toggleOpen(row(u"Ready to Install"_s));
        m_updates->toggle(row(u"qt6-base"_s));
        QCOMPARE(m_updates->consequences(), u"Also cleared, because it needs what you cleared: mesa."_s);
    }

    void whatCanBePickedOfASetIsChosenWithoutTheRest()
    {
        load(u"held.plan.json"_s, [](QJsonObject &entry) {
            if (entry[u"name"].toString() == u"qt6-wayland") {
                entry[u"may_be_picked"] = false;
            } else if (entry[u"name"].toString().startsWith(u"qt6-")) {
                entry[u"needs"] = QJsonArray();
            }
        });

        m_updates->toggleOpen(row(u"Blocked"_s));
        QVERIFY(!value(u"qt6"_s, UpdateChoice::SelectableRole).toBool());
        m_updates->toggleAll();

        QVERIFY(picked().contains(u"qt6-base 6.13.0-1"_s));
        QVERIFY(!picked().contains(u"qt6-wayland 6.13.0-1"_s));
    }

    // One build of an update leaves and the rest are as they were.
    void theBuildAPersonChoseStaysChosen()
    {
        load(u"kernels.plan.json"_s);
        m_updates->toggle(row(u"linux-cachyos 7.3.10-2 and nvidia-utils 625.10.02-1"_s));
        const QStringList chosen = picked();
        QJsonObject plan = QJsonDocument::fromJson(testData(u"kernels.plan.json"_s).toUtf8()).object();
        plan[u"upcoming"] = QJsonArray{plan[u"upcoming"].toArray().last()};

        load(plan);

        QCOMPARE(picked(), chosen);
    }

    void aReportedProblemSaysWhichAndCanBeSkipped()
    {
        load(u"kernels.plan.json"_s);

        QCOMPARE(
            value(u"example-codec"_s, UpdateChoice::DetailRole).toString(),
            u"Held due to a reported problem: <a href=\"https://gitlab.archlinux.org/archlinux/packaging/packages/example-codec/-/issues/12\">2.1-1: no sound "
            "after the update</a>."_s);
        const QString later = value(u"example-library"_s, UpdateChoice::DetailRole).toString();
        QVERIFY2(later.startsWith(u"Held until ") && later.contains(u" due to problems reported in the version before it: <a href="), qPrintable(later));
        m_updates->toggle(row(u"example-codec"_s));
        QVERIFY(picked().contains(u"example-codec 2.1-1"_s));
        QCOMPARE(m_updates->coreSkipped(), 1);
    }

    // With nothing else chosen it brings what needs it, whatever is between:
    // one that installs by itself before one that waits.
    void aNewPackageBringsWhatNeedsItThroughAnother()
    {
        QJsonObject chain = QJsonDocument::fromJson(testData(u"ready.plan.json"_s).toUtf8()).object();
        const auto update = [](const QString &name, const QString &change, const QString &needs, bool waits = false) {
            QJsonObject update{{u"name"_s, name},
                               {u"version"_s, u"2-1"_s},
                               {u"change"_s, change},
                               {u"from"_s, u"1-1"_s},
                               {u"status"_s, waits ? u"hold"_s : u"install"_s},
                               {u"needs"_s, needs.isEmpty() ? QJsonArray() : QJsonArray{needs}},
                               {u"may_be_picked"_s, true}};
            if (waits) {
                update[u"reason"] = QJsonObject{{u"kind"_s, u"not_picked"_s}};
            }
            return update;
        };
        chain[u"packages"] = QJsonArray{update(u"a-waiting"_s, u"upgrade"_s, u"new"_s, true),
                                        update(u"app"_s, u"upgrade"_s, u"new"_s),
                                        update(u"new"_s, u"dependency"_s, u"newer"_s),
                                        update(u"newer"_s, u"dependency"_s, {})};
        load(chain);
        m_updates->toggle(row(u"Ready to Install"_s));
        QCOMPARE(picked(), QStringList());
        m_updates->toggleOpen(row(u"Ready to Install"_s));

        m_updates->toggle(row(u"newer"_s));

        QCOMPARE(picked(), QStringList({u"app 2-1"_s, u"new 2-1"_s, u"newer 2-1"_s}));
    }

    // Each package counts, and only while its wait lasts.
    void eachPackageThatSkipsAWaitCounts()
    {
        const auto on = [this](const QDate &day) {
            QJsonObject probation = QJsonDocument::fromJson(testData(u"held.plan.json"_s).toUtf8()).object();
            QJsonArray foreign;
            for (const QString &name : {u"tool"_s, u"tool-data"_s}) {
                const QJsonObject reason{{u"kind"_s, u"on_probation"_s}, {u"changed_hands"_s, false}, {u"qualifies"_s, day.startOfDay().toSecsSinceEpoch()}};
                foreign << QJsonObject{{u"name"_s, name},
                                       {u"version"_s, u"2-1"_s},
                                       {u"from"_s, u"1-1"_s},
                                       {u"change"_s, u"upgrade"_s},
                                       {u"origin"_s, u"aur"_s},
                                       {u"status"_s, u"hold"_s},
                                       {u"reason"_s, reason},
                                       {u"may_be_picked"_s, true}};
            }
            probation[u"foreign"] = foreign;
            probation[u"sets"] = QJsonArray{QJsonObject{{u"name"_s, u"tool"_s}, {u"packages"_s, QJsonArray{u"tool"_s, u"tool-data"_s}}}};
            return probation;
        };
        load(on(QDate::currentDate().addDays(3)));
        m_updates->toggle(row(u"tool"_s));
        QCOMPARE(m_updates->aurUnproven(), 2);

        load(on(QDate::currentDate()));
        m_updates->toggle(row(u"tool"_s));
        QCOMPARE(state(u"tool"_s), Qt::Checked);
        QCOMPARE(m_updates->aurRisky() + m_updates->aurUnproven(), 0);
    }

    void aTraitOfMalwareIsToldFromAWaitAlone()
    {
        const auto waitingFor = [this](const QString &kind) {
            load(u"held.plan.json"_s, [&kind](QJsonObject &entry) {
                if (entry[u"name"] == u"example-codec"_s) {
                    entry[u"reason"] = QJsonObject{{u"kind"_s, kind},
                                                   {u"changed_hands"_s, false},
                                                   {u"qualifies"_s, QDate::currentDate().addDays(3).startOfDay().toSecsSinceEpoch()}};
                    entry[u"change"] = u"upgrade"_s;
                    entry[u"from"] = u"0.2-1"_s;
                }
            });
            m_updates->toggle(row(u"example-codec"_s));
        };
        for (const QString &kind : {u"flagged"_s, u"maintainer_changed"_s, u"co_maintainers_added"_s, u"orphaned"_s}) {
            waitingFor(kind);
            QVERIFY2(m_updates->aurRisky() == 1 && m_updates->aurUnproven() == 0, qPrintable(kind));
        }
        for (const QString &kind : {u"new_from_aur"_s, u"record_lost"_s, u"on_probation"_s}) {
            waitingFor(kind);
            QVERIFY2(m_updates->aurRisky() == 0 && m_updates->aurUnproven() == 1, qPrintable(kind));
        }
    }

    void onlyWhatIsChosenCanBeInstalledAsValidated()
    {
        load(u"held.plan.json"_s);
        QVERIFY(m_updates->everyValidated());
        QCOMPARE(m_updates->validatedCount(), 6);
        QCOMPARE(validated(), picked());

        m_updates->toggle(row(u"example-app-bin"_s));
        QVERIFY2(m_updates->everyValidated(), "what waits is chosen beside all that is validated");
        QCOMPARE(m_updates->validatedCount(), 6);

        m_updates->toggleOpen(row(u"Ready to Install"_s));
        m_updates->toggle(row(u"firefox"_s));
        QVERIFY(!m_updates->everyValidated());
        QCOMPARE(m_updates->validatedCount(), 5);
        QCOMPARE(validated(),
                 QStringList(
                     {u"example-tool 1.4-1"_s, u"example-viewer 3.2-1"_s, u"linux-cachyos 7.3.8-1"_s, u"logout-screen-plus 0.8.0-1"_s, u"mesa 1:26.0.2-1"_s}));

        m_updates->toggle(row(m_core) + 2);
        QCOMPARE(state(u"linux-cachyos"_s), Qt::Unchecked);
        QVERIFY2(!validated().join(u' ').contains(u"linux-cachyos"_s), "the build chosen is the one that waits");

        m_updates->toggle(row(u"Ready to Install"_s));
        m_updates->toggle(row(u"Ready to Install"_s));
        QCOMPARE(m_updates->validatedCount(), 0);
        QCOMPARE(m_updates->pickedValidated(), u"[]"_s);
    }

    // One that installs by itself, but not without one that waits, and one
    // that is there only for one that waits.
    void whatGoesWithOneThatWaitsIsNotValidated()
    {
        const auto update = [](const QString &name, const QString &change, const QJsonArray &needs, bool waits) {
            QJsonObject update{{u"name"_s, name},
                               {u"version"_s, u"2-1"_s},
                               {u"change"_s, change},
                               {u"from"_s, u"1-1"_s},
                               {u"status"_s, waits ? u"hold"_s : u"install"_s},
                               {u"needs"_s, needs},
                               {u"may_be_picked"_s, true}};
            if (waits) {
                update[u"reason"] = QJsonObject{{u"kind"_s, u"not_picked"_s}};
            }
            return update;
        };
        QJsonObject tied = QJsonDocument::fromJson(testData(u"ready.plan.json"_s).toUtf8()).object();
        tied[u"packages"] = QJsonArray{update(u"alone"_s, u"upgrade"_s, {}, false),
                                       update(u"new"_s, u"dependency"_s, {}, false),
                                       update(u"on-waiting"_s, u"upgrade"_s, {u"waiting"_s}, false),
                                       update(u"waiting"_s, u"upgrade"_s, {u"new"_s}, true)};
        load(tied);
        m_updates->toggle(row(u"waiting"_s));

        QCOMPARE(picked(), QStringList({u"alone 2-1"_s, u"new 2-1"_s, u"on-waiting 2-1"_s, u"waiting 2-1"_s}));
        QCOMPARE(validated(), QStringList(u"alone 2-1"_s));
    }

    void everythingGoesFromAllToNoneToRecommended()
    {
        load(u"held.plan.json"_s);

        m_updates->toggleAll();
        QCOMPARE(m_updates->checkState(), Qt::Checked);
        QCOMPARE(m_updates->selectedCount(), 14);
        m_updates->toggleAll();
        QCOMPARE(m_updates->checkState(), Qt::Unchecked);
        QCOMPARE(m_updates->selectedCount(), 0);
        QCOMPARE(m_updates->picked(), u"[]"_s);
        m_updates->toggleAll();
        QVERIFY(m_updates->recommended());
    }

    // All that can be chosen at once is less than all there is, the older
    // build being instead of the newer.
    void anOlderBuildAloneIsNotNothing()
    {
        load(u"held.plan.json"_s);
        m_updates->toggleAll();
        m_updates->toggleAll();
        m_updates->toggleOpen(row(u"Ready to Install"_s));

        m_updates->toggle(row(u"linux-cachyos"_s));

        QCOMPARE(picked(), QStringList(u"linux-cachyos 7.3.8-1"_s));
        QCOMPARE(m_updates->checkState(), Qt::PartiallyChecked);
    }

    void aCategoryIsChosenAsOne()
    {
        load(u"held.plan.json"_s);

        m_updates->toggle(row(m_aur));
        QCOMPARE(state(m_aur), Qt::Checked);
        QCOMPARE(state(m_core), Qt::PartiallyChecked);
        QCOMPARE(m_updates->consequences(), u"Also selected, because it is needed: qt6."_s);
        m_updates->toggle(row(m_aur));
        QCOMPARE(state(m_aur), Qt::Unchecked);
        QCOMPARE(state(u"qt6"_s), Qt::Checked);

        m_updates->toggle(row(u"Ready to Install"_s));
        QCOMPARE(state(u"Ready to Install"_s), Qt::Unchecked);
        m_updates->toggle(row(u"Ready to Install"_s));
        QCOMPARE(state(u"Ready to Install"_s), Qt::Checked);
    }

    void whatIsBlockedCannotBeChosen()
    {
        load(u"held.plan.json"_s);
        m_updates->toggleOpen(row(u"Blocked"_s));

        for (const QString &title : {u"Blocked"_s, u"linux-cachyos-lts"_s, u"nvidia-utils"_s}) {
            QVERIFY(!value(title, UpdateChoice::SelectableRole).toBool());
            m_updates->toggle(row(title));
        }
        m_updates->toggleAll();

        QCOMPARE(state(u"linux-cachyos-lts"_s), Qt::Unchecked);
        QCOMPARE(m_updates->selectedCount(), 14);
    }

    void aSetSaysOnlyWhenTheLastOfItsWaitsEnds()
    {
        const QDateTime now = QDateTime::currentDateTime();
        const auto wait = [&now](const QString &kind, int days) {
            return QJsonObject{{u"kind"_s, kind}, {u"series"_s, u"6.13"_s}, {u"qualifies"_s, now.addDays(days).toSecsSinceEpoch()}};
        };
        load(u"held.plan.json"_s, [&wait](QJsonObject &entry) {
            const QString name = entry[u"name"].toString();
            if (name == u"qt6-base") {
                entry[u"reason"] = wait(u"new_series"_s, 1);
            } else if (name == u"qt6-declarative") {
                entry[u"reason"] = wait(u"new_build"_s, 3);
            } else if (name == u"qt6-wayland") {
                entry[u"reason"] = wait(u"new_build"_s, -1);
            }
        });

        const QString why = value(u"qt6"_s, UpdateChoice::DetailRole).toString();
        const auto shown = [&now](int days) {
            return QLocale().toString(QDateTime::fromSecsSinceEpoch(now.addDays(days).toSecsSinceEpoch() + 59), QLocale::ShortFormat);
        };
        QVERIFY2(why.contains(shown(3)), qPrintable(why));
        QVERIFY2(!why.contains(shown(1)), qPrintable(why));
        QVERIFY2(!why.contains(u"has been validated"), qPrintable(why));
    }

    void aSetWithAProblemDoesNotSayItIsValidated()
    {
        load(u"held.plan.json"_s, [](QJsonObject &entry) {
            const QString name = entry[u"name"].toString();
            if (name == u"qt6-base") {
                entry[u"reason"] = QJsonObject{{u"kind"_s, u"new_build"_s}, {u"qualifies"_s, QDateTime::currentSecsSinceEpoch() - 60}};
            } else if (name == u"qt6-declarative") {
                entry[u"reason"] = QJsonObject{{u"kind"_s, u"build_failed"_s}, {u"again"_s, QDateTime::currentSecsSinceEpoch() + 3600}};
            }
        });

        const QString why = value(u"qt6"_s, UpdateChoice::DetailRole).toString();
        QVERIFY2(why.contains(u"could not be built"), qPrintable(why));
        QVERIFY2(!why.contains(u"has been validated"), qPrintable(why));
    }

    void waitsThatEndInTheSameMinuteAreOneInTheHeading()
    {
        const qint64 minute = (QDateTime::currentSecsSinceEpoch() / 60 + 3 * 24 * 60) * 60;
        load(u"held.plan.json"_s, [minute](QJsonObject &entry) {
            const QString name = entry[u"name"].toString();
            if (name == u"qt6-base" || name == u"linux-cachyos") {
                entry[u"reason"] = QJsonObject{{u"kind"_s, u"new_build"_s}, {u"qualifies"_s, minute + (name == u"qt6-base" ? 10 : 40)}};
            }
        });

        const QString detail = value(m_core, UpdateChoice::DetailRole).toString();
        QVERIFY2(detail.contains(u" · Until "), qPrintable(detail));
    }

    void aFailedBuildWhoseNextTryIsDueSaysSo()
    {
        for (const auto &[hours, due] : {std::pair(-1, true), std::pair(1, false)}) {
            load(u"held.plan.json"_s, [hours](QJsonObject &entry) {
                if (entry[u"name"].toString() == u"qt6-base") {
                    entry[u"reason"] = QJsonObject{{u"kind"_s, u"build_failed"_s}, {u"again"_s, QDateTime::currentSecsSinceEpoch() + hours * 3600}};
                }
            });
            QCOMPARE(value(u"qt6"_s, UpdateChoice::DetailRole).toString().contains(u"Trying again at the next check."), due);
        }
    }

    void aFailedBuildCanBePickedToTryItAgain()
    {
        load(u"held.plan.json"_s, [](QJsonObject &entry) {
            if (entry[u"name"].toString() == u"example-builder") {
                entry[u"reason"] = QJsonObject{{u"kind"_s, u"update_build_failed"_s}, {u"again"_s, QDateTime::currentSecsSinceEpoch() + 3600}};
                entry[u"may_be_picked"] = true;
            }
        });

        m_updates->toggleOpen(row(u"Blocked"_s));
        m_updates->toggle(row(u"example-builder"_s));

        QCOMPARE(state(u"example-builder"_s), Qt::Checked);
        QVERIFY(m_updates->picked().contains(u"update_build_failed"_s));
        QCOMPARE(m_updates->coreSkipped() + m_updates->aurRisky() + m_updates->aurUnproven(), 0);
    }

    void whatTheComputerNeedsIsNotOfferedForRemoval()
    {
        load(u"held.plan.json"_s, [](QJsonObject &entry) {
            if (entry[u"name"].toString() == u"linux-cachyos-lts") {
                entry[u"reason"] = QJsonObject{{u"kind"_s, u"computer_needs"_s}, {u"package"_s, u"codec"_s}, {u"with"_s, u"sudo"_s}};
                entry[u"may_be_picked"] = false;
            }
        });

        m_updates->toggleOpen(row(u"Blocked"_s));
        QVERIFY(!value(u"linux-cachyos-lts"_s, UpdateChoice::SelectableRole).toBool());
        QCOMPARE(value(u"linux-cachyos-lts"_s, UpdateChoice::DetailRole).toString(),
                 u"Blocked because codec is incompatible with 'sudo', which the computer needs."_s);
    }

    void whatIsPickedSaysEveryReasonItWaits()
    {
        load(u"held.plan.json"_s);
        m_updates->toggleAll();
        m_updates->toggleAll();
        m_updates->toggle(row(u"example-app-bin"_s));

        const QJsonArray updates = QJsonDocument::fromJson(m_updates->picked().toUtf8()).array();
        QCOMPARE(updates.size(), 4);
        for (const QJsonValue &update : updates) {
            QStringList kinds;
            for (const QJsonValue &reason : update[u"reasons"].toArray()) {
                kinds << reason[u"kind"].toString();
            }
            if (update[u"name"] == u"example-app-bin"_s) {
                QCOMPARE(kinds, QStringList({u"on_probation"_s, u"depends_on_held"_s}));
            } else if (update[u"name"] == u"qt6-base"_s) {
                QCOMPARE(kinds, QStringList(u"new_series"_s));
            }
        }
    }

    void setsAndCategoriesOpen()
    {
        load(u"held.plan.json"_s);
        const int before = m_updates->rowCount();
        QVERIFY(!value(u"Ready to Install"_s, UpdateChoice::OpenRole).toBool());
        QVERIFY(value(m_core, UpdateChoice::OpenRole).toBool());

        m_updates->toggleOpen(row(u"qt6"_s));
        QCOMPARE(m_updates->rowCount(), before + 3);
        QCOMPARE(row(u"qt6-base"_s), row(u"qt6"_s) + 1);
        m_updates->toggleOpen(row(m_core));
        QCOMPARE(m_updates->rowCount(), before - 3);
        m_updates->toggleOpen(row(m_core));
        QCOMPARE(m_updates->rowCount(), before + 3);
        m_updates->toggleOpen(row(u"qt6"_s));
        QCOMPARE(m_updates->rowCount(), before);
    }

    void aSetWithNoNameIsNamedForItsPackages()
    {
        load(u"many-held.plan.json"_s);
        m_updates->toggleOpen(row(u"Blocked"_s));

        QVERIFY(row(u"lib32-nvidia-utils, lib32-opencl-nvidia and 8 more"_s) > 0);
        QCOMPARE(value(u"lapack"_s, UpdateChoice::MembersRole).toInt(), 3);
        QVERIFY2(value(m_core, UpdateChoice::DetailRole).toString().startsWith(u"0 of 123 selected · Until "),
                 qPrintable(value(m_core, UpdateChoice::DetailRole).toString()));
    }

    void aRowSaysHowMuchItDownloads()
    {
        load(u"held.plan.json"_s);
        m_updates->toggleOpen(row(u"Ready to Install"_s));
        m_updates->toggleOpen(row(u"qt6"_s));
        const auto size = [this](const QString &title) {
            return value(title, UpdateChoice::SizeRole).toString();
        };

        QCOMPARE(size(u"firefox"_s), u"74.4 MiB"_s);
        QCOMPARE(size(u"qt6"_s), u"30.9 MiB"_s);
        QCOMPARE(size(u"qt6-wayland"_s), u"1.2 MiB"_s);
        QCOMPARE(size(u"mesa"_s), u"Downloaded (29.6 MiB)"_s);
        QCOMPARE(size(u"logout-screen-plus"_s), u"Downloaded (302.7 KiB)"_s);
        QCOMPARE(size(u"linux-cachyos"_s), u"151.1 MiB"_s);
        QCOMPARE(size(u"example-viewer"_s), u"10.7 MiB"_s);
        QVERIFY2(size(u"example-tool"_s).isEmpty(), "not known");
        // All but example-tool's, and what is downloaded already.
        QCOMPARE(size(u"Ready to Install"_s), u"At least 236.1 MiB"_s);
        QVERIFY(m_updates->text().contains(u"  firefox  146.0-1 → 146.0.1-1  74.4 MiB\n"_s));
    }

    void aBuildFromTheAurCountsOnceHoweverManyPackagesItMakes()
    {
        load(u"held.plan.json"_s, [](QJsonObject &entry) {
            if (entry[u"origin"] == u"aur"_s) {
                entry[u"base"] = u"example"_s;
                entry[u"size"] = 1048576;
            }
        });

        QCOMPARE(value(m_aur, UpdateChoice::SizeRole).toString(), u"1.0 MiB"_s);
    }

    // The service before this one gave only what is still to download.
    void aPlanFromAnOlderVersionHasTheSizesItGives()
    {
        load(u"ready.plan.json"_s, [](QJsonObject &entry) {
            entry.remove(u"size"_s);
            if (entry[u"name"] == u"mesa"_s) {
                entry[u"download_size"] = 0;
            }
        });
        m_updates->toggleOpen(row(u"Ready to Install"_s));

        QCOMPARE(value(u"firefox"_s, UpdateChoice::SizeRole).toString(), u"74.4 MiB"_s);
        QCOMPARE(value(u"mesa"_s, UpdateChoice::SizeRole).toString(), QString());
    }

    void theLargestComeFirstBySize()
    {
        load(u"held.plan.json"_s);
        m_updates->toggleOpen(row(u"Ready to Install"_s));
        m_updates->toggleOpen(row(u"qt6"_s));
        m_updates->toggle(row(u"firefox"_s));
        const QStringList chosen = picked();
        const auto titles = [this](int first, int count) {
            QStringList titles;
            for (int row = first; row < first + count; ++row) {
                titles << m_updates->index(row).data(UpdateChoice::TitleRole).toString();
            }
            return titles;
        };
        const QStringList byName = titles(0, m_updates->rowCount());

        m_updates->setBySize(true);

        QCOMPARE(
            titles(0, 7),
            QStringList({u"Ready to Install"_s, u"linux-cachyos"_s, u"firefox"_s, u"mesa"_s, u"example-viewer"_s, u"logout-screen-plus"_s, u"example-tool"_s}));
        QCOMPARE(titles(row(u"qt6"_s) + 1, 3), QStringList({u"qt6-base"_s, u"qt6-declarative"_s, u"qt6-wayland"_s}));
        QCOMPARE(picked(), chosen);
        QCOMPARE(state(u"firefox"_s), Qt::Unchecked);

        m_updates->setBySize(false);
        QCOMPARE(titles(0, m_updates->rowCount()), byName);

        m_updates->setBySize(true);
        load(u"held.plan.json"_s);
        QCOMPARE(titles(1, 1), QStringList{u"linux-cachyos"_s});

        m_updates->setReversed(true);
        QCOMPARE(titles(1, 6), QStringList({u"logout-screen-plus"_s, u"example-viewer"_s, u"mesa"_s, u"firefox"_s, u"linux-cachyos"_s, u"example-tool"_s}));

        m_updates->setBySize(false);
        QCOMPARE(
            titles(0, 7),
            QStringList({u"Ready to Install"_s, u"mesa"_s, u"logout-screen-plus"_s, u"linux-cachyos"_s, u"firefox"_s, u"example-viewer"_s, u"example-tool"_s}));
    }

    void aRowSaysItsVersionApart()
    {
        load(u"held.plan.json"_s);
        m_updates->toggleOpen(row(u"Ready to Install"_s));

        QCOMPARE(value(u"firefox"_s, UpdateChoice::VersionRole).toString(), u"146.0-1 → 146.0.1-1"_s);
        QCOMPARE(value(m_core, UpdateChoice::VersionRole).toString(), QString());
        m_updates->toggleOpen(row(u"qt6"_s));
        QVERIFY(value(u"qt6-wayland"_s, UpdateChoice::VersionRole).toString().endsWith(u"6.13.0-1"_s));
    }

    void everySecondRowUnderACategoryIsShaded()
    {
        load(u"held.plan.json"_s);
        const auto alternates = [this] {
            bool shaded = false;
            for (int row = 0; row < m_updates->rowCount(); ++row) {
                const QModelIndex index = m_updates->index(row);
                shaded = !shaded && index.data(UpdateChoice::KindRole).value<UpdateChoice::Kind>() != UpdateChoice::Kind::Category;
                if (index.data(UpdateChoice::ShadedRole).toBool() != shaded) {
                    return false;
                }
            }
            return true;
        };
        QVERIFY(alternates());
        QSignalSpy changed(m_updates, &UpdateChoice::dataChanged);

        const int opened = row(u"qt6"_s);
        m_updates->toggleOpen(opened);

        QVERIFY(alternates());
        QVERIFY(std::ranges::any_of(changed, [this, opened](const QList<QVariant> &change) {
            return change.at(2).value<QList<int>>().contains(UpdateChoice::ShadedRole) && change.at(0).toModelIndex().row() <= opened + 1
                && change.at(1).toModelIndex().row() == m_updates->rowCount() - 1;
        }));
    }

    // As when a check ends while a person chooses.
    void aChoiceStaysInANewPlanForWhatHasNotChanged()
    {
        load(u"held.plan.json"_s);
        m_updates->toggleOpen(row(u"Ready to Install"_s));
        m_updates->toggle(row(u"firefox"_s));
        m_updates->toggle(row(u"mesa"_s));
        m_updates->toggle(row(u"qt6"_s));
        m_updates->toggle(row(u"kwin"_s));
        const QStringList chosen = picked();

        load(u"held.plan.json"_s);
        QCOMPARE(picked(), chosen);

        load(u"held.plan.json"_s, [](QJsonObject &entry) {
            if (entry[u"name"] == u"mesa"_s || entry[u"name"] == u"qt6-base"_s) {
                entry[u"version"] = u"99-1"_s;
            }
        });
        QCOMPARE(state(u"firefox"_s), Qt::Unchecked);
        QCOMPARE(state(u"mesa"_s), Qt::Checked);
        QCOMPARE(state(u"qt6"_s), Qt::Unchecked);
        QVERIFY2(state(u"kwin"_s) == Qt::Unchecked, "what it needs is not chosen any more");

        load(u"ready.plan.json"_s);
        m_plan->load({});
        load(u"held.plan.json"_s);
        QVERIFY2(m_updates->recommended(), "an update has run since");
    }

    void whatWasNotChosenIsAsRecommendedInANewPlan()
    {
        load(u"held.plan.json"_s);
        m_updates->toggleOpen(row(m_core));

        load(u"waiting.plan.json"_s);

        QVERIFY(m_updates->recommended());
        QCOMPARE(m_updates->selectedCount(), 0);
        QVERIFY2(!value(m_core, UpdateChoice::OpenRole).toBool(), "a category stays as it was left");
    }

    // One from before a person could choose says of nothing that waits
    // whether it may be, or what it needs.
    void aPlanFromAnOlderVersionKeepsWhatWaitsLocked()
    {
        QJsonObject older = QJsonDocument::fromJson(testData(u"waiting.plan.json"_s).toUtf8()).object();
        older.remove(u"sets"_s);
        QJsonArray packages = older[u"packages"].toArray();
        for (QJsonValueRef package : packages) {
            QJsonObject entry = package.toObject();
            for (const QString &added : {u"may_be_picked"_s, u"needs"_s, u"also"_s}) {
                entry.remove(added);
            }
            package = entry;
        }
        older[u"packages"] = packages;

        m_plan->load(QString::fromUtf8(QJsonDocument(older).toJson()));

        QCOMPARE(m_updates->selectableCount(), 0);
        QCOMPARE(m_updates->blockedCount(), 3);
    }

    void aProviderIsPickedWithWhatItInstallsWith()
    {
        load(u"providers.plan.json"_s);
        QCOMPARE(m_updates->questionCount(), 3);
        m_updates->toggleAll();
        m_updates->toggle(row(u"Updates That Need Your Choice"_s));
        QVERIFY(!picked().contains(u"example-synth 4.2.0-1"_s));

        const QString chosen = m_updates->pickedWith(row(u"jack2"_s));

        QCOMPARE(named(chosen), (QStringList{u"example-synth 4.2.0-1"_s, u"example-synth-libs 4.2.0-1"_s}));
        const QJsonObject synth = QJsonDocument::fromJson(chosen.toUtf8()).array().first().toObject();
        QCOMPARE(synth[u"provider"].toString(), u"jack2"_s);
        QCOMPARE(synth[u"reasons"][0][u"kind"].toString(), u"ambiguous_dependency"_s);
    }

    void whatIsLockedInstallsByItselfWithWhatItNeeds()
    {
        load(u"held.plan.json"_s, [](QJsonObject &entry) {
            if (entry[u"name"].toString() == u"linux-cachyos-lts") {
                entry[u"needs"] = QJsonArray{u"nvidia-utils"_s, u"mesa"_s};
                entry[u"unlocking"] = QJsonObject{{u"adds"_s, QJsonArray{u"example-codec"_s}}, {u"removes"_s, QJsonArray{u"example-old"_s}}};
            }
            if (entry[u"name"].toString() == u"nvidia-utils") {
                entry[u"reason"] = QJsonObject{{u"kind"_s, u"ignored"_s}};
                entry[u"may_be_unlocked"] = true;
            }
        });
        m_updates->toggleAll();
        m_updates->toggleAll();
        QVERIFY(!named(m_updates->picked()).join(u' ').contains(u"linux-cachyos-lts"_s));
        m_updates->toggleOpen(row(u"Blocked"_s));
        QVERIFY(value(u"linux-cachyos-lts"_s, UpdateChoice::LockedRole).toBool());
        QVERIFY(!value(u"linux-cachyos-lts"_s, UpdateChoice::SelectableRole).toBool());
        QVERIFY(!value(u"example-builder"_s, UpdateChoice::LockedRole).toBool());

        const QVariantMap told = m_updates->unlocking(row(u"linux-cachyos-lts"_s));

        const QJsonArray picked = QJsonDocument::fromJson(told[u"picked"_s].toString().toUtf8()).array();
        QStringList kinds;
        for (const QJsonValue &update : picked) {
            kinds << update[u"name"].toString() + u' ' + update[u"reasons"][0][u"kind"].toString();
        }
        kinds.sort();
        QCOMPARE(kinds, (QStringList{u"linux-cachyos-lts reported_boot_build"_s, u"mesa "_s, u"nvidia-utils ignored"_s}));
        QCOMPARE(told[u"adds"_s].toString(), u"nvidia-utils, mesa, and example-codec"_s);
        QCOMPARE(told[u"removes"_s].toString(), u"example-old"_s);
        QVERIFY(told[u"mayNotStart"_s].toBool() && told[u"ignored"_s].toBool());
        QCOMPARE(told[u"reasons"_s].toStringList().size(), 2);
    }

    void aLockedSetTellsWhatAnyOfItChanges()
    {
        load(u"held.plan.json"_s, [](QJsonObject &entry) {
            const QString name = entry[u"name"].toString();
            if (name.startsWith(u"linux-cachyos") && !name.contains(u"lts")) {
                const QString own = name.endsWith(u"headers") ? u"example-codec"_s : u"example-data"_s;
                entry[u"reason"] = QJsonObject{{u"kind"_s, u"ignored"_s}};
                entry[u"may_be_unlocked"] = true;
                entry[u"unlocking"] = QJsonObject{{u"adds"_s, QJsonArray{own, u"example-tool"_s}}, {u"removes"_s, QJsonArray{u"example-old"_s}}};
            }
        });
        m_updates->toggleOpen(row(u"Blocked"_s));

        const QVariantMap told = m_updates->unlocking(row(u"linux-cachyos"_s));

        for (const QString &name : {u"example-codec"_s, u"example-data"_s}) {
            QVERIFY2(told[u"adds"_s].toString().contains(name), qPrintable(told[u"adds"_s].toString()));
        }
        QCOMPARE(told[u"adds"_s].toString().count(u"example-tool"_s), 1);
        QCOMPARE(told[u"removes"_s].toString(), u"example-old"_s);
    }

    void theTextNamesEveryPackage()
    {
        load(u"held.plan.json"_s);

        const QString text = m_updates->text();

        QVERIFY2(text.startsWith(u"Ready to Install (6 of 6 selected)\n  example-tool  1.3-2 → 1.4-1\n      From the AUR.\n"), qPrintable(text));
        for (const QString &name : {u"qt6-wayland"_s, u"linux-cachyos-headers"_s, u"nvidia-utils"_s}) {
            QVERIFY2(text.contains(u"  "_s + name + u"  "_s), qPrintable(name));
        }
        QVERIFY2(!text.contains(u'<'), qPrintable(text));
    }
};

QTEST_GUILESS_MAIN(ChoiceTest)

#include "choicetest.moc"
