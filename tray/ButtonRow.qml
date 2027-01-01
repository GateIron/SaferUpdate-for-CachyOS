// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Layouts
import org.kde.kirigami as Kirigami

// Buttons in a row, or one above the other where they do not fit in one: a
// toolbar would put the last of them in a menu.
GridLayout {
    id: row

    required property real availableWidth

    readonly property list<Item> shown: children.filter(button => button.visible)
    readonly property real rowWidth: shown.reduce((width, button) => width + button.implicitWidth, (shown.length - 1) * columnSpacing)

    columns: rowWidth <= availableWidth ? Math.max(1, shown.length) : 1
    columnSpacing: Kirigami.Units.smallSpacing
    rowSpacing: Kirigami.Units.smallSpacing
}
