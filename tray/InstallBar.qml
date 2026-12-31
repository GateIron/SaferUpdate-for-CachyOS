// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

QQC2.ToolBar {
    id: bar

    required property UpdateChoice updates
    required property ServiceClient client
    required property real sidePadding
    readonly property int selected: updates.selectedCount
    readonly property int validated: updates.validatedCount
    // Why nothing can be installed, or empty.
    readonly property string obstacle: client.pending ? KI18n.i18nc("@info:tooltip", "Waiting for an answer to the last request.")
                                     : client.settingsProblem !== "" ? KI18n.i18nc("@info:tooltip", "Updates are paused until the settings are put right.")
                                     : selected === 0 ? KI18n.i18nc("@info:tooltip", "No updates are selected.") : ""

    // A disabled button takes no hover, so the item around it says why it
    // cannot.
    component InstallButton: Item {
        id: holder

        required property string name
        required property string obstacle
        required property string help
        property alias text: button.text
        property alias icon: button.icon
        property bool primary: false

        signal clicked()

        implicitWidth: button.implicitWidth
        implicitHeight: button.implicitHeight

        HoverHandler {
            id: hover
        }
        QQC2.Button {
            id: button

            objectName: holder.name
            anchors.fill: parent
            enabled: holder.obstacle === ""
            highlighted: holder.primary
            // Plasma's style draws the highlight only of a default button.
            Accessible.defaultButton: holder.primary
            Accessible.description: tip.text
            onClicked: holder.clicked()
        }
        QQC2.ToolTip {
            id: tip

            objectName: holder.name + "Tip"
            text: holder.obstacle || holder.help
            visible: hover.hovered || button.visualFocus
            delay: Kirigami.Units.toolTipDelay
        }
    }

    position: QQC2.ToolBar.Footer
    // In line with the page above.
    leftPadding: sidePadding
    rightPadding: sidePadding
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
            visible: bar.updates.aurRisky > 0
            text: KI18n.i18ncp("@info", "%1 selected AUR update has traits associated with an increased risk of malware, and has not completed its validation period. Waiting for validation reduces the risk of malware.",
                               "%1 selected AUR updates have traits associated with an increased risk of malware, and have not completed their validation period. Waiting for validation reduces the risk of malware.", bar.updates.aurRisky)
            wrapMode: Text.Wrap
        }
        QQC2.Label {
            objectName: "unprovenWarning"
            Layout.fillWidth: true
            visible: bar.updates.aurUnproven > 0
            text: KI18n.i18ncp("@info", "%1 selected AUR update has not completed its validation period. Waiting for validation reduces the risk of malware.",
                               "%1 selected AUR updates have not completed their validation period. Waiting for validation reduces the risk of malware.", bar.updates.aurUnproven)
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
        RowLayout {
            Layout.alignment: Qt.AlignRight
            spacing: Kirigami.Units.largeSpacing

            InstallButton {
                name: "installSelected"
                text: KI18n.i18nc("@action:button", "Install Selected")
                obstacle: bar.obstacle || (bar.selected > bar.validated ? "" : KI18n.i18nc("@info:tooltip", "Every selected update is validated."))
                help: KI18n.i18nc("@info:tooltip", "Includes selected updates with known risk factors.")
                onClicked: bar.client.install(bar.updates.picked())
            }
            InstallButton {
                name: "installValidated"
                text: KI18n.i18nc("@action:button", "Install Validated")
                icon.name: "system-software-update"
                primary: true
                obstacle: bar.obstacle || (bar.validated > 0 ? "" : KI18n.i18nc("@info:tooltip", "No selected update is validated."))
                help: KI18n.i18nc("@info:tooltip", "Of selected updates, install the lower risk ones.")
                // Not the update of every night, which would add what has
                // become ready since this was shown.
                onClicked: bar.client.install(bar.updates.pickedValidated())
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
        subtitle: {
            if (Distribution.measured) {
                return KI18n.i18nc("@info", "CachyOS is built from many components that are developed by different independent developers. These components must be synchronized by version and against supported graphics and motherboard hardware drivers. Errors of synchronization (and other errors) broke the boot sequence for some hardware combinations about 35 times in the last year analyzed, with 6 of those cases affecting many users. We at GateIron estimate that a typical home user on a basic automated daily update is likely to experience a severe issue requiring rollback of the update about once per year.\n\nThe vast majority of these issues are reported within 2 weeks. Allowing SaferUpdate to look for issues for 14 days before updating kernels and graphics drivers (7 days for other core components) should prevent nearly all such issues from affecting a computer. Because any reported issue can hold multiple significant components, updates may be delayed for a few weeks. However, most updates will complete cleanly about every 3 days.");
            }
            if (Distribution.name !== "") {
                return KI18n.i18nc("@info %1 is a Linux distribution", "%1 is built from many components that are developed by different independent developers. These components must be synchronized by version and against supported graphics and motherboard hardware drivers. Errors of synchronization (and other errors) can break the boot sequence for some hardware combinations.\n\nAllowing SaferUpdate to look for reported issues for 14 days before updating kernels and graphics drivers (7 days for other core components) helps prevent such issues from affecting a computer. Because any reported issue can hold multiple significant components, updates may be delayed for a few weeks.", Distribution.name);
            }
            return KI18n.i18nc("@info", "Arch-based Linux distros are built from many components that are developed by different independent developers. These components must be synchronized by version and against supported graphics and motherboard hardware drivers. Errors of synchronization (and other errors) can break the boot sequence for some hardware combinations.\n\nAllowing SaferUpdate to look for reported issues for 14 days before updating kernels and graphics drivers (7 days for other core components) helps prevent such issues from affecting a computer. Because any reported issue can hold multiple significant components, updates may be delayed for a few weeks.");
        }
        standardButtons: QQC2.Dialog.Close
    }
}
