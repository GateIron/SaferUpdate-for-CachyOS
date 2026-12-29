// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtCore
import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The updates by category, each with a box to choose it: all of them, a
// category, or one with what it needs.
ColumnLayout {
    id: section

    required property UpdateChoice updates

    // A box that shows the model's state: a click only asks for another.
    component Box: QQC2.CheckBox {
        tristate: true
        nextCheckState: () => checkState
    }

    spacing: Kirigami.Units.smallSpacing

    Settings {
        id: kept

        property bool bySize: false

        category: "Updates"
    }
    Binding {
        section.updates.bySize: kept.bySize
    }

    RowLayout {
        Layout.fillWidth: true
        // Over the boxes of the categories, whose arrows come first.
        Layout.leftMargin: Kirigami.Units.iconSizes.medium + spacing
        spacing: Kirigami.Units.smallSpacing

        Box {
            objectName: "allBox"
            visible: section.updates.selectableCount > 0
            Layout.alignment: Qt.AlignTop
            checkState: section.updates.checkState
            Accessible.name: allTitle.text
            Accessible.description: allDetail.text
            onClicked: section.updates.toggleAll()
        }
        ColumnLayout {
            Layout.fillWidth: true
            visible: section.updates.selectableCount > 0
            spacing: 0

            QQC2.Label {
                id: allTitle

                Layout.fillWidth: true
                text: KI18n.i18nc("@option:check", "All Updates")
                font.bold: true
                wrapMode: Text.Wrap

                TapHandler {
                    onTapped: section.updates.toggleAll()
                }
            }
            QQC2.Label {
                id: allDetail

                objectName: "allDetail"
                Layout.fillWidth: true
                text: {
                    const count = KI18n.i18nc("@info how many updates are chosen", "%1 of %2 selected", section.updates.selectedCount, section.updates.selectableCount);
                    return section.updates.recommended ? KI18n.i18nc("@info two notes, side by side", "%1 · %2", count, KI18n.i18nc("@info the choice SaferUpdate makes", "Recommended"))
                                                       : count;
                }
                font: Kirigami.Theme.smallFont
                wrapMode: Text.Wrap
            }
        }
        Item {
            Layout.fillWidth: true
            visible: section.updates.selectableCount === 0
        }
        QQC2.Label {
            id: sortLabel

            text: KI18n.i18nc("@label:listbox", "Sort by:")
        }
        QQC2.ComboBox {
            objectName: "sort"
            model: [KI18n.i18nc("@item:inlistbox sort by", "Name"), KI18n.i18nc("@item:inlistbox sort by", "Size")]
            currentIndex: kept.bySize ? 1 : 0
            Accessible.name: sortLabel.text
            onActivated: index => kept.bySize = index === 1
        }
    }

    Repeater {
        objectName: "choiceRows"
        model: section.updates

        delegate: RowLayout {
            id: row

            required property int index
            required property int kind
            required property string title
            required property string detail
            required property string size
            required property int checkState
            required property bool selectable
            required property int members
            required property bool open
            readonly property bool isCategory: kind === UpdateChoice.Category
            readonly property bool isPackage: kind === UpdateChoice.Package

            function choose() {
                if (selectable) {
                    section.updates.toggle(index);
                } else if (isCategory) {
                    section.updates.toggleOpen(index);
                }
            }

            Layout.fillWidth: true
            Layout.topMargin: isCategory ? Kirigami.Units.largeSpacing : 0
            Layout.leftMargin: isCategory ? 0 : Kirigami.Units.iconSizes.medium + spacing + (isPackage ? Kirigami.Units.gridUnit * 3 : Kirigami.Units.gridUnit)
            spacing: Kirigami.Units.smallSpacing

            QQC2.ToolButton {
                Layout.alignment: Qt.AlignTop
                // In line with the box, which is not as tall.
                Layout.topMargin: Math.round((rowBox.implicitHeight - Kirigami.Units.iconSizes.medium) / 2)
                Layout.preferredWidth: Kirigami.Units.iconSizes.medium
                Layout.preferredHeight: Kirigami.Units.iconSizes.medium
                visible: row.isCategory
                display: QQC2.AbstractButton.IconOnly
                icon.name: row.open ? "arrow-down" : LayoutMirroring.enabled ? "arrow-left" : "arrow-right"
                text: row.open ? KI18n.i18nc("@action:button %1 is a category of updates", "Hide %1", row.title)
                               : KI18n.i18nc("@action:button %1 is a category of updates", "Show %1", row.title)
                onClicked: section.updates.toggleOpen(row.index)
            }
            Box {
                id: rowBox

                Layout.alignment: Qt.AlignTop
                // Blocked as a whole has nothing to choose.
                visible: !row.isPackage && !(row.isCategory && !row.selectable)
                enabled: row.selectable
                checkState: row.checkState
                Accessible.name: row.title
                Accessible.description: [row.size, Clipboard.plain(row.detail)].filter(text => text !== "").join("\n")
                onClicked: row.choose()
            }
            ColumnLayout {
                Layout.fillWidth: true
                spacing: 0

                RowLayout {
                    Layout.fillWidth: true
                    spacing: Kirigami.Units.largeSpacing

                    QQC2.Label {
                        Layout.fillWidth: true
                        text: row.title
                        textFormat: Text.PlainText
                        font.bold: row.isCategory
                        wrapMode: Text.Wrap

                        TapHandler {
                            onTapped: row.choose()
                        }
                    }
                    QQC2.Label {
                        Layout.alignment: Qt.AlignTop
                        visible: text !== ""
                        text: row.size
                        textFormat: Text.PlainText
                    }
                }
                QQC2.Label {
                    Layout.fillWidth: true
                    visible: text !== ""
                    text: row.detail
                    textFormat: Text.StyledText
                    font: Kirigami.Theme.smallFont
                    wrapMode: Text.Wrap
                    onLinkActivated: link => Qt.openUrlExternally(link)

                    HoverHandler {
                        cursorShape: parent.hoveredLink !== "" ? Qt.PointingHandCursor : Qt.ArrowCursor
                    }
                }
                Kirigami.LinkButton {
                    visible: !row.isCategory && row.members > 0
                    text: row.open ? KI18n.i18nc("@action:button", "Hide packages")
                                   : KI18n.i18ncp("@action:button", "%1 package, installed together", "%1 packages, installed together", row.members)
                    font: Kirigami.Theme.smallFont
                    onClicked: section.updates.toggleOpen(row.index)
                }
            }
        }
    }
}
