// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The packages behind a number in the window's sentences: one list, or a
// few under lines that say what each holds.
Kirigami.Dialog {
    id: dialog

    // Each a {title, packages} for PackageRows.
    property list<var> sections

    function show(title: string, sections: list<var>) {
        dialog.title = title;
        dialog.sections = sections;
        (contentItem as QQC2.ScrollView).QQC2.ScrollBar.vertical.position = 0;
        open();
    }

    // Sized against the window, not the page it is declared in.
    parent: QQC2.Overlay.overlay
    preferredWidth: Kirigami.Units.gridUnit * 26
    // The dialog's scroll view does not follow the list as its rows come
    // in after it opens, so its height is the list's.
    preferredHeight: list.implicitHeight + (header?.height ?? 0) + (footer?.height ?? 0) + topPadding + bottomPadding
    standardButtons: QQC2.Dialog.Close
    customFooterActions: Kirigami.Action {
        objectName: "copyList"
        text: KI18n.i18nc("@action:button", "Copy All")
        icon.name: "edit-copy"
        onTriggered: Clipboard.copy([dialog.title, ...dialog.sections.filter(section => section.packages.count > 0)
            .map(section => section.packages.text(section.title))])
    }

    // Nor does what it scrolls over, without which a list longer than the
    // window stops at its first rows, with no bar to say there are more.
    Binding {
        target: dialog.contentItem
        property: "contentHeight"
        value: list.implicitHeight
    }
    ColumnLayout {
        id: list

        spacing: Kirigami.Units.largeSpacing

        Repeater {
            model: dialog.sections

            delegate: PackageRows {
                required property var modelData

                Layout.fillWidth: true
                Layout.margins: Kirigami.Units.largeSpacing
                title: modelData.title
                packages: modelData.packages
            }
        }
    }
}
