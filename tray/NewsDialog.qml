// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The news that holds updates, and what to do about it.
Kirigami.Dialog {
    id: dialog

    required property bool mayAnswer

    // The plan's when this opened: an answer is about what was read.
    property list<var> news
    readonly property list<string> ids: news.map(notice => notice.id)

    signal allowed()
    signal updateRequested()

    function show(news: list<var>) {
        dialog.news = news;
        open();
    }

    parent: QQC2.Overlay.overlay
    title: KI18n.i18nc("@title:window", "News About These Updates")
    showCloseButton: false
    closePolicy: QQC2.Popup.CloseOnEscape
    // Its text, unwrapped, asks for any width.
    maximumWidth: Kirigami.Units.gridUnit * 26
    padding: Kirigami.Units.largeSpacing
    onAllowed: close()
    onUpdateRequested: close()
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
                objectName: "cancelNews"
                Layout.fillWidth: true
                text: KI18n.i18nc("@action:button", "Cancel")
                icon.name: "dialog-cancel"
                onClicked: dialog.close()
            }
            QQC2.Button {
                objectName: "allowNews"
                Layout.fillWidth: true
                text: KI18n.i18nc("@action:button", "Allow on Next Automatic Update")
                icon.name: "dialog-ok"
                enabled: dialog.mayAnswer
                onClicked: dialog.allowed()
            }
            QQC2.Button {
                objectName: "updateNews"
                Layout.fillWidth: true
                text: KI18n.i18nc("@action:button", "Update Now")
                icon.name: "system-software-update"
                enabled: dialog.mayAnswer
                onClicked: dialog.updateRequested()
            }
        }
    }

    ColumnLayout {
        spacing: Kirigami.Units.largeSpacing

        QQC2.Label {
            Layout.fillWidth: true
            text: KI18n.i18ncp("@info", "A notice was published that may need manual steps before some updates can install. Please read it before going on.",
                               "%1 notices were published that may need manual steps before some updates can install. Please read them before going on.", dialog.news.length)
            wrapMode: Text.Wrap
        }
        Repeater {
            model: dialog.news

            ColumnLayout {
                id: notice

                required property var modelData

                Layout.fillWidth: true
                spacing: Kirigami.Units.smallSpacing

                Kirigami.Separator {
                    Layout.fillWidth: true
                }
                Kirigami.Heading {
                    objectName: "noticeTitle"
                    Layout.fillWidth: true
                    level: 3
                    textFormat: Text.StyledText
                    text: notice.modelData.heading
                    wrapMode: Text.Wrap
                    onLinkActivated: link => Qt.openUrlExternally(link)

                    HoverHandler {
                        cursorShape: parent.hoveredLink !== "" ? Qt.PointingHandCursor : Qt.ArrowCursor
                    }
                }
                QQC2.Label {
                    Layout.fillWidth: true
                    text: KI18n.i18nc("@info %1 is who published the news, such as Arch Linux, %2 a date", "%1, %2",
                                      notice.modelData.publisher, notice.modelData.day)
                    font: Kirigami.Theme.smallFont
                    wrapMode: Text.Wrap
                }
                QQC2.Label {
                    Layout.fillWidth: true
                    visible: text !== ""
                    text: notice.modelData.holds
                    textFormat: Text.PlainText
                    wrapMode: Text.Wrap
                }
            }
        }
    }
}
