// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "packagelist.h"

#include <QDateTime>
#include <QObject>
#include <qqmlintegration.h>

// What the last update did, from the service's record
// (schema/last-run.schema.json).
class LastRun : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_UNCREATABLE("Read from the service")

    Q_PROPERTY(bool valid READ valid NOTIFY changed)
    Q_PROPERTY(Outcome outcome READ outcome NOTIFY changed)
    Q_PROPERTY(QDateTime started READ started NOTIFY changed)
    Q_PROPERTY(QDateTime finished READ finished NOTIFY changed)
    Q_PROPERTY(PackageList *installed READ installed CONSTANT)
    Q_PROPERTY(PackageList *held READ held CONSTANT)
    Q_PROPERTY(PackageList *delayed READ delayed CONSTANT)
    Q_PROPERTY(PackageList *reported READ reported CONSTANT)
    // The builds from the AUR it installed, each with the file of what
    // changed in it, for a person to review.
    Q_PROPERTY(PackageList *removals READ removals CONSTANT)
    Q_PROPERTY(PackageList *reviews READ reviews CONSTANT)
    // Why it stopped, was refused or failed, for a person to read.
    Q_PROPERTY(QStringList errors READ errors NOTIFY changed)
    // The updates that wait for a person's approval, each as a map of its
    // name and why it waits.
    Q_PROPERTY(QVariantList setAside READ setAside NOTIFY changed)
    // The same, as InstallSetAside takes them back.
    Q_PROPERTY(QString setAsideShown READ setAsideShown NOTIFY changed)
    // What installs only if a person agrees to what it removes: maps of
    // name, why and shown, the last for ServiceClient::installSetAside.
    Q_PROPERTY(QVariantList inTheWay READ inTheWay NOTIFY changed)

public:
    enum class Outcome {
        Installed,
        NothingToInstall,
        Cancelled,
        Refused,
        Failed,
        Finished,
        Interrupted,
    };
    Q_ENUM(Outcome)

    explicit LastRun(QObject *parent = nullptr);

    bool valid() const;
    Outcome outcome() const;
    QDateTime started() const;
    QDateTime finished() const;
    // Whether what it installed takes effect only once the computer restarts.
    bool restart() const;
    PackageList *installed() const;
    PackageList *held() const;
    PackageList *delayed() const;
    PackageList *reported() const;
    PackageList *removals() const;
    PackageList *reviews() const;
    QStringList errors() const;
    QVariantList setAside() const;
    QString setAsideShown() const;
    QVariantList inTheWay() const;

    // Reads the record's JSON; anything else, an empty string included, is no record.
    void load(const QString &json);

Q_SIGNALS:
    void changed();

private:
    bool m_valid = false;
    Outcome m_outcome = Outcome::NothingToInstall;
    QDateTime m_started;
    QDateTime m_finished;
    bool m_restart = false;
    PackageList *m_installed;
    PackageList *m_held;
    PackageList *m_delayed;
    PackageList *m_reported;
    PackageList *m_removals;
    PackageList *m_reviews;
    QStringList m_errors;
    QVariantList m_setAside;
    QString m_setAsideShown;
    QVariantList m_inTheWay;
};
