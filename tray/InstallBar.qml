// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// What the last click changed besides, what the choice risks, and the button
// that installs it.
QQC2.ToolBar {
    id: bar

    required property UpdateChoice updates
    required property ServiceClient client
    readonly property int selected: updates.selectedCount

    position: QQC2.ToolBar.Footer
    // In line with the page above.
    leftPadding: Kirigami.Units.gridUnit
    rightPadding: Kirigami.Units.gridUnit
    topPadding: Kirigami.Units.largeSpacing
    bottomPadding: Kirigami.Units.largeSpacing

    contentItem: ColumnLayout {
        spacing: Kirigami.Units.largeSpacing

        QQC2.Label {
            objectName: "consequences"
            Layout.fillWidth: true
            visible: text !== ""
            text: bar.updates.consequences
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
        }
        QQC2.Label {
            objectName: "malwareWarning"
            Layout.fillWidth: true
            visible: bar.updates.aurSkipped > 0
            text: KI18n.i18ncp("@info", "%1 selected AUR update has not been validated, and may contain malware.",
                               "%1 selected AUR updates have not been validated, and may contain malware.", bar.updates.aurSkipped)
            color: Kirigami.Theme.negativeTextColor
            wrapMode: Text.Wrap
        }
        QQC2.Label {
            objectName: "skipWarning"
            Layout.fillWidth: true
            visible: bar.updates.coreSkipped > 0
            text: KI18n.i18nc("@info", "Skipping the safety validation wait period removes protection against most severe (boot breaking) update issues. We suggest being familiar with your OS-rollback procedure before skipping these waiting periods. <a href=\"more\">More Info</a>")
            textFormat: Text.StyledText
            wrapMode: Text.Wrap
            onLinkActivated: moreInfo.open()

            HoverHandler {
                cursorShape: parent.hoveredLink !== "" ? Qt.PointingHandCursor : Qt.ArrowCursor
            }
        }
        // A disabled button takes no hover, so the item around it says why.
        Item {
            Layout.alignment: Qt.AlignRight
            implicitWidth: button.implicitWidth
            implicitHeight: button.implicitHeight

            HoverHandler {
                id: hover
            }
            QQC2.Button {
                id: button

                objectName: "updateButton"
                anchors.fill: parent
                text: bar.selected > 0 ? KI18n.i18ncp("@action:button", "Install %1 Update", "Install %1 Updates", bar.selected)
                                       : KI18n.i18nc("@action:button", "Install Updates")
                icon.name: "system-software-update"
                highlighted: true
                enabled: !bar.client.pending && bar.client.settingsProblem === "" && bar.selected > 0
                onClicked: {
                    if (bar.updates.recommended) {
                        bar.client.update(false);
                    } else {
                        bar.client.install(bar.updates.picked());
                    }
                }
            }
            QQC2.ToolTip {
                objectName: "updateBlocked"
                text: bar.client.pending ? KI18n.i18nc("@info:tooltip", "Waiting for an answer to the last request.")
                    : bar.client.settingsProblem !== "" ? KI18n.i18nc("@info:tooltip", "Updates are paused until the settings are put right.")
                    : KI18n.i18nc("@info:tooltip", "No updates are selected.")
                visible: hover.hovered && !button.enabled
                delay: Kirigami.Units.toolTipDelay
            }
        }
    }

    Kirigami.PromptDialog {
        id: moreInfo

        objectName: "moreInfo"
        parent: QQC2.Overlay.overlay
        // Its text, unwrapped, asks for any width, which would take the
        // window's from edge to edge.
        maximumWidth: Kirigami.Units.gridUnit * 26
        title: KI18n.i18nc("@title:window", "Why Updates Wait")
        subtitle: KI18n.i18nc("@info", "CachyOS is built from many components that are developed by different independent developers. These components must be synchronized by version and against supported graphics and motherboard hardware drivers. Errors of synchronization (and other errors) broke the boot sequence for some hardware combinations about 35 times in the last year analyzed, with 6 of those cases affecting many users. We at GateIron estimate that a typical home user on a basic automated daily update is likely to experience a severe issue requiring rollback of the update about once per year.\n\nThe vast majority of these issues are reported within 2 weeks. Allowing SaferUpdate to look for issues for 14 days before updating kernels and graphics drivers (7 days for other core components) should prevent nearly all such issues from affecting a computer. Because any reported issue can hold multiple significant components, updates may be delayed for a few weeks. However, most updates will complete cleanly about every 3 days.")
        standardButtons: QQC2.Dialog.Close
    }
}
