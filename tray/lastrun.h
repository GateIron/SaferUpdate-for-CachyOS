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
    // When it finished, for a person to read.
    Q_PROPERTY(QString when READ when NOTIFY changed)
    Q_PROPERTY(PackageList *installed READ installed CONSTANT)
    Q_PROPERTY(PackageList *held READ held CONSTANT)
    Q_PROPERTY(PackageList *delayed READ delayed CONSTANT)
    Q_PROPERTY(PackageList *reported READ reported CONSTANT)
    Q_PROPERTY(PackageList *removals READ removals CONSTANT)
    // The builds from the AUR it installed, each with the file of what
    // changed in it, for a person to review.
    Q_PROPERTY(PackageList *reviews READ reviews CONSTANT)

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
    QString when() const;
    // Whether what it installed takes effect only once the computer restarts.
    bool restart() const;
    PackageList *installed() const;
    PackageList *held() const;
    PackageList *delayed() const;
    PackageList *reported() const;
    PackageList *removals() const;
    PackageList *reviews() const;
    // Why it stopped, was refused or failed, for a person to read, until
    // dismissed.
    QStringList errors() const;
    // Those of them that the next start may need put right.
    QStringList faults() const;
    // The services it stopped and could not start again, until dismissed.
    QStringList stopped() const;
    struct Failure {
        QDateTime started;
        QStringList errors;
    };
    // What failed in the runs before it that the computer has not restarted
    // since, from the newest, until dismissed: on each package or hook, only
    // what the last run with it said.
    QList<Failure> earlier() const;
    bool dismissed() const;
    Q_INVOKABLE void dismissErrors();

    // Reads the record's JSON; anything else, an empty string included, is no record.
    void load(const QString &json);

Q_SIGNALS:
    void changed();

private:
    bool m_valid = false;
    bool m_dismissed = false;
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
    QStringList m_faults;
    QStringList m_stopped;
    QList<Failure> m_earlier;
};
