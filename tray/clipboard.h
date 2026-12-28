// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include <QObject>
#include <qqmlintegration.h>

// Puts what the window shows on the clipboard, as plain text.
class Clipboard : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_SINGLETON

public:
    using QObject::QObject;

    // Copies the paragraphs that are not empty, under a line that says which
    // version of SaferUpdate they are from.
    Q_INVOKABLE void copy(const QStringList &paragraphs) const;

    // Text as a label that finds out its own format shows it.
    Q_INVOKABLE QString plain(const QString &text) const;
};
