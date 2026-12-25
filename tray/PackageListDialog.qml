// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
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
        open();
    }

    // Sized against the window, not the page it is declared in.
    parent: QQC2.Overlay.overlay
    preferredWidth: Kirigami.Units.gridUnit * 26
    // The dialog's scroll view does not follow the list as its rows come
    // in after it opens, so its height is the list's.
    preferredHeight: list.implicitHeight + (header?.height ?? 0) + (footer?.height ?? 0) + topPadding + bottomPadding
    standardButtons: QQC2.Dialog.Close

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
