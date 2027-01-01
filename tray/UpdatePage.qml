// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import QtQuick.Templates as T
import org.kde.coreaddons as KCoreAddons
import org.kde.ki18n
import org.kde.kirigami as Kirigami

Kirigami.ScrollablePage {
    id: page

    required property Backend backend
    // KAboutData, for the About page.
    required property var aboutData
    readonly property ServiceClient client: backend.client
    readonly property Plan plan: backend.plan
    readonly property RunningPrograms running: backend.running
    readonly property bool idle: client.idle || updatingItself
    // Shown as when idle, under the dialog that says so.
    readonly property bool updatingItself: client.state === ServiceClient.State.UpdatingItself
    readonly property bool countingDown: client.state === ServiceClient.State.Countdown
    // The settings' problem closed with Cancel, which shows again only
    // should it change.
    property string closedProblem: ""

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

    // As plain text, from the top down, without its controls.
    function textsIn(item: Item): list<string> {
        if (!item.visible || item instanceof T.AbstractButton) {
            return [];
        }
        if (item instanceof ChoiceSection) {
            const choices = (item as ChoiceSection).updates;
            return choices.count > 0 ? [choices.text()] : [];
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

    function isIn(item: Item, root: Item): bool {
        while (item && item !== root) {
            item = item.parent;
        }
        return item !== null;
    }

    // Scrolls just enough to show what the keyboard has moved to.
    function reveal(item: Item) {
        // What takes text has the focus the same, however it came by it.
        if (!isIn(item, content) || (item as T.Control)?.visualFocus === false || (choices.scrolled > 0 && isIn(item, choices.heading))) {
            return;
        }
        const margin = Kirigami.Units.gridUnit;
        // The table's heading covers what is under it at the top.
        const covered = isIn(item, choices.heading) ? 0 : isIn(item, choices) ? choices.heading.height : 0;
        const place = item.mapToItem(flickable.contentItem, 0, 0).y;
        const top = place - margin - covered;
        const bottom = place + item.height + margin;
        const lowest = Math.max(flickable.originY, flickable.originY + flickable.contentHeight - flickable.height);
        const shown = Math.min(top, Math.max(flickable.contentY, bottom - flickable.height));
        flickable.contentY = Math.max(flickable.originY, Math.min(lowest, shown));
    }

    readonly property Item focused: Window.activeFocusItem
    onFocusedChanged: reveal(focused)

    title: KI18n.i18nc("@title", "Updates")
    // No wider than a line is easy to follow across.
    leftPadding: Math.max(Kirigami.Units.gridUnit, Math.round((width - Kirigami.Units.gridUnit * 48) / 2))
    rightPadding: leftPadding

    actions: [
        Kirigami.Action {
            id: checkAction

            objectName: "checkAction"
            text: KI18n.i18nc("@action:button", "Check Now")
            icon.name: "view-refresh"
            enabled: page.idle && !page.updatingItself && !page.client.pending
            onTriggered: page.client.check()
            // Drawn as a button, not flat as the title bar draws its own.
            displayComponent: QQC2.Button {
                objectName: "checkButton"
                // With the action itself it would stay down once clicked.
                text: checkAction.text
                icon.name: checkAction.icon.name
                enabled: checkAction.enabled
                onClicked: checkAction.trigger()
            }
        },
        Kirigami.Action {
            objectName: "copyAction"
            text: KI18n.i18nc("@action:button", "Copy All")
            icon.name: "edit-copy"
            displayHint: Kirigami.DisplayHint.AlwaysHide
            onTriggered: Clipboard.copy([...page.textsIn(page.header), ...page.textsIn(content), ...page.textsIn(page.footer)])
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

    // Under the list rather than in it, so that what a click selects, and what
    // it risks, stays in sight.
    footer: InstallBar {
        objectName: "installBar"
        visible: page.idle && updates.selectableCount > 0
        updates: page.plan.updates
        client: page.client
        sidePadding: page.leftPadding
    }

    Component {
        id: aboutPage

        AboutPage {
            objectName: "aboutPage"
            aboutData: page.aboutData
        }
    }

    Component {
        id: waitsPage

        WaitsPage {
            objectName: "waitsPage"
            client: page.client
        }
    }

    PackageListDialog {
        id: listDialog

        objectName: "listDialog"
    }

    SelfUpdateDialog {
        objectName: "selfUpdateDialog"
        visible: page.updatingItself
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
        Repeater {
            objectName: "conflicts"
            model: page.idle ? page.plan.conflicts : []

            ConflictMessage {
                Layout.fillWidth: true
                mayInstall: !page.client.pending && page.client.settingsProblem === ""
                onChosen: choice => page.client.install(page.plan.pickedFor(choice))
                onSkipped: page.plan.skip(modelData)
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
        Kirigami.InlineMessage {
            objectName: "outdatedMessage"
            Layout.fillWidth: true
            // A restart of the computer restarts these too.
            visible: page.idle && page.running.outdated !== "" && !page.backend.status.restartNeeded
            type: Kirigami.MessageType.Information
            text: KI18n.i18nc("@info %1 is a list, such as Firefox, Kate, and your desktop",
                              "Some updated programs are running. To complete their updates, restart: %1.", page.running.outdated)
            actions: Kirigami.Action {
                visible: page.running.desktopOutdated
                text: KI18n.i18nc("@action:button", "Restart the Computer")
                icon.name: "system-reboot-update"
                onTriggered: page.backend.session.restart()
            }
        }
        QQC2.Label {
            objectName: "checked"
            Layout.fillWidth: true
            visible: page.idle && page.plan.valid
            text: KI18n.i18nc("@info %1 is when, such as today at 3:00 AM", "Checked %1", KCoreAddons.Format.formatRelativeDateTime(page.plan.created, Locale.ShortFormat))
            wrapMode: Text.Wrap
        }
        Kirigami.Heading {
            objectName: "upToDate"
            Layout.fillWidth: true
            visible: page.idle && page.plan.valid && page.plan.updates.count === 0
            text: KI18n.i18nc("@title", "Up to Date")
            wrapMode: Text.Wrap
        }
        ChoiceSection {
            id: choices

            objectName: "choices"
            Layout.fillWidth: true
            visible: page.idle && updates.count > 0
            updates: page.plan.updates
            scrolled: page.flickable.contentY - page.topPadding - y
            mayInstall: !page.client.pending && page.client.settingsProblem === ""
            onInstallRequested: picked => page.client.install(picked)
        }
        PackageRows {
            objectName: "removalRows"
            Layout.fillWidth: true
            // With all that is validated; what else is chosen says its own.
            visible: page.idle && packages.count > 0 && page.plan.updates.everyValidated
            title: KI18n.i18nc("@label", "To be removed, being in the way:")
            packages: page.plan.removals
        }
        Kirigami.InlineMessage {
            objectName: "planWarnings"
            Layout.fillWidth: true
            visible: page.idle && page.plan.warnings.length > 0
            type: Kirigami.MessageType.Warning
            text: page.plan.warnings.join("\n")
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
        QQC2.Button {
            objectName: "openWaits"
            visible: page.idle && page.client.waits.length > 0
            text: KI18n.i18nc("@action:button opens the page of that name", "How Long Updates Wait")
            icon.name: "chronometer"
            onClicked: (page.Kirigami.PageStack.pageStack as Kirigami.PageRow).layers.push(waitsPage)
        }
    }
}
