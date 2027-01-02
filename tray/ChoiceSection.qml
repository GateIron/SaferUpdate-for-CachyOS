// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtCore
import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The updates by category, as a table, each with a box to choose it.
ColumnLayout {
    id: section

    required property UpdateChoice updates
    // How far the page is scrolled past the top of this.
    required property real scrolled
    required property bool mayInstall
    readonly property alias heading: heading

    // Too narrow for a column of versions, which go under the names.
    readonly property bool narrow: width < Kirigami.Units.gridUnit * 34
    readonly property real versionWidth: Math.round(width * 0.3)
    readonly property real sizeWidth: Math.min(Math.round(width * 0.3), Math.ceil(Math.max(downloaded.advanceWidth, atLeast.advanceWidth)))
    readonly property real sidePadding: Kirigami.Units.largeSpacing
    readonly property real columnSpacing: Kirigami.Units.largeSpacing

    // picked is as the service's Install takes it.
    signal installRequested(picked: string)
    // To install what is locked, as the updates' unlocking tells of it.
    signal unlockRequested(update: var)
    // By choosing what news holds.
    signal newsRequested()

    function sortBy(bySize: bool) {
        kept.reversed = kept.bySize === bySize && !kept.reversed;
        kept.bySize = bySize;
    }

    // A box that shows the model's state: a click only asks for another.
    component Box: QQC2.CheckBox {
        tristate: true
        nextCheckState: () => checkState
    }

    component Heading: QQC2.AbstractButton {
        id: title

        required property bool sorted
        required property bool largestFirst
        property int alignment: Qt.AlignLeft

        padding: Kirigami.Units.smallSpacing
        Accessible.role: Accessible.ColumnHeader
        Accessible.onPressAction: click()
        Accessible.description: !sorted ? ""
                                        : largestFirst ? KI18n.i18nc("@info:whatsthis how a column is sorted", "Sorted in descending order")
                                                       : KI18n.i18nc("@info:whatsthis how a column is sorted", "Sorted in ascending order")
        contentItem: RowLayout {
            spacing: Kirigami.Units.smallSpacing

            Item {
                Layout.fillWidth: true
                visible: title.alignment === Qt.AlignRight
            }
            QQC2.Label {
                text: title.text
                font.bold: true
            }
            Kirigami.Icon {
                Layout.preferredWidth: Kirigami.Units.iconSizes.small
                Layout.preferredHeight: Kirigami.Units.iconSizes.small
                visible: title.sorted
                source: title.largestFirst ? "arrow-down-symbolic" : "arrow-up-symbolic"
            }
            Item {
                Layout.fillWidth: true
                visible: title.alignment === Qt.AlignLeft
            }
        }
        background: Rectangle {
            radius: Kirigami.Units.cornerRadius
            color: Qt.alpha(Kirigami.Theme.hoverColor, title.down ? 0.4 : title.hovered ? 0.2 : 0)
            border.width: title.visualFocus ? 1 : 0
            border.color: Kirigami.Theme.focusColor
        }
    }

    spacing: 0

    Settings {
        id: kept

        property bool bySize: false
        property bool reversed: false

        category: "Updates"
    }
    Binding {
        section.updates.bySize: kept.bySize
        section.updates.reversed: kept.reversed
    }
    FontMetrics {
        id: line
    }
    TextMetrics {
        id: downloaded

        text: KI18n.i18nc("@info %1 is a size", "Downloaded (%1)", "888.8 MiB")
    }
    TextMetrics {
        id: atLeast

        text: KI18n.i18nc("@info %1 is a size", "At least %1", "888.8 MiB")
    }

    // Stays at the top of the page while the rows scroll under it.
    Rectangle {
        id: heading

        objectName: "tableHeading"
        Layout.fillWidth: true
        implicitHeight: headings.implicitHeight + 2 * Kirigami.Units.smallSpacing
        z: 1
        color: Kirigami.Theme.backgroundColor
        transform: Translate {
            y: Math.max(0, Math.min(section.scrolled, section.height - heading.height))
        }

        // What scrolls under it is not clicked through it.
        MouseArea {
            anchors.fill: parent
        }
        ColumnLayout {
            id: headings

            anchors {
                left: parent.left
                right: parent.right
                verticalCenter: parent.verticalCenter
                // Over the boxes of the categories, whose arrows come first.
                leftMargin: section.sidePadding + Kirigami.Units.iconSizes.medium + Kirigami.Units.smallSpacing
                // Its text over the sizes, and its frame around the text.
                rightMargin: section.sidePadding - Kirigami.Units.smallSpacing
            }
            spacing: 0

            RowLayout {
                spacing: 0

                Box {
                    id: allBox

                    objectName: "allBox"
                    visible: section.updates.selectableCount > 0
                    checkState: section.updates.checkState
                    Accessible.name: KI18n.i18nc("@option:check", "All Updates")
                    Accessible.description: allDetail.text
                    onClicked: section.updates.toggleAll()

                    QQC2.ToolTip.text: Accessible.name
                    QQC2.ToolTip.visible: hovered
                    QQC2.ToolTip.delay: Kirigami.Units.toolTipDelay
                }
                Heading {
                    objectName: "sortByName"
                    Layout.fillWidth: true
                    text: KI18n.i18nc("@title:column", "Update")
                    sorted: !kept.bySize
                    largestFirst: kept.reversed
                    onClicked: section.sortBy(false)
                }
                QQC2.Label {
                    Layout.leftMargin: section.columnSpacing
                    Layout.preferredWidth: section.versionWidth
                    visible: !section.narrow
                    text: KI18n.i18nc("@title:column", "Version")
                    horizontalAlignment: Text.AlignLeft
                    font.bold: true
                }
                Heading {
                    objectName: "sortBySize"
                    Layout.leftMargin: section.columnSpacing - Kirigami.Units.smallSpacing
                    Layout.preferredWidth: section.sizeWidth + 2 * Kirigami.Units.smallSpacing
                    text: KI18n.i18nc("@title:column", "Size")
                    sorted: kept.bySize
                    largestFirst: !kept.reversed
                    alignment: Qt.AlignRight
                    onClicked: section.sortBy(true)
                }
            }
            QQC2.Label {
                id: allDetail

                objectName: "allDetail"
                Layout.fillWidth: true
                Layout.leftMargin: allBox.width + Kirigami.Units.smallSpacing
                visible: section.updates.selectableCount > 0
                text: {
                    const count = KI18n.i18nc("@info how many updates are chosen", "%1 of %2 selected", section.updates.selectedCount, section.updates.selectableCount);
                    return section.updates.recommended ? KI18n.i18nc("@info two notes, side by side", "%1 · %2", count, KI18n.i18nc("@info the choice SaferUpdate makes", "Recommended"))
                                                       : count;
                }
                horizontalAlignment: Text.AlignLeft
                font: Kirigami.Theme.smallFont
                wrapMode: Text.Wrap
            }
        }
        Kirigami.Separator {
            anchors {
                left: parent.left
                right: parent.right
                bottom: parent.bottom
            }
        }
    }

    Repeater {
        objectName: "choiceRows"
        model: section.updates

        delegate: Rectangle {
            id: row

            required property int index
            required property int kind
            required property string title
            required property string version
            required property string detail
            required property string size
            required property int checkState
            required property bool selectable
            required property bool awaitsNews
            required property int members
            required property bool open
            required property bool shaded
            required property bool nested
            required property bool locked
            readonly property bool isCategory: kind === UpdateChoice.Category
            readonly property bool isPackage: kind === UpdateChoice.Package
            readonly property bool isBuilds: kind === UpdateChoice.Builds
            readonly property bool isProvider: kind === UpdateChoice.Provider

            function choose() {
                if (selectable) {
                    section.updates.toggle(index);
                } else if (awaitsNews) {
                    section.newsRequested();
                } else if (isCategory) {
                    section.updates.toggleOpen(index);
                }
            }

            Layout.fillWidth: true
            Layout.topMargin: isCategory && index > 0 ? Kirigami.Units.largeSpacing : 0
            implicitHeight: cells.implicitHeight + 2 * Kirigami.Units.smallSpacing
            color: hover.hovered ? Qt.alpha(Kirigami.Theme.hoverColor, 0.2)
                                 : shaded ? Kirigami.Theme.alternateBackgroundColor : "transparent"

            HoverHandler {
                id: hover
            }
            TapHandler {
                onTapped: row.choose()
            }
            Kirigami.Separator {
                anchors {
                    left: parent.left
                    right: parent.right
                    top: parent.top
                }
                visible: row.isCategory && row.index > 0
            }
            RowLayout {
                id: cells

                anchors {
                    left: parent.left
                    right: parent.right
                    verticalCenter: parent.verticalCenter
                    leftMargin: section.sidePadding + (row.isCategory ? 0 : Kirigami.Units.iconSizes.medium + spacing + (row.isPackage || row.isProvider ? Kirigami.Units.gridUnit * 3 + Kirigami.Units.largeSpacing : Kirigami.Units.gridUnit) + (row.isBuilds || row.nested ? rowBox.implicitWidth + spacing : 0))
                    rightMargin: section.sidePadding
                }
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
                    visible: !row.isPackage && !row.isBuilds && !row.isProvider && !(row.isCategory && !row.selectable)
                    enabled: row.selectable || row.awaitsNews
                    checkState: row.checkState
                    Accessible.name: row.title
                    Accessible.description: [row.version, row.size, Clipboard.plain(row.detail)].filter(text => text !== "").join("\n")
                    onClicked: row.choose()
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    Layout.alignment: Qt.AlignTop
                    // Its first line in line with the box, which is taller.
                    Layout.topMargin: Math.max(0, Math.round((rowBox.implicitHeight - line.height) / 2))
                    Layout.bottomMargin: Layout.topMargin
                    spacing: 0

                    RowLayout {
                        Layout.fillWidth: true
                        spacing: section.columnSpacing

                        ColumnLayout {
                            Layout.fillWidth: true
                            Layout.alignment: Qt.AlignTop
                            spacing: 0

                            QQC2.Label {
                                Layout.fillWidth: true
                                text: row.title
                                textFormat: Text.PlainText
                                horizontalAlignment: Text.AlignLeft
                                font.bold: row.isCategory
                                wrapMode: Text.Wrap
                            }
                            QQC2.Label {
                                Layout.fillWidth: true
                                visible: section.narrow && text !== ""
                                text: row.version
                                textFormat: Text.PlainText
                                horizontalAlignment: Text.AlignLeft
                                wrapMode: Text.Wrap
                            }
                        }
                        QQC2.Label {
                            Layout.alignment: Qt.AlignTop
                            Layout.preferredWidth: section.versionWidth
                            visible: !section.narrow && !row.isCategory && !row.isBuilds && !row.isProvider
                            text: row.version
                            textFormat: Text.PlainText
                            horizontalAlignment: Text.AlignLeft
                            wrapMode: Text.Wrap
                        }
                        QQC2.Label {
                            Layout.alignment: Qt.AlignTop
                            // With no column to line up, no wider than it needs.
                            Layout.preferredWidth: section.narrow ? implicitWidth : section.sizeWidth
                            Layout.maximumWidth: Math.round(section.width * 0.42)
                            text: row.size
                            textFormat: Text.PlainText
                            horizontalAlignment: Text.AlignRight
                            wrapMode: Text.Wrap
                        }
                    }
                    QQC2.Label {
                        Layout.fillWidth: true
                        visible: text !== ""
                        text: row.detail
                        textFormat: Text.StyledText
                        horizontalAlignment: Text.AlignLeft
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
                    QQC2.Button {
                        objectName: "installLocked"
                        Layout.topMargin: Kirigami.Units.smallSpacing
                        visible: row.locked
                        enabled: section.mayInstall
                        text: KI18n.i18nc("@action:button", "Install Anyway")
                        icon.name: "system-software-update"
                        Accessible.name: KI18n.i18nc("@action:button %1 is an update", "Install %1 Anyway", row.title)
                        onClicked: section.unlockRequested(section.updates.unlocking(row.index))
                    }
                }
                QQC2.Button {
                    objectName: "installProvider"
                    visible: row.isProvider
                    enabled: section.mayInstall
                    text: KI18n.i18nc("@action:button", "Install")
                    icon.name: "system-software-update"
                    Accessible.name: KI18n.i18nc("@action:button %1 is a package", "Install %1", row.title)
                    onClicked: section.installRequested(section.updates.pickedWith(row.index))
                }
            }
        }
    }
}
