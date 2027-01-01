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
    required property bool restartWithheld

    type: {
        switch (restartWithheld ? LastRun.Failed : lastRun.outcome) {
        case LastRun.Cancelled:
        case LastRun.Finished:
        case LastRun.Interrupted:
            return Kirigami.MessageType.Information;
        default:
            return Kirigami.MessageType.Error;
        }
    }
    text: problems.join("\n")
    // The message's own close button would leave it hidden for the next run.
    actions: Kirigami.Action {
        text: KI18n.i18nc("@action:button", "Dismiss")
        icon.name: "dialog-close"
        onTriggered: message.lastRun.dismissErrors()
    }
}
