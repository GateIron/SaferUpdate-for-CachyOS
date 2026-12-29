// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// Over the window while SaferUpdate installs its own new build, which then
// takes this one's place.
Kirigami.Dialog {
    parent: QQC2.Overlay.overlay
    title: KI18n.i18nc("@title:window", "SaferUpdate")
    showCloseButton: false
    closePolicy: QQC2.Popup.NoAutoClose
    standardButtons: QQC2.Dialog.NoButton
    padding: Kirigami.Units.largeSpacing
    preferredWidth: Kirigami.Units.gridUnit * 20

    ColumnLayout {
        spacing: Kirigami.Units.largeSpacing

        QQC2.Label {
            objectName: "selfUpdateText"
            Layout.fillWidth: true
            text: KI18n.i18nc("@info:status", "Self-updating before handling system updates…")
            wrapMode: Text.Wrap
        }
        QQC2.ProgressBar {
            Layout.fillWidth: true
            indeterminate: true
        }
    }
}
