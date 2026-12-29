// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The scheduled update: on or off, and its time. Each change asks for an
// administrator's password, so a time is sent once the arrows stop.
RowLayout {
    id: row

    required property ServiceClient client
    // One sentence for translators, the time where %1 stands in it: split
    // around the time, the words go either side of the time's box.
    readonly property list<string> sentence: KI18n.i18nc("@option:check %1 is a time of day, chosen in a box", "Update automatically every night at %1", "\u0001").split("\u0001")

    function clock(minutes: int): string {
        return new Date(2000, 0, 1, Math.floor(minutes / 60), minutes % 60).toLocaleTimeString(Qt.locale(), Locale.ShortFormat);
    }

    spacing: Kirigami.Units.smallSpacing

    QQC2.Switch {
        id: toggle

        objectName: "scheduleSwitch"
        // Its text wraps rather than widen a narrow window's page.
        Layout.fillWidth: true
        Layout.maximumWidth: Math.ceil(implicitWidth)
        text: row.sentence[0].trim()
        checked: row.client.scheduleEnabled
        enabled: !row.client.pending
        onToggled: {
            row.client.setSchedule(checked, time.value);
            checked = Qt.binding(() => row.client.scheduleEnabled);
        }
    }
    QQC2.SpinBox {
        id: time

        objectName: "scheduleTime"
        from: 0
        to: 23 * 60 + 30
        stepSize: 30
        wrap: true
        editable: false
        value: row.client.scheduleTime
        textFromValue: (value, locale) => row.clock(value)
        onValueModified: send.restart()
    }
    QQC2.Label {
        visible: text !== ""
        text: row.sentence.length > 1 ? row.sentence[1].trim() : ""
    }

    Timer {
        id: send

        interval: 1500
        onTriggered: {
            if (row.client.scheduleEnabled) {
                row.client.setSchedule(true, time.value);
            }
        }
    }
    Connections {
        target: row.client

        function onScheduleChanged() {
            time.value = row.client.scheduleTime;
        }

        function onFailed(operation: int) {
            if (operation === ServiceClient.Operation.SetSchedule) {
                send.stop();
                time.value = row.client.scheduleTime;
            }
        }
    }
}
