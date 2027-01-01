// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// Two packages of which only one can stay, and what can be done about it.
Kirigami.InlineMessage {
    id: message

    // As the plan has it.
    required property var modelData
    required property bool mayInstall

    signal chosen(choice: var)
    signal skipped()

    // Where the other can go, what can be done says enough.
    readonly property bool neitherCanGo: !modelData.choices[0].may_be_made && !modelData.choices[1].may_be_made

    function neededBy(place: int): string {
        if (neitherCanGo && modelData.choices[place].computer_needs) {
            return "<br/>" + KI18n.i18nc("@info %1 is a package's number in the message above",
                                         "(%1) cannot be removed, because the computer needs it.", place + 1);
        }
        const needing = modelData.choices[place].needing;
        return needing === "" ? "" : "<br/>" + KI18n.i18nc("@info %1 is a package's number in the message above, %2 a package or a list",
                                                          "(%1) cannot be removed, because it is needed by %2.",
                                                          place + 1, needing);
    }

    // Why the update could not install once the package at `place` is gone.
    function blocked(place: int): string {
        const why = modelData.choices[place].blocked;
        return why === "" ? "" : "<br/>" + why;
    }

    // What else comes of the choice that `button` makes.
    function alsoInstalls(button: ConflictButton): string {
        const also = button.choice.also;
        return also === "" || !button.choice.may_be_made
            ? "" : "<br/>" + KI18n.i18nc("@info %1 is a button, %2 what it does besides", "%1: %2", button.text,
                                         KI18n.i18nc("@info %1 is one update or a list", "Also installs %1.", also));
    }

    objectName: "conflict"
    type: Kirigami.MessageType.Warning
    visible: true
    text: KI18n.i18nc("@info %1 and %2 are packages",
                      "<b>(1) %1</b> could not be updated because it conflicts with <b>(2) %2</b>. Both cannot be updated.",
                      modelData.package, modelData.with) + neededBy(0) + neededBy(1) + blocked(0) + blocked(1) + alsoInstalls(removeFirst) + alsoInstalls(removeSecond)
    // Not its own actions, which would leave only the first choice in sight
    // where the window is narrow.
    bottomPadding: topPadding + buttons.height + Kirigami.Units.smallSpacing

    ButtonRow {
        id: buttons

        availableWidth: message.availableWidth
        anchors {
            right: parent.right
            bottom: parent.bottom
            margins: message.topPadding
        }

        ConflictButton {
            id: removeFirst

            objectName: "removeFirst"
            choice: message.modelData.choices[0]
            text: choice.installs.length > 0 ? KI18n.i18nc("@action:button", "Remove (1) and Update (2)")
                                             : KI18n.i18nc("@action:button", "Remove (1) and Keep (2)")
        }
        ConflictButton {
            id: removeSecond

            objectName: "removeSecond"
            choice: message.modelData.choices[1]
            text: choice.installs.length > 0 ? KI18n.i18nc("@action:button", "Remove (2) and Update (1)")
                                             : KI18n.i18nc("@action:button", "Remove (2) and Keep (1)")
        }
        QQC2.Button {
            objectName: "skipConflict"
            Layout.fillWidth: true
            text: KI18n.i18nc("@action:button", "Skip These")
            icon.name: "dialog-cancel"
            onClicked: message.skipped()
        }
    }

    component ConflictButton: QQC2.Button {
        required property var choice

        Layout.fillWidth: true
        visible: choice.may_be_made
        enabled: message.mayInstall
        icon.name: "system-software-update"
        onClicked: message.chosen(choice)
    }
}
