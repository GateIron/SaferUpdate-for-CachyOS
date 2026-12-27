// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.coreaddons as KCoreAddons
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// A check or an update as it runs: its step, its downloads and installs.
ColumnLayout {
    id: section

    required property ServiceClient client
    required property RunProgress progress
    readonly property bool updating: client.state === ServiceClient.State.Updating

    spacing: Kirigami.Units.largeSpacing

    Kirigami.Heading {
        Layout.fillWidth: true
        text: {
            switch (section.client.state) {
            case ServiceClient.State.Checking:
                return KI18n.i18nc("@title", "Checking for Updates");
            case ServiceClient.State.RankingMirrors:
                return KI18n.i18nc("@title", "Ranking the Mirrors");
            case ServiceClient.State.TestingMirrors:
                return KI18n.i18nc("@title", "Testing the Mirrors");
            default:
                return KI18n.i18nc("@title", "Updating");
            }
        }
        wrapMode: Text.Wrap
    }
    QQC2.Label {
        objectName: "step"
        Layout.fillWidth: true
        text: section.progress.step !== "" ? section.progress.step : KI18n.i18nc("@info:status", "Starting…")
        wrapMode: Text.Wrap
    }
    QQC2.ProgressBar {
        Layout.fillWidth: true
        visible: !section.updating
        indeterminate: true
    }
    Kirigami.InlineMessage {
        objectName: "leaveOn"
        Layout.fillWidth: true
        type: Kirigami.MessageType.Warning
        text: KI18n.i18nc("@info", "Installing. Do not shut down your computer while the updates proceed. <b><i>Turning off your computer during the updates can leave your system un-bootable.</i></b>")
        visible: section.updating && !section.progress.cancellable
    }

    ColumnLayout {
        Layout.fillWidth: true
        visible: section.updating
        spacing: Kirigami.Units.smallSpacing

        RowLayout {
            QQC2.Label {
                text: KI18n.i18nc("@label", "Downloads")
                font.bold: true
            }
            QQC2.Label {
                objectName: "downloads"
                Layout.fillWidth: true
                horizontalAlignment: Text.AlignRight
                elide: Text.ElideLeft
                text: section.progress.downloadSize > 0
                      ? KI18n.i18nc("@info:status %1 and %2 are sizes, %3 a speed", "%1 of %2, %3/s",
                                    KCoreAddons.Format.formatByteSize(section.progress.downloaded, 1),
                                    KCoreAddons.Format.formatByteSize(section.progress.downloadSize, 1),
                                    KCoreAddons.Format.formatByteSize(section.progress.bytesPerSecond, 1))
                      : ""
            }
        }
        // A fraction rather than bytes: the desktop style draws its bar in
        // whole numbers that a large download would overflow.
        QQC2.ProgressBar {
            Layout.fillWidth: true
            value: section.progress.downloadSize > 0 ? section.progress.downloaded / section.progress.downloadSize : 0
        }
    }

    ColumnLayout {
        Layout.fillWidth: true
        visible: section.updating
        spacing: Kirigami.Units.smallSpacing

        RowLayout {
            QQC2.Label {
                text: KI18n.i18nc("@label", "Installs")
                font.bold: true
            }
            QQC2.Label {
                objectName: "installs"
                Layout.fillWidth: true
                horizontalAlignment: Text.AlignRight
                elide: Text.ElideLeft
                text: section.progress.packagesTotal > 0
                      ? KI18n.i18nc("@info:status %1 of %2 packages, %3 the package installing", "%1 of %2: %3",
                                    section.progress.packagesDone, section.progress.packagesTotal, section.progress.package)
                      : ""
            }
        }
        QQC2.ProgressBar {
            Layout.fillWidth: true
            value: section.progress.packagesTotal > 0 ? section.progress.packagesDone / section.progress.packagesTotal : 0
        }
    }

    QQC2.Button {
        objectName: "cancelButton"
        Layout.alignment: Qt.AlignRight
        text: KI18n.i18nc("@action:button stop the update", "Cancel")
        icon.name: "process-stop"
        enabled: section.progress.cancellable && !section.client.pending
        onClicked: section.client.cancel()

        QQC2.ToolTip.text: section.progress.cancellable
                           ? KI18n.i18nc("@info:tooltip", "Stop the update. Whatever has installed already stays.")
                           : KI18n.i18nc("@info:tooltip", "Packages are installing; the update will finish")
        QQC2.ToolTip.visible: hovered
        QQC2.ToolTip.delay: Kirigami.Units.toolTipDelay
    }
}
