// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The updated programs that still run their old version, each with a button
// that restarts it where the desktop lets this close windows.
Kirigami.InlineMessage {
    id: message

    required property RunningPrograms running
    readonly property bool listed: running.programs.length > 0

    signal computerRestartRequested()

    component Row: RowLayout {
        id: row

        required property string name
        // In place of the button, or empty.
        property string notice: ""
        property alias button: restart

        signal clicked()

        Layout.fillWidth: true
        spacing: Kirigami.Units.largeSpacing

        QQC2.Label {
            objectName: "programName"
            Layout.fillWidth: true
            Layout.preferredWidth: 1
            Layout.minimumHeight: restart.implicitHeight
            text: row.name
            textFormat: Text.PlainText
            verticalAlignment: Text.AlignVCenter
            wrapMode: Text.Wrap
        }
        QQC2.Button {
            id: restart

            objectName: "restartProgram"
            Accessible.description: row.name
            onClicked: row.clicked()
        }
        QQC2.Label {
            objectName: "programNotice"
            Layout.fillWidth: true
            Layout.preferredWidth: 3
            visible: text !== ""
            text: row.notice
            wrapMode: Text.Wrap
        }
    }

    type: Kirigami.MessageType.Information
    text: listed ? KI18n.i18nc("@info a list of programs follows", "Some updated programs are running. To complete their updates, restart:")
                 : KI18n.i18nc("@info %1 is a list, such as Firefox, Kate, and your desktop",
                               "Some updated programs are running. To complete their updates, restart: %1.", running.outdated)
    actions: Kirigami.Action {
        visible: !message.listed && message.running.desktopOutdated
        text: KI18n.i18nc("@action:button", "Restart the Computer")
        icon.name: "system-reboot-update"
        onTriggered: message.computerRestartRequested()
    }
    bottomPadding: listed ? topPadding + rows.height + Kirigami.Units.smallSpacing : topPadding

    ColumnLayout {
        id: rows

        anchors {
            left: parent.left
            right: parent.right
            bottom: parent.bottom
            margins: message.topPadding
            // In line with the text above, beside its icon.
            leftMargin: Kirigami.Units.iconSizes.smallMedium + 2 * Kirigami.Units.largeSpacing
        }
        visible: message.listed
        spacing: Kirigami.Units.smallSpacing

        Repeater {
            objectName: "programsToRestart"
            model: message.running.programs

            Row {
                required property runningProgram modelData

                name: modelData.name
                notice: {
                    switch (modelData.step) {
                    case RestartStep.Asking:
                        return KI18n.i18nc("@info it is a program", "Waiting for you to answer its question about unsaved work.");
                    case RestartStep.InBackground:
                        return KI18n.i18nc("@info it is a program", "Still running in the background. Quit it from its icon in the tray.");
                    default:
                        return "";
                    }
                }
                button.visible: modelData.step === RestartStep.Ready || modelData.step === RestartStep.Closing
                button.enabled: modelData.step === RestartStep.Ready
                button.text: KI18n.i18nc("@action:button a program", "Restart")
                button.icon.name: "view-refresh"
                onClicked: message.running.restart(name)
            }
        }
        Row {
            objectName: "desktopToRestart"
            visible: message.running.desktopOutdated
            name: KI18n.i18nc("@label in a list of programs to restart", "Your Desktop")
            button.objectName: "restartComputer"
            button.text: KI18n.i18nc("@action:button", "Restart the Computer")
            button.icon.name: "system-reboot-update"
            onClicked: message.computerRestartRequested()
        }
    }
}
