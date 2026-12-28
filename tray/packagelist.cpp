// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "packagelist.h"

#include <QTextDocumentFragment>

using namespace Qt::StringLiterals;

int PackageList::rowCount(const QModelIndex &parent) const
{
    return parent.isValid() ? 0 : int(m_packages.size());
}

QVariant PackageList::data(const QModelIndex &index, int role) const
{
    if (!checkIndex(index, CheckIndexOption::IndexIsValid | CheckIndexOption::ParentIsInvalid)) {
        return {};
    }
    const Package &package = m_packages.at(index.row());
    switch (role) {
    case Qt::DisplayRole:
    case NameRole:
        return package.name;
    case VersionRole:
        return package.version;
    case DetailRole:
        return package.detail;
    default:
        return {};
    }
}

QHash<int, QByteArray> PackageList::roleNames() const
{
    return {
        {NameRole, "name"},
        {VersionRole, "version"},
        {DetailRole, "detail"},
    };
}

void PackageList::setPackages(QList<Package> packages)
{
    const bool countChanges = packages.size() != m_packages.size();
    beginResetModel();
    m_packages = std::move(packages);
    endResetModel();
    if (countChanges) {
        Q_EMIT countChanged();
    }
}

QString PackageList::text(const QString &title) const
{
    QStringList lines;
    if (!title.isEmpty()) {
        lines << title;
    }
    for (const Package &package : m_packages) {
        lines << u"  %1  %2"_s.arg(package.name, package.version);
        if (!package.detail.isEmpty()) {
            lines << u"      "_s + QTextDocumentFragment::fromHtml(package.detail).toPlainText();
        }
    }
    return lines.join(u'\n');
}

#include "moc_packagelist.cpp"
