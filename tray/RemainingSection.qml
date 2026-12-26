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
    readonly property int heldCount: plan.held.count
    readonly property int coreCount: plan.delayed.count + plan.reported.count

    // Asks for the list behind a number: a title and PackageListDialog's sections.
    signal listRequested(string title, list<var> sections)

    function headline(): string {
        const ready = plan.readyCount;
        if (ready > 0) {
            const readyText = KI18n.i18ncp("@title", "%1 Update Ready", "%1 Updates Ready", ready);
            return heldCount > 0 ? KI18n.i18ncp("@title %2 says how many updates are ready", "%2, %1 Waiting", "%2, %1 Waiting", heldCount, readyText) : readyText;
        }
        return heldCount > 0 ? KI18n.i18ncp("@title", "No Updates Ready, %1 Waiting", "No Updates Ready, %1 Waiting", heldCount) : KI18n.i18nc("@title", "Up to Date");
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
        visible: section.heldCount > 0
        text: section.coreCount > 0
              ? KI18n.i18ncp("@info", "In all, <a href=\"held\">%1 update</a> waits for these, and installs once the wait ends.",
                             "In all, <a href=\"held\">%1 updates</a> wait for these, and install once the wait ends.", section.heldCount)
              : KI18n.i18ncp("@info", "<a href=\"held\">%1 update</a> waits.", "<a href=\"held\">%1 updates</a> wait.", section.heldCount)
        textFormat: Text.StyledText
        wrapMode: Text.Wrap
        onLinkActivated: section.listRequested(KI18n.i18nc("@title:window", "Waiting"), [{ title: "", packages: section.plan.held }])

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
