// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The seconds before a scheduled update starts, and the way to put it off.
ColumnLayout {
    id: section

    required property ServiceClient client
    property int secondsLeft

    spacing: Kirigami.Units.largeSpacing

    Timer {
        interval: 250
        repeat: true
        running: section.visible
        triggeredOnStart: true
        onTriggered: section.secondsLeft = Math.max(0, Math.ceil((section.client.countdownEnds.getTime() - Date.now()) / 1000))
    }

    Kirigami.Heading {
        Layout.fillWidth: true
        text: KI18n.i18nc("@title", "Scheduled Update")
        wrapMode: Text.Wrap
    }
    QQC2.Label {
        Layout.fillWidth: true
        text: KI18n.i18nc("@info followed by a number of seconds, in large type", "Starts in")
        wrapMode: Text.Wrap
    }
    RowLayout {
        spacing: Kirigami.Units.largeSpacing

        QQC2.Label {
            objectName: "secondsLeft"
            Layout.alignment: Qt.AlignBaseline
            text: section.secondsLeft
            font.pointSize: Kirigami.Theme.defaultFont.pointSize * 5
            font.bold: true
        }
        QQC2.Label {
            objectName: "secondsUnit"
            Layout.alignment: Qt.AlignBaseline
            text: KI18n.i18ncp("@info the unit after the countdown's number", "second", "seconds", section.secondsLeft)
        }
    }
    QQC2.Button {
        objectName: "postponeButton"
        text: KI18n.i18nc("@action:button put the scheduled update off to its next time", "Postpone")
        icon.name: "chronometer-pause"
        enabled: !section.client.pending
        onClicked: section.client.postpone()

        QQC2.ToolTip.text: KI18n.i18nc("@info:tooltip", "Skip this update; the next starts at the scheduled time.")
        QQC2.ToolTip.visible: hovered
        QQC2.ToolTip.delay: Kirigami.Units.toolTipDelay
    }
}
