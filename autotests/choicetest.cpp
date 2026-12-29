// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

// What a person can choose among the updates, and what comes with it.

#include "plan.h"
#include "updatechoice.h"

#include <KLocalizedString>

#include <QAbstractItemModelTester>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLocale>
#include <QTest>

using namespace Qt::StringLiterals;

class ChoiceTest : public QObject
{
    Q_OBJECT

private:
    // The window's test plan called file.
    static QString plan(const QString &file)
    {
        QFile json(QStringLiteral(TEST_DATA_DIR) + u'/' + file);
        return json.open(QIODevice::ReadOnly) ? QString::fromUtf8(json.readAll()) : QString();
    }

    // The same with change made to each of its packages, archived builds
    // and foreign updates.
    void load(const QString &file, const std::function<void(QJsonObject &)> &change)
    {
        QJsonObject changed = QJsonDocument::fromJson(plan(file).toUtf8()).object();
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
        m_plan->load(plan(file));
        QVERIFY(m_plan->valid());
    }

    // The row titled title, with any version after it left out.
    int row(const QString &title) const
    {
        for (int row = 0; row < m_updates->rowCount(); ++row) {
            const QString shown = m_updates->index(row).data(UpdateChoice::TitleRole).toString();
            if (shown.section(u"  "_s, 0, 0) == title) {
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

    QStringList picked() const
    {
        QStringList picked;
        const QJsonArray updates = QJsonDocument::fromJson(m_updates->picked().toUtf8()).array();
        for (const QJsonValue &update : updates) {
            picked << update[u"name"].toString() + u' ' + update[u"version"].toString();
        }
        picked.sort();
        return picked;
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

    void whatInstallsByItselfIsChosenFirst()
    {
        load(u"held.plan.json"_s);

        QVERIFY(m_updates->recommended());
        QCOMPARE(m_updates->selectedCount(), 6);
        QCOMPARE(m_updates->selectableCount(), 15);
        QCOMPARE(m_updates->checkState(), Qt::PartiallyChecked);
        QCOMPARE(state(u"Ready to Install"_s), Qt::Checked);
        QCOMPARE(state(m_core), Qt::Unchecked);
        QCOMPARE(m_updates->coreSkipped(), 0);
        QCOMPARE(m_updates->aurSkipped(), 0);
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
        QVERIFY2(why.startsWith(u"It is new here or its maintainer changed recently, "), qPrintable(why));
        QVERIFY2(why.endsWith(u"<br/>Held as dependent on qt6-base."), qPrintable(why));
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
        QCOMPARE(m_updates->aurSkipped(), 1);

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
        QCOMPARE(m_updates->consequences(), u"Also cleared, because you selected another build: linux-cachyos."_s);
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
        QVERIFY(m_updates->selectedCount() < m_updates->selectableCount());
    }

    void olderBuildsAreChosenTogetherOnlyWhenTheyMustBe()
    {
        QJsonObject older = QJsonDocument::fromJson(plan(u"held.plan.json"_s).toUtf8()).object();
        const auto build = [](const QString &name, const QJsonArray &fits = {}) {
            return QJsonObject{{u"name"_s, name}, {u"version"_s, u"1-1"_s}, {u"fits"_s, fits}};
        };
        older[u"archived"] = QJsonArray{
            build(u"qt6-base"_s),
            build(u"glibc"_s),
            build(u"qt6-wayland"_s),
            build(u"kernel-module"_s, {u"driver=1"_s}),
            build(u"driver"_s),
        };
        load(older);
        m_updates->toggleOpen(row(u"Ready to Install"_s));

        const auto members = [this](const QString &title) {
            return value(title, UpdateChoice::MembersRole).toInt();
        };
        QVERIFY(row(u"glibc"_s) > 0);
        QCOMPARE(members(u"glibc"_s), 0);
        QCOMPARE(members(u"qt6-base and qt6-wayland"_s), 2);
        QCOMPARE(members(u"kernel-module and driver"_s), 2);
    }

    // With nothing else chosen it brings what needs it, whatever is between:
    // one that installs by itself before one that waits.
    void aNewPackageBringsWhatNeedsItThroughAnother()
    {
        QJsonObject chain = QJsonDocument::fromJson(plan(u"ready.plan.json"_s).toUtf8()).object();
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
            QJsonObject probation = QJsonDocument::fromJson(plan(u"held.plan.json"_s).toUtf8()).object();
            QJsonArray foreign;
            for (const QString &name : {u"tool"_s, u"tool-data"_s}) {
                const QJsonObject reason{{u"kind"_s, u"on_probation"_s}, {u"qualifies"_s, day.startOfDay().toSecsSinceEpoch()}};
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
        QCOMPARE(m_updates->aurSkipped(), 2);

        load(on(QDate::currentDate()));
        m_updates->toggle(row(u"tool"_s));
        QCOMPARE(state(u"tool"_s), Qt::Checked);
        QCOMPARE(m_updates->aurSkipped(), 0);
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
                titles << m_updates->index(row).data(UpdateChoice::TitleRole).toString().section(u"  "_s, 0, 0);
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
        QJsonObject older = QJsonDocument::fromJson(plan(u"waiting.plan.json"_s).toUtf8()).object();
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
