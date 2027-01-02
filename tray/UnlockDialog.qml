// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The warning before a person installs what is locked.
Kirigami.Dialog {
    id: dialog

    required property bool snapshots
    required property bool mayInstall

    // As the updates' unlocking told of it when this opened: what is confirmed
    // is what was read.
    property var update: ({ title: "", reasons: [], mayNotStart: false, ignored: false, adds: "", removes: "", picked: "" })

    signal confirmed()

    function show(update: var) {
        dialog.update = update;
        open();
    }

    component Paragraph: QQC2.Label {
        Layout.fillWidth: true
        visible: text !== ""
        horizontalAlignment: Text.AlignLeft
        wrapMode: Text.Wrap
    }

    parent: QQC2.Overlay.overlay
    title: KI18n.i18nc("@title:window %1 is an update", "Install %1 Anyway?", update.title)
    showCloseButton: false
    closePolicy: QQC2.Popup.CloseOnEscape
    // Its text, unwrapped, asks for any width.
    maximumWidth: Kirigami.Units.gridUnit * 26
    padding: Kirigami.Units.largeSpacing
    onConfirmed: close()
    footer: Item {
        implicitHeight: buttons.implicitHeight + 2 * dialog.padding

        ButtonRow {
            id: buttons

            availableWidth: parent.width - 2 * dialog.padding
            anchors {
                right: parent.right
                bottom: parent.bottom
                margins: dialog.padding
            }

            QQC2.Button {
                objectName: "cancelUnlock"
                Layout.fillWidth: true
                text: KI18n.i18nc("@action:button", "Cancel")
                icon.name: "dialog-cancel"
                onClicked: dialog.close()
            }
            QQC2.Button {
                objectName: "confirmUnlock"
                Layout.fillWidth: true
                text: KI18n.i18nc("@action:button", "Install Anyway")
                icon.name: "system-software-update"
                enabled: dialog.mayInstall
                onClicked: dialog.confirmed()
            }
        }
    }

    ColumnLayout {
        spacing: Kirigami.Units.largeSpacing

        // Never hidden: a dialog with nothing in it at first takes no height
        // for what comes later.
        Paragraph {
            visible: true
            text: dialog.update.reasons.join("<br/><br/>")
            textFormat: Text.StyledText
            onLinkActivated: link => Qt.openUrlExternally(link)

            HoverHandler {
                cursorShape: parent.hoveredLink !== "" ? Qt.PointingHandCursor : Qt.ArrowCursor
            }
        }
        Paragraph {
            objectName: "wayBack"
            text: !dialog.update.mayNotStart ? ""
                : dialog.snapshots ? KI18n.i18nc("@info", "If the computer does not start afterwards, choose the snapshot taken just before this update in the boot menu.")
                                   : KI18n.i18nc("@info", "There is no snapshot to go back to. If the computer does not start afterwards, you will need a USB drive with a Linux installer on it to repair it.")
        }
        Paragraph {
            text: dialog.update.ignored ? KI18n.i18nc("@info", "This installs it once. Your setting stays as it is.") : ""
        }
        Paragraph {
            text: dialog.update.adds === "" ? "" : KI18n.i18nc("@info %1 is one package or a list", "Also installs %1.", dialog.update.adds)
            textFormat: Text.PlainText
        }
        Paragraph {
            text: dialog.update.removes === "" ? "" : KI18n.i18nc("@info %1 is one package or a list", "Removes %1.", dialog.update.removes)
            textFormat: Text.PlainText
        }
    }
}
