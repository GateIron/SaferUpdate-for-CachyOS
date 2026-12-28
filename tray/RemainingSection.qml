// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtQuick.Layouts
import org.kde.coreaddons as KCoreAddons
import org.kde.ki18n
import org.kde.kirigami as Kirigami

// What an update would do now, under when that was worked out: what waits
// and why, then what would install.
ColumnLayout {
    id: section

    required property Plan plan
    readonly property int dependentCount: plan.dependent.count
    readonly property int otherCount: plan.other.count

    // Asks for the list behind a number: a title and PackageListDialog's sections.
    signal listRequested(string title, list<var> sections)

    function headline(): string {
        const ready = plan.readyCount;
        if (ready === 0 && plan.held.count === 0) {
            return KI18n.i18nc("@title", "Up to Date");
        }
        const counts = [ready > 0 ? KI18n.i18ncp("@title", "%1 Update Ready", "%1 Updates Ready", ready) : KI18n.i18nc("@title", "No Updates Ready")];
        if (plan.pendingCount > 0) {
            counts.push(KI18n.i18ncp("@title a number of updates", "%1 Pending Validation", "%1 Pending Validation", plan.pendingCount));
        }
        if (plan.blockedCount > 0) {
            counts.push(KI18n.i18ncp("@title a number of updates", "%1 Blocked", "%1 Blocked", plan.blockedCount));
        }
        return counts.join(", ");
    }

    function showList(link: string) {
        if (link === "dependent") {
            listRequested(KI18n.i18nc("@title:window", "Held as Dependent"), [{ title: "", packages: plan.dependent }]);
        } else {
            listRequested(KI18n.i18nc("@title:window", "Held for Other Reasons"), [{ title: "", packages: plan.other }]);
        }
    }

    spacing: Kirigami.Units.largeSpacing

    Kirigami.Heading {
        objectName: "remainingHeading"
        Layout.fillWidth: true
        text: KI18n.i18nc("@title %1 is when it was worked out, %2 what it found", "%1: %2",
                          KCoreAddons.Format.formatRelativeDateTime(section.plan.created, Locale.ShortFormat), section.headline())
        wrapMode: Text.Wrap
    }
    PackageRows {
        objectName: "delayedRows"
        Layout.fillWidth: true
        title: KI18n.i18nc("@label", "Delayed for safety validation:")
        packages: section.plan.delayed
    }
    PackageRows {
        objectName: "reportedRows"
        Layout.fillWidth: true
        title: KI18n.i18ncp("@label", "Skipped for a report of a severe issue:", "Skipped for reports of severe issues:", section.plan.reported.count)
        packages: section.plan.reported
    }
    QQC2.Label {
        objectName: "heldSentence"
        Layout.fillWidth: true
        visible: text !== ""
        text: {
            const sentences = [];
            if (section.dependentCount > 0) {
                sentences.push(KI18n.i18ncp("@info", "<a href=\"dependent\">%1 additional update</a> is held as dependent on components under safety validation hold.",
                                            "<a href=\"dependent\">%1 additional updates</a> are held as dependent on components under safety validation hold.",
                                            section.dependentCount));
            }
            if (section.otherCount > 0 && section.otherCount === section.plan.held.count) {
                sentences.push(KI18n.i18ncp("@info", "<a href=\"other\">%1 update</a> is held.", "<a href=\"other\">%1 updates</a> are held.", section.otherCount));
            } else if (section.otherCount > 0) {
                sentences.push(KI18n.i18ncp("@info", "<a href=\"other\">%1 update</a> is held for other reasons.",
                                            "<a href=\"other\">%1 updates</a> are held for other reasons.", section.otherCount));
            }
            return sentences.join(" ");
        }
        textFormat: Text.StyledText
        wrapMode: Text.Wrap
        onLinkActivated: link => section.showList(link)

        HoverHandler {
            cursorShape: parent.hoveredLink !== "" ? Qt.PointingHandCursor : Qt.ArrowCursor
        }
    }
    PackageRows {
        objectName: "readyRows"
        Layout.fillWidth: true
        title: KI18n.i18nc("@label", "From CachyOS and Arch:")
        packages: section.plan.ready
    }
    PackageRows {
        objectName: "foreignRows"
        Layout.fillWidth: true
        title: KI18n.i18nc("@label", "From the AUR and other sources:")
        packages: section.plan.foreign
    }
    PackageRows {
        objectName: "gateironRows"
        Layout.fillWidth: true
        title: KI18n.i18nc("@label", "From GateIron:")
        packages: section.plan.gateiron
    }
    PackageRows {
        objectName: "removalRows"
        Layout.fillWidth: true
        title: KI18n.i18nc("@label", "To be removed, being in the way:")
        packages: section.plan.removals
    }
    Kirigami.InlineMessage {
        Layout.fillWidth: true
        visible: section.plan.warnings.length > 0
        type: Kirigami.MessageType.Warning
        text: section.plan.warnings.join("\n")
    }
}
