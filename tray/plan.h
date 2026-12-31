// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "packagelist.h"
#include "updatechoice.h"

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
    Q_PROPERTY(UpdateChoice *updates READ updates CONSTANT)
    Q_PROPERTY(PackageList *removals READ removals CONSTANT)
    Q_PROPERTY(QStringList warnings READ warnings NOTIFY changed)
    // The news that asks for manual steps and is not acknowledged: each item's
    // id, title and link, when it was published, whether it holds_everything,
    // and the packages it holds if not.
    Q_PROPERTY(QVariantList news READ news NOTIFY changed)

public:
    explicit Plan(QObject *parent = nullptr);

    bool valid() const;
    // Whether it holds all this build shows: one kept by the build before may
    // not.
    bool complete() const;
    QDateTime created() const;
    UpdateChoice *updates() const;
    PackageList *removals() const;
    QStringList warnings() const;
    QVariantList news() const;

    // Reads the plan's JSON; anything else, an empty string included, is no plan.
    void load(const QString &json);

Q_SIGNALS:
    void changed();

private:
    bool m_valid = false;
    bool m_complete = false;
    QDateTime m_created;
    UpdateChoice *m_updates;
    PackageList *m_removals;
    QStringList m_warnings;
    QVariantList m_news;
};
