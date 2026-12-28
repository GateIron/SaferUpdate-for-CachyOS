// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import QtQuick.Templates as T
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The window's page: the countdown, or the operation running, or else the
// last update in numbers, what is left, and the controls to update.
Kirigami.ScrollablePage {
    id: page

    required property Backend backend
    // KAboutData, for the About page.
    required property var aboutData
    readonly property ServiceClient client: backend.client
    readonly property Plan plan: backend.plan
    readonly property bool idle: client.state === ServiceClient.State.Idle
    readonly property bool countingDown: client.state === ServiceClient.State.Countdown
    // What waits for a person's approval, from the plan or, with none, from
    // the last run's record.
    readonly property var setAside: plan.valid ? plan.setAside : backend.lastRun.setAside
    readonly property string setAsideShown: plan.valid ? plan.setAsideShown : backend.lastRun.setAsideShown
    // What was put off with Not Now, which shows again only should it change.
    property string putOff: ""
    readonly property var inTheWay: plan.valid ? plan.inTheWay : backend.lastRun.inTheWay
    // Those kept with Keep It and Skip, by what was shown.
    property list<string> skipped: []
    // The settings' problem closed with Cancel, which shows again only
    // should it change.
    property string closedProblem: ""

    // Who published a news item, by where it is.
    function publisher(link: string): string {
        return link.startsWith("https://cachyos.org/") ? "CachyOS" : "Arch Linux";
    }

    // Text from elsewhere, such as a feed's title, as rich text shows it.
    function escaped(text: string): string {
        return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
    }

    // A feed's links are opened only on the web, never as a file or a
    // program's own scheme.
    function isWeb(link: string): bool {
        return link.startsWith("https://");
    }

    // What item shows, from the top down, as plain text. Its controls are
    // left out.
    function textsIn(item: Item): list<string> {
        if (!item.visible || item instanceof T.AbstractButton) {
            return [];
        }
        if (item instanceof PackageRows) {
            const rows = item as PackageRows;
            return [rows.packages.text(rows.title)];
        }
        if (item instanceof Kirigami.InlineMessage) {
            return [Clipboard.plain((item as Kirigami.InlineMessage).text)];
        }
        if (item instanceof Text) {
            return [Clipboard.plain((item as Text).text)];
        }
        const texts = [];
        for (const child of item.children) {
            texts.push(...textsIn(child));
        }
        return texts;
    }

    title: KI18n.i18nc("@title", "Updates")

    actions: [
        Kirigami.Action {
            objectName: "checkAction"
            text: KI18n.i18nc("@action:button", "Check Now")
            icon.name: "view-refresh"
            enabled: page.idle && !page.client.pending
            onTriggered: page.client.check()
        },
        Kirigami.Action {
            objectName: "copyAction"
            text: KI18n.i18nc("@action:button", "Copy All")
            icon.name: "edit-copy"
            displayHint: Kirigami.DisplayHint.AlwaysHide
            onTriggered: Clipboard.copy([...page.textsIn(page.header), ...page.textsIn(content)])
        },
        Kirigami.Action {
            objectName: "aboutAction"
            text: KI18n.i18nc("@action:button", "About SaferUpdate")
            icon.name: "help-about"
            displayHint: Kirigami.DisplayHint.AlwaysHide
            onTriggered: (page.Kirigami.PageStack.pageStack as Kirigami.PageRow).layers.push(aboutPage)
        }
    ]

    header: ColumnLayout {
        spacing: 0

        Kirigami.InlineMessage {
            objectName: "settingsProblem"
            Layout.fillWidth: true
            position: Kirigami.InlineMessage.Position.Header
            type: Kirigami.MessageType.Error
            visible: page.client.settingsProblem !== "" && page.client.settingsProblem !== page.closedProblem
            text: page.client.settingsProblem
            actions: [
                // Only a problem in the person's own file can be set aside.
                Kirigami.Action {
                    objectName: "revertSettings"
                    visible: page.client.settingsProblem.includes("saferupdate.conf")
                    text: KI18n.i18nc("@action:button", "Revert to Defaults")
                    icon.name: "edit-undo"
                    enabled: !page.client.pending
                    onTriggered: page.client.revertSettings()
                },
                Kirigami.Action {
                    objectName: "closeProblem"
                    text: KI18n.i18nc("@action:button", "Cancel")
                    icon.name: "dialog-cancel"
                    onTriggered: page.closedProblem = page.client.settingsProblem
                }
            ]
        }
        Kirigami.InlineMessage {
            objectName: "callError"
            Layout.fillWidth: true
            position: Kirigami.InlineMessage.Position.Header
            type: Kirigami.MessageType.Error
            visible: page.client.error !== ""
            text: page.client.error
            showCloseButton: true
        }
    }

    Component {
        id: aboutPage

        AboutPage {
            objectName: "aboutPage"
            aboutData: page.aboutData
        }
    }

    PackageListDialog {
        id: listDialog

        objectName: "listDialog"
    }
    // Each plan is its own choice whether to skip the wait.
    Connections {
        target: page.plan

        function onChanged() {
            skip.checked = false;
        }
    }

    ColumnLayout {
        id: content

        spacing: Kirigami.Units.gridUnit

        Kirigami.InlineMessage {
            objectName: "serviceWarnings"
            Layout.fillWidth: true
            type: Kirigami.MessageType.Warning
            visible: page.client.warnings.length > 0
            text: page.client.warnings.join("\n")
        }
        Kirigami.InlineMessage {
            objectName: "news"
            Layout.fillWidth: true
            type: Kirigami.MessageType.Warning
            visible: page.idle && page.plan.news.length > 0
            text: KI18n.i18nc("@info %1 is who published the news, such as Arch Linux, %2 a list of links to news items",
                              "%1 news specifies manual steps with this update. This can be very important, and it is not something we can automate. Please read the news and do what is necessary. When this is handled and you want to proceed with regular updates, click 'Proceed with Updates'.<br/>%2",
                              [...new Set(page.plan.news.map(item => page.publisher(item.link)))].join(", "),
                              page.plan.news.map(item => page.isWeb(item.link) ? "<a href=\"%1\">%2</a>".arg(page.escaped(item.link)).arg(page.escaped(item.title))
                                                                              : page.escaped(item.title)).join("<br/>"))
            onLinkActivated: link => {
                if (page.isWeb(link)) {
                    Qt.openUrlExternally(link);
                }
            }
            actions: [
                Kirigami.Action {
                    objectName: "openNews"
                    text: KI18n.i18nc("@action:button", "Open News in Browser")
                    icon.name: "internet-web-browser"
                    onTriggered: page.plan.news.filter(item => page.isWeb(item.link)).forEach(item => Qt.openUrlExternally(item.link))
                },
                Kirigami.Action {
                    objectName: "acknowledgeNews"
                    text: KI18n.i18nc("@action:button", "Proceed with Updates")
                    icon.name: "dialog-ok"
                    enabled: !page.client.pending
                    onTriggered: page.client.acknowledgeNews(page.plan.news.map(item => item.id))
                }
            ]
        }
        Kirigami.InlineMessage {
            objectName: "setAside"
            Layout.fillWidth: true
            type: Kirigami.MessageType.Information
            visible: page.idle && page.setAside.length > 0 && page.setAsideShown !== page.putOff
            text: KI18n.i18ncp("@info %2 is a list of packages, one a line, each with why it waits",
                               "1 AUR update is on hold. It will install automatically once validated, or you can install it now.<br/>%2",
                               "%1 AUR updates are on hold. They will install automatically once validated, or you can install them now.<br/>%2",
                               page.setAside.length,
                               page.setAside.map(held => KI18n.i18nc("@item a package and why it waits", "• %1 — %2",
                                                                     page.escaped(held.name), held.why)).join("<br/>"))
            actions: [
                Kirigami.Action {
                    objectName: "installSetAside"
                    text: KI18n.i18nc("@action:button", "Install Now")
                    icon.name: "dialog-ok"
                    enabled: !page.client.pending && page.client.settingsProblem === ""
                    onTriggered: page.client.installSetAside(page.setAsideShown)
                },
                Kirigami.Action {
                    objectName: "notNow"
                    text: KI18n.i18nc("@action:button", "Not Now")
                    icon.name: "dialog-cancel"
                    onTriggered: page.putOff = page.setAsideShown
                }
            ]
        }
        Repeater {
            objectName: "removalOffers"
            model: page.idle ? page.inTheWay.filter(held => !page.skipped.includes(held.shown)) : []

            delegate: Kirigami.InlineMessage {
                id: removal

                required property var modelData

                Layout.fillWidth: true
                type: Kirigami.MessageType.Warning
                visible: true
                text: KI18n.i18nc("@item a package and why it waits", "%1 — %2", page.escaped(modelData.name), modelData.why)
                actions: [
                    Kirigami.Action {
                        text: KI18n.i18nc("@action:button", "Remove It and Install")
                        icon.name: "dialog-ok"
                        enabled: !page.client.pending && page.client.settingsProblem === ""
                        onTriggered: page.client.installSetAside(removal.modelData.shown)
                    },
                    Kirigami.Action {
                        text: KI18n.i18nc("@action:button", "Keep It and Skip")
                        icon.name: "dialog-cancel"
                        onTriggered: page.skipped = [...page.skipped, removal.modelData.shown]
                    }
                ]
            }
        }
        CountdownSection {
            objectName: "countdown"
            Layout.fillWidth: true
            visible: page.countingDown
            client: page.client
        }
        ProgressSection {
            objectName: "progress"
            Layout.fillWidth: true
            visible: !page.idle && !page.countingDown
            client: page.client
            progress: page.backend.progress
        }

        Kirigami.PlaceholderMessage {
            objectName: "notChecked"
            Layout.fillWidth: true
            visible: page.idle && !page.plan.valid && !page.backend.lastRun.valid
            icon.name: "update-none"
            text: KI18n.i18nc("@info:placeholder", "Not Checked for Updates Yet")
        }
        LastRunSection {
            objectName: "lastRun"
            Layout.fillWidth: true
            // A run that found nothing to install says no more than the plan.
            visible: page.idle && page.backend.lastRun.valid
                     && !(page.plan.valid && page.backend.lastRun.outcome === LastRun.NothingToInstall)
            lastRun: page.backend.lastRun
            status: page.backend.status
            session: page.backend.session
            onListRequested: (title, sections) => listDialog.show(title, sections)
        }
        RemainingSection {
            objectName: "remaining"
            Layout.fillWidth: true
            visible: page.idle && page.plan.valid
            plan: page.plan
            onListRequested: (title, sections) => listDialog.show(title, sections)
        }

        SkipWait {
            id: skip

            objectName: "skipWait"
            Layout.fillWidth: true
            visible: page.idle && page.plan.valid && page.plan.liftedBySkip > 0
        }
        // A disabled button takes no hover, so the item around it says why.
        Item {
            Layout.alignment: Qt.AlignRight
            implicitWidth: updateButton.implicitWidth
            implicitHeight: updateButton.implicitHeight
            visible: page.idle && page.plan.valid && (page.plan.readyCount > 0 || skip.visible)

            HoverHandler {
                id: updateHover
            }
            QQC2.Button {
                id: updateButton

                objectName: "updateButton"
                anchors.fill: parent
                text: KI18n.i18nc("@action:button", "Update")
                icon.name: "system-software-update"
                highlighted: true
                enabled: !page.client.pending && page.client.settingsProblem === "" && (page.plan.readyCount > 0 || (skip.visible && skip.checked))
                onClicked: {
                    page.client.update(skip.visible && skip.checked);
                    skip.checked = false;
                }
            }
            QQC2.ToolTip {
                objectName: "updateBlocked"
                text: page.client.pending ? KI18n.i18nc("@info:tooltip", "Waiting for an answer to the last request.")
                    : page.client.settingsProblem !== "" ? KI18n.i18nc("@info:tooltip", "Updates are paused until the settings are put right.")
                    : KI18n.i18nc("@info:tooltip", "Everything left waits for safety validation. Tick the box above to install it anyway.")
                visible: updateHover.hovered && !updateButton.enabled
                delay: Kirigami.Units.toolTipDelay
            }
        }

        Kirigami.Separator {
            Layout.fillWidth: true
            visible: page.idle
        }
        ScheduleRow {
            objectName: "schedule"
            Layout.fillWidth: true
            visible: page.idle
            client: page.client
        }
    }
}
