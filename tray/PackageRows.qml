// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.kirigami as Kirigami

// A list of packages under a line that says what they are, each with what
// it changes or why it waits.
ColumnLayout {
    id: rows

    property string title
    required property PackageList packages

    visible: packages.count > 0
    spacing: Kirigami.Units.smallSpacing

    QQC2.Label {
        Layout.fillWidth: true
        visible: text !== ""
        text: rows.title
        wrapMode: Text.Wrap
    }

    Repeater {
        model: rows.packages

        delegate: ColumnLayout {
            id: row

            required property string name
            required property string version
            required property string detail

            Layout.fillWidth: true
            Layout.leftMargin: Kirigami.Units.gridUnit
            spacing: 0

            QQC2.Label {
                Layout.fillWidth: true
                text: row.name + "  " + row.version
                textFormat: Text.PlainText
                wrapMode: Text.Wrap
            }
            // Further in than the name, so that it reads as the package's.
            QQC2.Label {
                Layout.fillWidth: true
                Layout.leftMargin: Kirigami.Units.gridUnit
                visible: text !== ""
                text: row.detail
                textFormat: Text.StyledText
                wrapMode: Text.Wrap
                font: Kirigami.Theme.smallFont
                onLinkActivated: link => Qt.openUrlExternally(link)

                HoverHandler {
                    cursorShape: parent.hoveredLink !== "" ? Qt.PointingHandCursor : Qt.ArrowCursor
                }
            }
        }
    }
}
