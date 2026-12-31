// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QObject>
#include <qqmlintegration.h>

class Clipboard : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_SINGLETON

public:
    using QObject::QObject;

    // Copies the paragraphs that are not empty, under a line with
    // SaferUpdate's version.
    Q_INVOKABLE void copy(const QStringList &paragraphs) const;

    // Text, rich or not, as a label shows it.
    Q_INVOKABLE QString plain(const QString &text) const;
};
