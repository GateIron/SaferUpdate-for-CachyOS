// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "distribution.h"

#include <QTemporaryFile>
#include <QTest>

using namespace Qt::StringLiterals;

class DistributionTest : public QObject
{
    Q_OBJECT

private Q_SLOTS:
    void figuresAreGivenOnlyWhereMeasured_data()
    {
        QTest::addColumn<QByteArray>("osRelease");
        QTest::addColumn<QString>("name");
        QTest::addColumn<bool>("measured");

        QTest::newRow("CachyOS") << "NAME=\"CachyOS Linux\"\nID=cachyos\nID_LIKE=arch\n"_ba << u"CachyOS Linux"_s << true;
        QTest::newRow("Arch") << "NAME=\"Arch Linux\"\nID=arch\n"_ba << u"Arch Linux"_s << false;
        QTest::newRow("based on both") << "NAME=Other\nID=other\nID_LIKE=\"cachyos arch\"\n"_ba << u"Other"_s << false;
        QTest::newRow("not known") << "NAME=Unknown\nID=unknown\n"_ba << QString() << false;
        QTest::newRow("says nothing") << QByteArray("\n") << QString() << false;
    }
    void figuresAreGivenOnlyWhereMeasured()
    {
        QFETCH(const QByteArray, osRelease);
        QTemporaryFile file;
        QVERIFY(file.open());
        file.write(osRelease);
        file.close();

        const Distribution distribution(file.fileName());

        QTEST(distribution.name(), "name");
        QTEST(distribution.isMeasured(), "measured");
    }
};

QTEST_GUILESS_MAIN(DistributionTest)

#include "distributiontest.moc"
