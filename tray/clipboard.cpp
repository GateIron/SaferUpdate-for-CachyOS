// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "clipboard.h"

#include "saferupdate_version.h"

#include <QClipboard>
#include <QGuiApplication>
#include <QTextDocumentFragment>

using namespace Qt::StringLiterals;

void Clipboard::copy(const QStringList &paragraphs) const
{
    QStringList all{u"SaferUpdate "_s + QStringLiteral(SAFERUPDATE_VERSION_STRING)};
    all += paragraphs;
    all.removeAll(QString());
    QGuiApplication::clipboard()->setText(all.join(u"\n\n"_s) + u'\n');
}

QString Clipboard::plain(const QString &text) const
{
    return Qt::mightBeRichText(text) ? QTextDocumentFragment::fromHtml(text).toPlainText() : text;
}

#include "moc_clipboard.cpp"
