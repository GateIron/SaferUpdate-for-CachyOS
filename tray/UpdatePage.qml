// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The window's page: the countdown, or the operation running, or else the
// last update in numbers, what is left, and the controls to update.
Kirigami.ScrollablePage {
    id: page

    required property Backend backend
    // KAboutData, for the About page.
    required property var aboutData
    readonly property ServiceClient client: backend.client
    readonly property Plan plan: backend.plan
    readonly property bool idle: client.state === ServiceClient.State.Idle
    readonly property bool countingDown: client.state === ServiceClient.State.Countdown

    title: KI18n.i18nc("@title", "Updates")

    actions: [
        Kirigami.Action {
            objectName: "checkAction"
            text: KI18n.i18nc("@action:button", "Check Now")
            icon.name: "view-refresh"
            enabled: page.idle && !page.client.pending
            onTriggered: page.client.check()
        },
        Kirigami.Action {
            objectName: "aboutAction"
            text: KI18n.i18nc("@action:button", "About SaferUpdate")
            icon.name: "help-about"
            displayHint: Kirigami.DisplayHint.AlwaysHide
            onTriggered: (page.Kirigami.PageStack.pageStack as Kirigami.PageRow).layers.push(aboutPage)
        }
    ]

    header: Kirigami.InlineMessage {
        objectName: "callError"
        position: Kirigami.InlineMessage.Position.Header
        type: Kirigami.MessageType.Error
        visible: page.client.error !== ""
        text: page.client.error
        showCloseButton: true
    }

    Component {
        id: aboutPage

        Kirigami.AboutPage {
            objectName: "aboutPage"
            aboutData: page.aboutData
        }
    }

    PackageListDialog {
        id: listDialog

        objectName: "listDialog"
    }
    // Each plan is its own choice whether to skip the wait.
    Connections {
        target: page.plan

        function onChanged() {
            skip.checked = false;
        }
    }

    ColumnLayout {
        spacing: Kirigami.Units.gridUnit

        Kirigami.InlineMessage {
            objectName: "serviceWarnings"
            Layout.fillWidth: true
            type: Kirigami.MessageType.Warning
            visible: page.client.warnings.length > 0
            text: page.client.warnings.join("\n")
        }
        CountdownSection {
            objectName: "countdown"
            Layout.fillWidth: true
            visible: page.countingDown
            client: page.client
        }
        ProgressSection {
            objectName: "progress"
            Layout.fillWidth: true
            visible: !page.idle && !page.countingDown
            client: page.client
            progress: page.backend.progress
        }

        Kirigami.PlaceholderMessage {
            objectName: "notChecked"
            Layout.fillWidth: true
            visible: page.idle && !page.plan.valid && !page.backend.lastRun.valid
            icon.name: "update-none"
            text: KI18n.i18nc("@info:placeholder", "Not Checked for Updates Yet")
        }
        LastRunSection {
            objectName: "lastRun"
            Layout.fillWidth: true
            // A run that found nothing to install says no more than the plan.
            visible: page.idle && page.backend.lastRun.valid
                     && !(page.plan.valid && page.backend.lastRun.outcome === LastRun.NothingToInstall)
            lastRun: page.backend.lastRun
            status: page.backend.status
            session: page.backend.session
            onListRequested: (title, sections) => listDialog.show(title, sections)
        }
        RemainingSection {
            objectName: "remaining"
            Layout.fillWidth: true
            visible: page.idle && page.plan.valid
            plan: page.plan
            onListRequested: (title, sections) => listDialog.show(title, sections)
        }

        SkipWait {
            id: skip

            objectName: "skipWait"
            Layout.fillWidth: true
            visible: page.idle && page.plan.valid && page.plan.liftedBySkip > 0
        }
        // A disabled button takes no hover, so the item around it says why.
        Item {
            Layout.alignment: Qt.AlignRight
            implicitWidth: updateButton.implicitWidth
            implicitHeight: updateButton.implicitHeight
            visible: page.idle && page.plan.valid && (page.plan.readyCount > 0 || skip.visible)

            HoverHandler {
                id: updateHover
            }
            QQC2.Button {
                id: updateButton

                objectName: "updateButton"
                anchors.fill: parent
                text: KI18n.i18nc("@action:button", "Update")
                icon.name: "system-software-update"
                highlighted: true
                enabled: !page.client.pending && (page.plan.readyCount > 0 || (skip.visible && skip.checked))
                onClicked: {
                    page.client.update(skip.visible && skip.checked);
                    skip.checked = false;
                }
            }
            QQC2.ToolTip {
                objectName: "updateBlocked"
                text: page.client.pending ? KI18n.i18nc("@info:tooltip", "Waiting for an answer to the last request.")
                                          : KI18n.i18nc("@info:tooltip", "Everything left waits for safety validation. Tick the box above to install it anyway.")
                visible: updateHover.hovered && !updateButton.enabled
                delay: Kirigami.Units.toolTipDelay
            }
        }

        Kirigami.Separator {
            Layout.fillWidth: true
            visible: page.idle
        }
        ScheduleRow {
            objectName: "schedule"
            Layout.fillWidth: true
            visible: page.idle
            client: page.client
        }
    }
}
