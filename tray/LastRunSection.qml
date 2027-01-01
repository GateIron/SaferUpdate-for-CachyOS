// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.coreaddons as KCoreAddons
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// The last update in numbers, each a link to its list.
ColumnLayout {
    id: section

    required property LastRun lastRun
    required property Status status
    required property Session session
    readonly property int coreCount: lastRun.delayed.count + lastRun.reported.count

    // A title and PackageListDialog's sections.
    signal listRequested(string title, list<var> sections)

    function headline(): string {
        switch (lastRun.outcome) {
        case LastRun.Installed:
            return lastRun.installed.count === 0 && lastRun.removals.count > 0 ? KI18n.i18nc("@title", "Removed")
                                                                               : KI18n.i18nc("@title", "Update Installed");
        case LastRun.Cancelled:
            return KI18n.i18nc("@title", "Update Cancelled");
        case LastRun.Refused:
            return KI18n.i18nc("@title", "Update Refused");
        case LastRun.Failed:
            return KI18n.i18nc("@title", "Update Failed");
        case LastRun.Finished:
            return KI18n.i18nc("@title", "Interrupted Update Finished");
        case LastRun.Interrupted:
            return KI18n.i18nc("@title", "Interrupted Update, Nothing Changed");
        default:
            return lastRun.held.count > 0 ? KI18n.i18nc("@title", "Nothing Installed") : KI18n.i18nc("@title", "Up to Date");
        }
    }

    function sentence(): string {
        const installed = lastRun.installed.count;
        const held = lastRun.held.count;
        const sentences = [];
        if (installed > 0) {
            sentences.push(KI18n.i18ncp("@info", "Installed <a href=\"installed\">%1 update</a>.", "Installed <a href=\"installed\">%1 updates</a>.", installed));
        }
        const removals = lastRun.removals.count;
        if (removals > 0) {
            sentences.push(KI18n.i18ncp("@info", "Removed <a href=\"removals\">%1 package</a> that was in the way.",
                                        "Removed <a href=\"removals\">%1 packages</a> that were in the way.", removals));
        }
        if (held > 0) {
            const heldLink = KI18n.i18ncp("@info a number of updates, as a link", "<a href=\"held\">%1 update</a>", "<a href=\"held\">%1 updates</a>", held);
            if (coreCount === 0) {
                sentences.push(KI18n.i18nc("@info %1 is a number of updates, as a link", "Held %1.", heldLink));
            } else if (held === 1) {
                sentences.push(KI18n.i18ncp("@info %2 is one update, as a link",
                                            "Held %2 that depends on <a href=\"core\">%1 core component</a> that was still being validated at that time.",
                                            "Held %2 that depends on <a href=\"core\">%1 core components</a> that were still being validated at that time.",
                                            coreCount, heldLink));
            } else {
                sentences.push(KI18n.i18ncp("@info %2 is a number of updates, as a link",
                                            "Held %2 that depend on <a href=\"core\">%1 core component</a> that was still being validated at that time.",
                                            "Held %2 that depend on <a href=\"core\">%1 core components</a> that were still being validated at that time.",
                                            coreCount, heldLink));
            }
        }
        const reviews = lastRun.reviews.count;
        if (reviews > 0) {
            sentences.push(KI18n.i18ncp("@info",
                                        "What changed in the <a href=\"reviews\">%1 build from the AUR</a> is kept for you to review.",
                                        "What changed in the <a href=\"reviews\">%1 builds from the AUR</a> is kept for you to review.",
                                        reviews));
        }
        return sentences.join(" ");
    }

    function showList(link: string) {
        switch (link) {
        case "installed":
            listRequested(KI18n.i18nc("@title:window", "Installed"), [{ title: "", packages: lastRun.installed }]);
            break;
        case "held":
            listRequested(KI18n.i18nc("@title:window", "Held"), [{ title: "", packages: lastRun.held }]);
            break;
        case "removals":
            listRequested(KI18n.i18nc("@title:window", "Removed"), [{ title: "", packages: lastRun.removals }]);
            break;
        case "reviews":
            listRequested(KI18n.i18nc("@title:window", "Builds from the AUR"), [{ title: "", packages: lastRun.reviews }]);
            break;
        case "core":
            listRequested(KI18n.i18nc("@title:window", "Core Components Being Validated"), [
                { title: KI18n.i18nc("@label", "Delayed for safety validation:"), packages: lastRun.delayed },
                { title: KI18n.i18nc("@label", "Skipped for a report of a severe issue:"), packages: lastRun.reported }
            ]);
            break;
        }
    }

    spacing: Kirigami.Units.largeSpacing

    Kirigami.Heading {
        objectName: "lastRunHeading"
        Layout.fillWidth: true
        text: KI18n.i18nc("@title %1 is when the update ran, %2 how it ended", "%1: %2",
                          KCoreAddons.Format.formatRelativeDateTime(section.lastRun.started, Locale.ShortFormat), section.headline())
        wrapMode: Text.Wrap
    }
    QQC2.Label {
        objectName: "lastRunSentence"
        Layout.fillWidth: true
        visible: text !== ""
        text: section.sentence()
        textFormat: Text.StyledText
        wrapMode: Text.Wrap
        onLinkActivated: link => section.showList(link)

        HoverHandler {
            cursorShape: parent.hoveredLink !== "" ? Qt.PointingHandCursor : Qt.ArrowCursor
        }
    }
    Kirigami.InlineMessage {
        objectName: "restartMessage"
        Layout.fillWidth: true
        visible: section.status.restartNeeded && !(section.lastRun.outcome === LastRun.Installed && section.lastRun.errors.length > 0)
        type: Kirigami.MessageType.Information
        text: KI18n.i18nc("@info", "Restart the computer to finish installing the updates.")
        actions: Kirigami.Action {
            // Plasma's own word for it, in Plasma's translation.
            text: KI18n.i18nd("plasma_shell_org.kde.plasma.desktop", "&Restart")
            icon.name: "system-reboot-update"
            onTriggered: section.session.restart()
        }
    }
    Kirigami.InlineMessage {
        objectName: "runErrors"
        Layout.fillWidth: true
        visible: section.lastRun.errors.length > 0
        type: {
            switch (section.lastRun.outcome) {
            case LastRun.Cancelled:
            case LastRun.Finished:
            case LastRun.Interrupted:
                return Kirigami.MessageType.Information;
            default:
                return Kirigami.MessageType.Error;
            }
        }
        text: section.lastRun.errors.join("\n")
        // The message's own close button would leave it hidden for the next run.
        actions: Kirigami.Action {
            text: KI18n.i18nc("@action:button", "Dismiss")
            icon.name: "dialog-close"
            onTriggered: section.lastRun.dismissErrors()
        }
    }
}
