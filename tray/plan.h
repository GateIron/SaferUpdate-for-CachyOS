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
    // When it was made, for a person to read.
    Q_PROPERTY(QString when READ when NOTIFY changed)
    Q_PROPERTY(UpdateChoice *updates READ updates CONSTANT)
    Q_PROPERTY(PackageList *removals READ removals CONSTANT)
    Q_PROPERTY(QStringList warnings READ warnings NOTIFY changed)
    // The news that asks for manual steps and is not acknowledged: each item's
    // id, as the service's AcknowledgeNews takes it, heading, which links to it if it is on the web, publisher, day, and
    // what it holds.
    Q_PROPERTY(QVariantList news READ news NOTIFY changed)
    // Whether the boot menu will offer a snapshot taken as an update starts.
    Q_PROPERTY(bool snapshots READ snapshots NOTIFY changed)
    // The packages of which only one can stay, but for those a person skipped,
    // which stay so until either changes: each as the plan has it, with a list
    // of what needs each package as needing.
    Q_PROPERTY(QVariantList conflicts READ conflicts NOTIFY conflictsChanged)

public:
    explicit Plan(QObject *parent = nullptr);

    bool valid() const;
    // Whether it holds all this build shows: one kept by the build before may
    // not.
    bool complete() const;
    QDateTime created() const;
    QString when() const;
    UpdateChoice *updates() const;
    PackageList *removals() const;
    QStringList warnings() const;
    QVariantList news() const;
    bool snapshots() const;
    QVariantList conflicts() const;
    // Whether `message` names a package of which only one can stay, those of
    // the conflicts a person skipped included.
    bool asksAbout(const QString &message) const;

    // The updates that a choice of a conflict installs and the package it
    // removes, as ServiceClient::install takes them.
    Q_INVOKABLE QString pickedFor(const QVariantMap &choice) const;
    Q_INVOKABLE void skip(const QVariantMap &conflict);

    // Reads the plan's JSON; anything else, an empty string included, is no plan.
    void load(const QString &json);

Q_SIGNALS:
    void changed();
    void conflictsChanged();

private:
    bool m_valid = false;
    bool m_complete = false;
    QDateTime m_created;
    UpdateChoice *m_updates;
    PackageList *m_removals;
    QStringList m_warnings;
    QVariantList m_news;
    bool m_snapshots = false;
    QVariantList m_conflicts;
};
