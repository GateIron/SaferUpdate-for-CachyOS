// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// What the last update did, in numbers, each a link to its list.
ColumnLayout {
    id: section

    required property LastRun lastRun
    // After it had installed some of it.
    readonly property bool stopped: lastRun.outcome === LastRun.Failed || lastRun.outcome === LastRun.Cancelled
    readonly property int coreCount: lastRun.delayed.count + lastRun.reported.count

    // A title and PackageListDialog's sections.
    signal listRequested(string title, list<var> sections)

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
        text: section.stopped ? KI18n.i18nc("@title %1 is when, such as 2027/01/01 at 03:05 AM", "Last update stopped on %1:", section.lastRun.when)
                              : KI18n.i18nc("@title %1 is when, such as 2027/01/01 at 03:05 AM", "Last update completed on %1:", section.lastRun.when)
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
}
