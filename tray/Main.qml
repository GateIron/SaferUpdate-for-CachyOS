// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import org.kde.ki18n
import org.kde.kirigami as Kirigami

Kirigami.ApplicationWindow {
    id: root

    required property Backend backend
    required property var aboutData

    title: KI18n.i18nc("@title:window", "SaferUpdate")
    width: Kirigami.Units.gridUnit * 50
    height: Kirigami.Units.gridUnit * 40
    minimumWidth: Kirigami.Units.gridUnit * 22
    minimumHeight: Kirigami.Units.gridUnit * 20
    // Shown when asked for, not as the tray starts with the session.
    visible: false

    onVisibleChanged: {
        root.backend.running.watching = visible;
        if (visible) {
            root.backend.client.refresh();
        }
    }

    pageStack.initialPage: UpdatePage {
        backend: root.backend
        aboutData: root.aboutData
    }
}
