// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "packagelist.h"

#include <QDateTime>
#include <QObject>
#include <qqmlintegration.h>

// What an update would do now, from the service's plan
// (schema/plan.schema.json): what installs, and what waits and why.
class Plan : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_UNCREATABLE("Read from the service")

    Q_PROPERTY(bool valid READ valid NOTIFY changed)
    Q_PROPERTY(QDateTime created READ created NOTIFY changed)
    // From the repositories, older builds from CachyOS's archive among them.
    Q_PROPERTY(PackageList *ready READ ready CONSTANT)
    // From elsewhere, such as the AUR.
    Q_PROPERTY(PackageList *foreign READ foreign CONSTANT)
    // From GateIron's own releases. Temporary, until its packages are on the
    // AUR.
    Q_PROPERTY(PackageList *gateiron READ gateiron CONSTANT)
    Q_PROPERTY(PackageList *removals READ removals CONSTANT)
    Q_PROPERTY(PackageList *held READ held CONSTANT)
    Q_PROPERTY(PackageList *delayed READ delayed CONSTANT)
    Q_PROPERTY(PackageList *reported READ reported CONSTANT)
    Q_PROPERTY(int readyCount READ readyCount NOTIFY changed)
    Q_PROPERTY(int liftedBySkip READ liftedBySkip NOTIFY changed)
    Q_PROPERTY(QStringList warnings READ warnings NOTIFY changed)
    // The news that asks for manual steps and holds everything until it is
    // acknowledged: each item's id, title and link.
    Q_PROPERTY(QVariantList news READ news NOTIFY changed)
    // The updates that wait for a person's approval, each as a map of its
    // name and why it waits.
    Q_PROPERTY(QVariantList setAside READ setAside NOTIFY changed)
    // The same, as InstallSetAside takes them back.
    Q_PROPERTY(QString setAsideShown READ setAsideShown NOTIFY changed)

public:
    explicit Plan(QObject *parent = nullptr);

    bool valid() const;
    QDateTime created() const;
    PackageList *ready() const;
    PackageList *foreign() const;
    PackageList *gateiron() const;
    PackageList *removals() const;
    PackageList *held() const;
    PackageList *delayed() const;
    PackageList *reported() const;
    int readyCount() const;
    int liftedBySkip() const;
    QStringList warnings() const;
    QVariantList news() const;
    QVariantList setAside() const;
    QString setAsideShown() const;

    // Reads the plan's JSON; anything else, an empty string included, is no plan.
    void load(const QString &json);

Q_SIGNALS:
    void changed();

private:
    bool m_valid = false;
    QDateTime m_created;
    PackageList *m_ready;
    PackageList *m_foreign;
    PackageList *m_gateiron;
    PackageList *m_removals;
    PackageList *m_held;
    PackageList *m_delayed;
    PackageList *m_reported;
    int m_liftedBySkip = 0;
    QStringList m_warnings;
    QVariantList m_news;
    QVariantList m_setAside;
    QString m_setAsideShown;
};
