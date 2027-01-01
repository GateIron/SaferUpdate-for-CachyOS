// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

Kirigami.ScrollablePage {
    id: page

    required property ServiceClient client
    readonly property bool ready: client.idle && !client.pending
    readonly property bool allRecommended: client.waits.every(wait => wait.days === wait.recommended)
    // The days chosen and not saved, by the wait's name.
    property var chosen: ({})
    readonly property bool changed: Object.keys(chosen).length > 0

    function days(name: string): int {
        return chosen[name] ?? client.waits.find(wait => wait.name === name)?.days ?? 0;
    }

    function choose(wait: var, days: int) {
        const chosen = Object.assign({}, page.chosen);
        if (days === wait.days) {
            delete chosen[wait.name];
        } else {
            chosen[wait.name] = days;
        }
        page.chosen = chosen;
    }

    function revert() {
        chosen = {};
        if (!allRecommended) {
            setRecommended();
        }
    }

    function setRecommended() {
        const waits = {};
        client.waits.forEach(wait => waits[wait.name] = wait.recommended);
        client.setWaits(waits);
    }

    function save() {
        // All of them, so that none stays fixed in the settings at today's
        // recommendation.
        if (client.waits.every(wait => days(wait.name) === wait.recommended)) {
            setRecommended();
        } else {
            client.setWaits(chosen);
        }
    }

    function heading(name: string): string {
        switch (name) {
        case "kernels":
            return KI18n.i18nc("@title:group a wait", "Kernels and Graphics Drivers");
        case "foundation":
            return KI18n.i18nc("@title:group a wait", "System Foundation");
        case "desktop":
            return KI18n.i18nc("@title:group a wait", "Desktop and Shared Libraries");
        case "aur":
            return KI18n.i18nc("@title:group a wait", "AUR Packages That Are New Here or Have a New Maintainer");
        case "security_fixes":
            return KI18n.i18nc("@title:group a wait", "Security Fixes to Kernels and Graphics Drivers");
        case "later_versions":
            return KI18n.i18nc("@title:group a wait", "The Version After One with a Reported Problem");
        }
        return name;
    }

    // What a shorter wait risks. The figures are from replays of the years up to
    // December 2026.
    function risk(name: string): string {
        switch (name) {
        case "kernels":
            return KI18n.i18nc("@info", "In a replay of five years, 43 versions later reported to keep computers from starting installed with no wait, and 11 with 14 days.");
        case "foundation":
            return KI18n.i18nc("@info", "The C library, systemd, mkinitcpio and the bootloaders. In a replay of ten years, 29 versions that turned out to have a problem installed with a wait of 1 day, and 25 with 7 days.");
        case "desktop":
            return KI18n.i18nc("@info", "KDE, Qt and Mesa. In a replay of ten years, 66 versions that turned out to have a problem installed with a wait of 1 day, and 54 with 7 days.");
        case "aur":
            return KI18n.i18nc("@info", "With a shorter wait, malware is more likely to install before it is found and removed.");
        case "security_fixes":
            return KI18n.i18nc("@info", "With a shorter wait, a fix that keeps a computer from starting is more likely to install before that is reported.");
        case "later_versions":
            return KI18n.i18nc("@info", "With a shorter wait, a version that still has the problem is more likely to install before that is reported.");
        }
        return "";
    }

    title: KI18n.i18nc("@title:window", "How Long Updates Wait")
    // In line with the page of updates.
    leftPadding: Math.max(Kirigami.Units.gridUnit, Math.round((width - Kirigami.Units.gridUnit * 48) / 2))
    rightPadding: leftPadding

    header: Kirigami.InlineMessage {
        objectName: "waitsError"
        position: Kirigami.InlineMessage.Position.Header
        type: Kirigami.MessageType.Error
        visible: text !== ""
        text: page.client.settingsProblem || page.client.error
    }

    footer: QQC2.ToolBar {
        position: QQC2.ToolBar.Footer
        leftPadding: page.leftPadding
        rightPadding: page.rightPadding
        topPadding: Kirigami.Units.largeSpacing
        bottomPadding: Kirigami.Units.largeSpacing

        contentItem: RowLayout {
            spacing: Kirigami.Units.largeSpacing

            Item {
                Layout.fillWidth: true
            }
            QQC2.Button {
                objectName: "revertWaits"
                text: KI18n.i18nc("@action:button", "Revert to Defaults")
                icon.name: "edit-undo"
                enabled: page.ready && (page.changed || !page.allRecommended)
                onClicked: page.revert()
            }
            QQC2.Button {
                objectName: "saveWaits"
                text: KI18n.i18nc("@action:button", "Save")
                icon.name: "document-save"
                enabled: page.ready && page.changed
                highlighted: true
                // Plasma's style draws the highlight only of a default button.
                Accessible.defaultButton: true
                onClicked: page.save()
            }
        }
    }

    Connections {
        target: page.client

        function onWaitsChanged() {
            page.chosen = {};
        }
    }

    ColumnLayout {
        spacing: Kirigami.Units.gridUnit

        Repeater {
            objectName: "waitRows"
            model: page.client.waits

            ColumnLayout {
                id: row

                required property var modelData
                readonly property string name: modelData.name
                property alias box: box

                Layout.fillWidth: true
                spacing: Kirigami.Units.smallSpacing

                Kirigami.Heading {
                    id: heading

                    Layout.fillWidth: true
                    level: 3
                    text: page.heading(row.name)
                    wrapMode: Text.Wrap
                }
                RowLayout {
                    spacing: Kirigami.Units.largeSpacing

                    QQC2.SpinBox {
                        id: box

                        from: row.modelData.least
                        // A security fix never waits longer than another build.
                        to: row.name === "security_fixes" ? Math.min(row.modelData.most, page.days("kernels")) : row.modelData.most
                        value: Math.min(page.days(row.name), to)
                        enabled: page.ready
                        editable: false
                        textFromValue: (value, locale) => KI18n.i18ncp("@item:valuesuffix", "%1 day", "%1 days", value)
                        Accessible.name: heading.text
                        onValueModified: page.choose(row.modelData, value)
                    }
                    QQC2.Label {
                        Layout.fillWidth: true
                        text: KI18n.i18ncp("@info", "Recommended: %1 day", "Recommended: %1 days", row.modelData.recommended)
                        color: Kirigami.Theme.disabledTextColor
                        wrapMode: Text.Wrap
                    }
                }
                QQC2.Label {
                    Layout.fillWidth: true
                    text: page.risk(row.name)
                    wrapMode: Text.Wrap
                }
            }
        }
    }
}
