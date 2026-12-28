// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QAbstractListModel>
#include <qqmlintegration.h>

// Packages, each with the version it shows and a line about it: what it
// changes from, or why it waits.
class PackageList : public QAbstractListModel
{
    Q_OBJECT
    QML_ELEMENT
    QML_UNCREATABLE("Plans and runs list their packages")

    Q_PROPERTY(int count READ rowCount NOTIFY countChanged)

public:
    struct Package {
        QString name;
        QString version;
        QString detail;
    };

    enum Role {
        NameRole = Qt::UserRole + 1,
        VersionRole,
        DetailRole,
    };
    Q_ENUM(Role)

    using QAbstractListModel::QAbstractListModel;

    int rowCount(const QModelIndex &parent = {}) const override;
    QVariant data(const QModelIndex &index, int role = Qt::DisplayRole) const override;
    QHash<int, QByteArray> roleNames() const override;

    void setPackages(QList<Package> packages);

    // Every package as plain text, its line about it under it, and all of
    // them under a title if there is one.
    Q_INVOKABLE QString text(const QString &title) const;

Q_SIGNALS:
    void countChanged();

private:
    QList<Package> m_packages;
};
