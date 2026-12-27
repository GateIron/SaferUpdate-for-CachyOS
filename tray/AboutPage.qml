// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// What this is, whose it is and what it is built with. Kirigami's own page
// shows the license as a row that reads as a setting, and what an
// application is built with spread over as many rows.
Kirigami.ScrollablePage {
    id: page

    // KAboutData.
    required property var aboutData

    title: KI18n.i18nc("@title:window %1 is the application", "About %1", aboutData.displayName)

    component Link: Kirigami.UrlButton {
        Layout.alignment: Qt.AlignLeft
    }

    ColumnLayout {
        spacing: Kirigami.Units.gridUnit

        RowLayout {
            spacing: Kirigami.Units.gridUnit

            Kirigami.Icon {
                Layout.alignment: Qt.AlignTop
                implicitWidth: Kirigami.Units.iconSizes.huge
                implicitHeight: Kirigami.Units.iconSizes.huge
                source: "system-software-update"
            }
            ColumnLayout {
                spacing: Kirigami.Units.smallSpacing

                Kirigami.Heading {
                    Layout.fillWidth: true
                    text: page.aboutData.displayName + " " + page.aboutData.version
                    wrapMode: Text.Wrap
                }
                QQC2.Label {
                    objectName: "copyright"
                    Layout.fillWidth: true
                    text: page.aboutData.copyrightStatement
                    wrapMode: Text.Wrap
                }
            }
        }
        QQC2.Label {
            Layout.fillWidth: true
            text: page.aboutData.shortDescription
            wrapMode: Text.Wrap
        }
        RowLayout {
            spacing: Kirigami.Units.gridUnit

            Link {
                text: KI18n.i18nc("@action:button", "Website")
                url: page.aboutData.homepage
            }
            Link {
                text: KI18n.i18nc("@action:button", "Report a Bug")
                url: page.aboutData.bugAddress
            }
            Link {
                text: KI18n.i18nc("@action:button", "License (GPL v3)")
                url: "https://www.gnu.org/licenses/gpl-3.0.html"
            }
        }
        ColumnLayout {
            spacing: Kirigami.Units.smallSpacing

            Kirigami.Heading {
                level: 3
                text: KI18n.i18nc("@title what the application is built with", "Built With")
            }
            QQC2.Label {
                Layout.fillWidth: true
                text: Kirigami.Settings.information.join("\n")
                wrapMode: Text.Wrap
            }
        }
    }
}
