// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// What went wrong in the last update and still matters.
Kirigami.InlineMessage {
    id: message

    required property LastRun lastRun
    required property list<string> problems

    function heading(): string {
        switch (lastRun.outcome) {
        case LastRun.Failed:
            return KI18n.i18nc("@info %1 is when, such as 2027/01/01 at 03:05 AM", "The update on %1 failed:", lastRun.when);
        case LastRun.Refused:
            return KI18n.i18nc("@info %1 is when, such as 2027/01/01 at 03:05 AM", "The update on %1 was refused:", lastRun.when);
        case LastRun.Installed:
            return KI18n.i18nc("@info %1 is when, such as 2027/01/01 at 03:05 AM", "The update on %1 had problems:", lastRun.when);
        case LastRun.NothingToInstall:
            return KI18n.i18nc("@info", "An earlier update had problems:");
        default:
            return "";
        }
    }

    type: {
        switch (lastRun.outcome) {
        case LastRun.Cancelled:
        case LastRun.Finished:
        case LastRun.Interrupted:
            return Kirigami.MessageType.Information;
        default:
            return Kirigami.MessageType.Error;
        }
    }
    text: [heading(), ...problems].filter(line => line !== "").join("\n")
    // The message's own close button would leave it hidden for the next run.
    actions: Kirigami.Action {
        text: KI18n.i18nc("@action:button", "Dismiss")
        icon.name: "dialog-close"
        onTriggered: message.lastRun.dismissErrors()
    }
}
