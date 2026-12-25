// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The choice to install what waits for time to pass, with what it gives up
// said right above it. Each update is its own choice: nothing keeps it.
ColumnLayout {
    id: skip

    property alias checked: box.checked

    spacing: 0
    onVisibleChanged: {
        if (!visible) {
            box.checked = false;
        }
    }

    QQC2.Label {
        objectName: "skipWarning"
        Layout.fillWidth: true
        text: KI18n.i18nc("@info", "Skipping the safety validation wait period removes protection against most severe (boot breaking) update issues. We suggest being familiar with your OS-rollback procedure before skipping these waiting periods. <a href=\"more\">More Info</a>")
        textFormat: Text.StyledText
        wrapMode: Text.Wrap
        onLinkActivated: moreInfo.open()

        HoverHandler {
            cursorShape: parent.hoveredLink !== "" ? Qt.PointingHandCursor : Qt.ArrowCursor
        }
    }
    QQC2.CheckBox {
        id: box

        objectName: "skipBox"
        Layout.fillWidth: true
        text: KI18n.i18nc("@option:check", "Skip the safety waiting period and install all.")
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
