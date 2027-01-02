// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtTest
import org.kde.kirigami as Kirigami
import com.gateiron.saferupdate

// mock, backend, programs and windows come from windowtest.cpp.
TestCase {
    id: test

    property var window

    name: "Window"
    when: windowShown

    TextEdit {
        id: clipboard
    }

    function init() {
        // This project's QML and strings; Kirigami's own pages warn of
        // binding loops in Kirigami's code, and of delegates still being
        // made as a test's window closes.
        failOnWarning(/saferupdate|KLocalizedString/);
        mock.reset();
        windows.closed = [];
        tryCompare(backend.plan, "valid", false);
        tryCompare(backend.lastRun, "valid", false);
        tryCompare(backend.client, "state", ServiceClient.State.Idle);
        tryCompare(backend.client, "scheduleEnabled", false);
        tryCompare(backend.client, "pending", false);
        tryCompare(backend.client, "restartNeeded", false);
        window = Qt.createComponent("com.gateiron.saferupdate", "Main").createObject(null, { backend: backend, aboutData: aboutData });
        window.show();
        verify(waitForRendering(window.contentItem));
    }

    function cleanup() {
        window.destroy();
        window = null;
        wait(0);
    }

    function item(objectName) {
        const found = findChild(window, objectName);
        verify(found, objectName);
        return found;
    }

    function waitForPlan(file) {
        mock.setPlan(file);
        tryCompare(backend.plan, "valid", true);
    }

    function waitForLastRun(file) {
        mock.setLastRun(file);
        tryCompare(backend.lastRun, "valid", true);
    }

    // Clicks what find gives, once it no longer moves: a message slides in.
    function clickOnceStill(find) {
        let before = null;
        tryVerify(() => {
            const at = find()?.mapToItem(null, 0, 0);
            const still = at !== undefined && at.x === before?.x && at.y === before?.y;
            before = at;
            return still;
        });
        mouseClick(find());
    }

    // Whether a visible item under root shows text, at its start.
    function shows(root, text) {
        if (!root || !root.visible) {
            return false;
        }
        if (typeof root.text === "string" && root.text.startsWith(text) && root.width > 0 && root.height > 0) {
            return true;
        }
        const children = root.contentItem && root.contentItem !== root ? [root.contentItem] : [];
        for (const child of children.concat(Array.from(root.children || []))) {
            if (shows(child, text)) {
                return true;
            }
        }
        return false;
    }

    function names(packages) {
        const names = [];
        for (let row = 0; row < packages.count; ++row) {
            names.push(packages.data(packages.index(row, 0), PackageList.NameRole));
        }
        return names;
    }

    function versions(packages) {
        const found = [];
        for (let row = 0; row < packages.count; ++row) {
            found.push(packages.data(packages.index(row, 0), PackageList.VersionRole));
        }
        return found;
    }

    function details(packages) {
        const found = [];
        for (let row = 0; row < packages.count; ++row) {
            found.push(packages.data(packages.index(row, 0), PackageList.DetailRole));
        }
        return found;
    }

    function choice(title) {
        const updates = backend.plan.updates;
        for (let row = 0; row < updates.count; ++row) {
            if (updates.data(updates.index(row, 0), UpdateChoice.TitleRole) === title) {
                return row;
            }
        }
        fail("no row is titled " + title);
    }

    // Opens a category or a set, which stays as an earlier test left it.
    function open(title) {
        const updates = backend.plan.updates;
        if (!updates.data(updates.index(choice(title), 0), UpdateChoice.OpenRole)) {
            updates.toggleOpen(choice(title));
        }
    }

    function scrollTo(target) {
        const flickable = window.pageStack.currentItem.flickable;
        waitForRendering(flickable, 1000);
        const top = target.mapToItem(flickable.contentItem, 0, 0).y;
        flickable.contentY = Math.max(0, Math.min(top - flickable.height / 2, flickable.contentHeight - flickable.height));
        return target;
    }

    function box(title) {
        const row = scrollTo(item("choiceRows").itemAt(choice(title)));
        const find = root => root instanceof QQC2.CheckBox ? root : Array.from(root.children).reduce((found, child) => found || find(child), null);
        const found = find(row);
        verify(found && found.visible, title + " has a box");
        return found;
    }

    function test_notChecked() {
        compare(backend.status.kind, Status.NotChecked);
        verify(item("notChecked").visible);
        verify(!item("choices").visible);
        verify(!item("installBar").visible);
        verify(!item("lastRun").visible);
        item("checkAction").trigger();
        tryCompare(mock, "calls", ["Check"]);
        tryCompare(item("progress"), "visible", true);
        mock.finish();
        tryCompare(item("progress"), "visible", false);
    }

    function test_upToDate() {
        waitForPlan("up-to-date.plan.json");
        waitForLastRun("nothing.last-run.json");
        compare(backend.status.kind, Status.UpToDate);
        verify(item("upToDate").visible);
        verify(/^Checked on \d{4}\/\d\d\/\d\d at \d\d:\d\d( [AP]M)?$/.test(item("checked").text), item("checked").text);
        verify(!item("lastRun").visible, "a run that found nothing says no more than the plan");
        verify(!item("choices").visible);
        verify(!item("installBar").visible);
    }

    function test_updatesReady() {
        waitForPlan("ready.plan.json");
        compare(backend.status.kind, Status.UpdatesReady);
        compare(backend.status.summary, "3 updates ready");
        verify(!item("upToDate").visible);
        compare(item("allDetail").text, "3 of 3 selected · Recommended");
        verify(!item("skipWarning").visible);
        verify(!item("malwareWarning").visible);
        verify(!item("unprovenWarning").visible);
        verify(!item("installSelected").enabled, "it would do the same");
        const validated = item("installValidated");
        verify(validated.visible);
        verify(validated.enabled);
        mouseClick(validated);
        tryCompare(mock, "calls", ["Install(firefox 146.0.1-1, mesa 1:26.0.2-1, python-zstandard 0.25.0-1)"]);
        tryCompare(item("progress"), "visible", true);
        verify(!item("choices").visible);
        verify(!item("installBar").visible);
    }

    function test_heldWithReasons() {
        waitForPlan("held.plan.json");
        compare(backend.status.kind, Status.UpdatesReady);
        compare(backend.status.summary, "6 updates ready, 9 pending validation, 4 blocked");
        const updates = backend.plan.updates;
        open("Blocked");
        const reasons = [];
        for (let row = 0; row < updates.count; ++row) {
            const detail = updates.data(updates.index(row, 0), UpdateChoice.DetailRole);
            verify(detail !== "", "every row says something of itself");
            reasons.push(detail);
        }
        const kinds = ["new_boot_build", "same_source", "reported_boot_build", "new_series", "same_group", "depends_on_held", "unsupported_gpu", "no_builder", "maintainer_changed", "new_from_aur", "base_devel", "unsigned_release", "no_signature"];
        for (const reason of reasons) {
            verify(!kinds.some(kind => reason.indexOf(kind) >= 0), "a reason shows a kind's raw name: " + reason);
        }
        const reported = reasons.find(reason => reason.startsWith("The core OS. Skipped due to reports of system-breaking failure, issues "));
        for (const issue of [1199, 1203]) {
            const link = "<a href=\"https://github.com/CachyOS/linux-cachyos/issues/%1\">#%1</a>".arg(issue);
            verify(reported.indexOf(link) >= 0, reported);
        }
        for (const start of ["The core OS. Held for safety validation until ",
                             "A significant update that impacts many programs. Held for safety validation until ",
                             "Blocked because this driver no longer supports your graphics card, which needs the nvidia-dkms-580xx driver instead.",
                             "SaferUpdate cannot proceed due to one or more missing components.",
                             "Its maintainer has changed from original to newcomer, which is a recurring malware risk factor. ",
                             "A dependency of example-helper. To be installed automatically with the next update.",
                             "Blocked because we could not verify the publisher."]) {
            verify(reasons.some(reason => reason.startsWith(start)), start);
        }
    }

    function test_theTwoButtonsInstallNothingThatIsNotSelected() {
        waitForPlan("held.plan.json");
        mouseClick(box("example-app-bin"));
        compare(item("consequences").text, "Also selected, because it is needed: qt6.");
        verify(item("consequences").visible);
        verify(item("malwareWarning").visible);
        verify(item("skipWarning").visible);
        compare(item("allDetail").text, "10 of 14 selected");
        compare(box("example-app-bin").checkState, Qt.Checked);
        compare(box("qt6").checkState, Qt.Checked);
        compare(item("malwareWarning").text, "1 selected AUR update has traits associated with an increased risk of malware, and has not completed its validation period. Waiting for validation reduces the risk of malware.");
        verify(Qt.colorEqual(item("malwareWarning").color, item("skipWarning").color), "neither risk looks the worse");
        const selected = item("installSelected");
        const validated = item("installValidated");
        verify(selected.enabled);
        verify(validated.enabled);
        mouseClick(box("example-app-bin"));
        verify(!item("malwareWarning").visible);
        verify(!item("consequences").visible);
        verify(item("skipWarning").visible, "qt6 is still selected");
        mouseClick(scrollTo(item("allBox")));
        mouseClick(scrollTo(item("allBox")));
        verify(!selected.enabled);
        verify(!validated.enabled);
        mouseClick(box("qt6"));
        verify(selected.enabled);
        verify(!validated.enabled, "nothing selected is validated");
        open("Ready to Install");
        mouseClick(box("firefox"));
        verify(validated.enabled);
        mouseClick(validated);
        tryCompare(mock, "calls", ["Install(firefox 146.0.1-1)"]);
    }

    function test_installSelectedInstallsAllThatIs() {
        waitForPlan("held.plan.json");
        mouseClick(scrollTo(item("allBox")));
        mouseClick(scrollTo(item("allBox")));
        mouseClick(box("qt6"));
        open("Ready to Install");
        mouseClick(box("firefox"));
        mouseClick(item("installSelected"));
        tryCompare(mock, "calls", ["Install(firefox 146.0.1-1, qt6-base 6.13.0-1, qt6-declarative 6.13.0-1, qt6-wayland 6.13.0-1)"]);
    }

    function test_checkNowIsAButton() {
        waitForPlan("held.plan.json");
        const check = item("checkButton");
        tryVerify(() => check.visible && check.width > 0);
        verify(!check.flat);
        mouseClick(check);
        tryCompare(mock, "calls", ["Check"]);
        mock.finish();
        tryCompare(check, "enabled", true);
        verify(!check.checked, "it does not stay down");
    }

    function test_theRowUnderThePointerIsLit() {
        waitForPlan("held.plan.json");
        const kwin = scrollTo(item("choiceRows").itemAt(choice("kwin")));
        mouseMove(window.contentItem, 1, 1);
        const before = kwin.color.toString();
        mouseMove(kwin, kwin.width / 2, kwin.height / 2);
        tryVerify(() => kwin.color.toString() !== before);
    }

    function test_aNewDependencyHasNoTraitToWarnOf() {
        waitForPlan("new-dependency.plan.json");
        mouseClick(box("example-app"));
        verify(!item("malwareWarning").visible);
        verify(item("unprovenWarning").visible);
        compare(item("unprovenWarning").text, "2 selected AUR updates have not completed their validation period. Waiting for validation reduces the risk of malware.");
    }

    function test_updatesThatWaitDownloadUnseen() {
        waitForPlan("held.plan.json");
        mock.setState("keeping_updates");
        tryCompare(backend.client, "state", ServiceClient.State.KeepingUpdates);
        verify(item("installBar").visible);
        verify(item("installValidated").enabled);
        verify(item("checkButton").enabled);
        mock.setState("idle");
        tryCompare(backend.client, "state", ServiceClient.State.Idle);
    }

    function test_theButtonsSayWhatTheyDo() {
        waitForPlan("held.plan.json");
        const says = (button, text) => {
            mouseMove(item(button));
            tryCompare(item(button + "Tip"), "visible", true);
            compare(item(button + "Tip").text, text);
        };
        says("installSelected", "Every selected update is validated.");
        says("installValidated", "Of selected updates, install the lower risk ones.");
        mouseClick(box("qt6"));
        says("installSelected", "Includes selected updates with known risk factors.");
    }

    function test_theHeadingStaysInSight() {
        waitForPlan("many-held.plan.json");
        const flickable = window.pageStack.currentItem.flickable;
        const heading = item("tableHeading");
        const top = () => heading.mapToItem(flickable, 0, 0).y;
        waitForRendering(heading, 1000);
        const before = top();
        verify(before > 0);
        flickable.contentY += before + 200;
        fuzzyCompare(top(), 0, 1);
        const selected = item("allDetail").text;
        mouseClick(heading, 5, heading.height / 2);
        compare(item("allDetail").text, selected, "a click does not reach the row under it");

        flickable.contentY = 1000;
        for (const name of ["allBox", "sortByName", "sortBySize"]) {
            item(name).forceActiveFocus(Qt.TabFocusReason);
            compare(flickable.contentY, 1000, "what is in sight does not scroll");
        }
        const choices = item("choices");
        flickable.contentY = flickable.contentHeight - flickable.height;
        verify(top() + heading.height <= choices.mapToItem(flickable, 0, choices.height).y + 1);
    }

    function test_aClickAnywhereOnARowChooses() {
        waitForPlan("held.plan.json");
        const kwin = scrollTo(item("choiceRows").itemAt(choice("kwin")));
        mouseClick(kwin, kwin.width * 0.6, kwin.height / 2);
        compare(box("kwin").checkState, Qt.Checked);
        mouseClick(box("kwin"));
        compare(box("kwin").checkState, Qt.Unchecked, "one click on the box is one click");
    }

    function test_aWideWindowDoesNotStretchTheTable() {
        waitForPlan("held.plan.json");
        window.width = Kirigami.Units.gridUnit * 80;
        const choices = item("choices");
        tryVerify(() => choices.width === Kirigami.Units.gridUnit * 48);
        const page = window.pageStack.currentItem;
        fuzzyCompare(choices.mapToItem(page, choices.width / 2, 0).x, page.width / 2, Kirigami.Units.gridUnit);
        window.width = window.minimumWidth;
        tryCompare(choices, "width", window.minimumWidth - 2 * Kirigami.Units.gridUnit);
        for (const name of ["installSelected", "installValidated", "checkButton", "sortBySize"]) {
            const left = () => item(name).mapToItem(window.contentItem, 0, 0).x;
            tryVerify(() => left() >= 0 && left() + item(name).width <= window.width, 5000, name);
        }
    }

    function test_aBoxWorksFromTheKeyboard() {
        waitForPlan("held.plan.json");
        const kwin = box("kwin");
        kwin.forceActiveFocus();
        keyClick(Qt.Key_Space);
        compare(kwin.checkState, Qt.Checked);
        keyClick(Qt.Key_Space);
        compare(kwin.checkState, Qt.Unchecked);
    }

    function isIn(item, root) {
        while (item && item !== root) {
            item = item.parent;
        }
        return item === root;
    }

    function test_theListFollowsTheKeyboard() {
        waitForPlan("many-held.plan.json");
        const flickable = window.pageStack.currentItem.flickable;
        scrollTo(item("allBox")).forceActiveFocus(Qt.TabFocusReason);
        const inSight = () => {
            const focused = window.activeFocusItem;
            if (!isIn(focused, flickable.contentItem)) {
                return true;
            }
            const heading = item("tableHeading");
            const covered = isIn(focused, heading) || !isIn(focused, item("choices")) ? 0 : heading.mapToItem(flickable, 0, heading.height).y;
            const top = focused.mapToItem(flickable, 0, 0).y;
            return top >= Math.max(0, covered) && top + focused.height <= flickable.height;
        };
        for (const key of [Qt.Key_Tab, Qt.Key_Backtab, Qt.Key_Backtab]) {
            for (let press = 0; press < 40; ++press) {
                keyClick(key, key === Qt.Key_Backtab ? Qt.ShiftModifier : Qt.NoModifier);
                verify(inSight(), press + ": " + window.activeFocusItem);
            }
        }
    }

    function test_theOrderIsKept() {
        waitForPlan("held.plan.json");
        open("Ready to Install");
        verify(item("sortByName").sorted);
        compare(choice("example-tool"), 1);

        mouseClick(item("sortBySize"));

        verify(item("sortBySize").sorted && item("sortBySize").largestFirst);
        tryVerify(() => choice("linux-cachyos") === 1);

        cleanup();
        init();
        waitForPlan("held.plan.json");
        verify(item("sortBySize").sorted);
        tryVerify(() => choice("linux-cachyos") === 1);

        item("sortBySize").forceActiveFocus();
        keyClick(Qt.Key_Space);
        verify(!item("sortBySize").largestFirst);
        tryVerify(() => choice("logout-screen-plus") === 1);

        item("sortByName").forceActiveFocus();
        keyClick(Qt.Key_Space);
        verify(!item("sortByName").largestFirst);
        tryVerify(() => choice("example-tool") === 1);
    }

    function test_nothingSelectedSaysWhyItCannotInstall() {
        waitForPlan("waiting.plan.json");
        compare(backend.status.kind, Status.Waiting);
        compare(item("allDetail").text, "0 of 3 selected · Recommended");
        for (const name of ["installSelected", "installValidated"]) {
            verify(!item(name).enabled);
            mouseMove(item(name));
            tryCompare(item(name + "Tip"), "visible", true);
            compare(item(name + "Tip").text, "No updates are selected.");
        }
    }

    function test_whatIsBlockedCannotBeSelected() {
        waitForPlan("many-held.plan.json");
        compare(backend.status.summary, "No updates ready, 123 pending validation, 12 blocked");
        open("Blocked");
        verify(!box("nvidia-settings").enabled);
        mouseClick(scrollTo(item("allBox")));
        compare(item("allDetail").text, "123 of 123 selected");
        verify(!item("installValidated").enabled);
    }

    function test_theButtonStaysUnderALongList() {
        waitForPlan("many-held.plan.json");
        const bar = item("installBar");
        const bottom = () => bar.mapToItem(window.contentItem, 0, bar.height).y;
        fuzzyCompare(bottom(), window.contentItem.height, 1);
        mouseClick(box("vlc"));
        fuzzyCompare(bottom(), window.contentItem.height, 1);
    }

    function test_aLongListScrollsToItsEnd() {
        waitForLastRun("many-held.last-run.json");
        item("lastRunSentence").linkActivated("held");
        const dialog = item("listDialog");
        tryCompare(dialog, "opened", true);
        verify(dialog.height <= window.height, "it fits in the window");
        const view = dialog.contentItem;
        const list = dialog.dialogChildren[0];
        tryVerify(() => list.implicitHeight > 135 * 20);
        tryCompare(view, "contentHeight", list.implicitHeight);
        tryCompare(view.QQC2.ScrollBar.vertical, "visible", true);
        view.QQC2.ScrollBar.vertical.position = 1 - view.QQC2.ScrollBar.vertical.size;
        const last = Array.from(list.children[0].children).find(row => row.name === names(backend.lastRun.held)[134]);
        const bottom = last.mapToItem(view, 0, last.height).y;
        verify(bottom <= view.height && bottom > view.height / 2, "the last package is in sight at " + bottom);
        dialog.close();
        tryCompare(dialog, "visible", false);
        item("lastRunSentence").linkActivated("held");
        tryCompare(dialog, "opened", true);
        compare(view.QQC2.ScrollBar.vertical.position, 0, "it opens at its start");
        dialog.close();
        tryCompare(dialog, "visible", false);
    }

    function pasted(): string {
        clipboard.clear();
        clipboard.paste();
        return clipboard.text;
    }

    function test_copyAllTakesTheWholeList() {
        waitForLastRun("installed.last-run.json");
        item("lastRunSentence").linkActivated("held");
        const dialog = item("listDialog");
        tryCompare(dialog, "opened", true);
        dialog.customFooterActions[0].trigger();
        const lines = pasted().split("\n");
        verify(/^SaferUpdate \d+\.\d+\.\d+$/.test(lines[0]), lines[0]);
        compare(lines[2], "Held");
        for (const name of names(backend.lastRun.held)) {
            verify(lines.some(line => line.startsWith("  " + name + "  ")), name);
        }
        dialog.close();
        tryCompare(dialog, "visible", false);
    }

    function test_copyAllTakesWhatTheWindowShows() {
        waitForPlan("held.plan.json");
        waitForLastRun("installed.last-run.json");
        backend.plan.updates.toggle(choice("kwin"));
        item("copyAction").trigger();
        const text = pasted();
        verify(/^SaferUpdate \d+\.\d+\.\d+\n/.test(text), text);
        const inOrder = ["Last update completed on ", "Installed 27 updates.", "Checked ", "Ready to Install (6 of 6 selected)\n  example-tool  1.3-2 → 1.4-1\n      From the AUR.",
            "Core Components Held for Safety Validation (4 of 6 selected)\n  kwin  6.8.4-1 → 6.8.5-1  976.6 KiB\n      Held as dependent on qt6-base.",
            "AUR Updates Held for Malware Risk (0 of 3 selected", "Blocked (4 updates)", "reports of system-breaking failure, issues #1199",
            "An unrecognized setting in /etc/saferupdate.conf is ignored", "Also selected, because it is needed: qt6."];
        let at = 0;
        for (const part of inOrder) {
            const found = text.indexOf(part, at);
            verify(found >= 0, part + " comes next in: " + text);
            at = found;
        }
        verify(text.indexOf("<") < 0, "plain text: " + text);
        for (const control of ["installed together", "Install 10", "Update automatically"]) {
            verify(text.indexOf(control) < 0, control + " is a control: " + text);
        }
    }

    // A setting's problem is in the page's header.
    function test_copyAllTakesAnError() {
        mock.setSettingsProblem("Invalid settings prevented our updates. (line 3: expected `=`)");
        tryCompare(item("settingsProblem"), "visible", true);
        item("copyAction").trigger();
        verify(pasted().includes("Invalid settings prevented our updates. (line 3: expected `=`)"), clipboard.text);
    }

    function test_newsIsAnsweredInItsDialog_data() {
        const acknowledged = "AcknowledgeNews(5a1c09e2-118, c03f7b64-33)";
        return [
            { tag: "cancelled", button: "cancelNews", calls: [] },
            { tag: "allowed", button: "allowNews", calls: [acknowledged, "Check"] },
            { tag: "now", button: "updateNews", calls: [acknowledged, "Update(false)"] },
        ];
    }

    function test_newsIsAnsweredInItsDialog(data) {
        waitForPlan("news.plan.json");
        const dialog = item("newsDialog");
        verify(item("news").visible);
        verify(!dialog.visible, "only when a person asks");
        mouseClick(item("readNews"));
        tryCompare(dialog, "opened", true);
        mouseClick(findChild(dialog.footer, "cancelNews"));
        tryCompare(dialog, "visible", false);

        open("Blocked");
        mouseClick(box("qt6"));
        tryCompare(dialog, "opened", true);
        mouseClick(findChild(dialog.footer, data.button));
        tryCompare(mock, "calls", data.calls);
        tryCompare(dialog, "visible", false);
    }

    function test_theProviderChosenInstallsWithItsUpdate() {
        waitForPlan("providers.plan.json");
        const row = scrollTo(item("choiceRows").itemAt(choice("pipewire-jack")));
        const button = findChild(row, "installProvider");
        verify(button.visible);
        mouseClick(button);
        tryCompare(mock, "calls", ["Install(example-synth 4.2.0-1, example-synth-libs 4.2.0-1)"]);
    }

    function test_whatIsLockedInstallsOnceConfirmed() {
        waitForPlan("held.plan.json");
        open("Blocked");
        const dialog = item("unlockDialog");
        const ask = () => {
            mouseClick(findChild(scrollTo(item("choiceRows").itemAt(choice("linux-cachyos-lts"))), "installLocked"));
            tryCompare(dialog, "opened", true);
        };
        ask();
        const wayBack = findChild(dialog.contentItem, "wayBack");
        verify(dialog.contentItem.height >= wayBack.y + wayBack.height, "all of it shows");
        verify(wayBack.text.startsWith("There is no snapshot to go back to."));
        mouseClick(findChild(dialog.footer, "cancelUnlock"));
        tryCompare(dialog, "visible", false);
        compare(mock.calls, []);

        ask();
        mouseClick(findChild(dialog.footer, "confirmUnlock"));
        tryCompare(mock, "calls", ["Install(linux-cachyos-lts 6.18.70-1)"]);
        tryCompare(dialog, "visible", false);
    }

    function test_onlyOneOfTwoThatConflictStays() {
        waitForPlan("conflicts.plan.json");
        tryCompare(item("conflicts"), "count", 4);
        const conflict = place => item("conflicts").itemAt(place);
        const button = (place, name) => findChild(conflict(place), name);
        compare(conflict(0).text, "<b>(1) mesa</b> could not be updated because it conflicts with <b>(2) mesa-git</b>. Both cannot be updated.<br/>Remove (2) and Update (1): Also installs example-loader.");
        verify(!/computer/.test(conflict(1).text), "the other can go");
        verify(conflict(2).text.endsWith("<br/>(2) cannot be removed, because the computer needs it."), conflict(2).text);
        verify(conflict(3).text.endsWith("<br/>Blocked as incompatible with 'example-driver-old'. If example-driver is needed, you must remove 'example-driver-old' to install it."), conflict(3).text);
        verify(!button(2, "removeFirst").visible && !button(2, "removeSecond").visible);
        verify(!button(1, "removeSecond").visible, "example-player needs it");
        clickOnceStill(() => button(0, "removeSecond"));
        tryCompare(mock, "calls", ["Install(mesa 1:26.4.0-1, mesa-git 26.5.0_devel.r1100-1)"]);
        tryCompare(item("conflicts"), "count", 0);

        mock.reset();
        waitForPlan("conflicts.plan.json");
        tryCompare(item("conflicts"), "count", 4);
        clickOnceStill(() => button(0, "skipConflict"));
        tryCompare(item("conflicts"), "count", 3);
        waitForPlan("ready.plan.json");
        waitForPlan("conflicts.plan.json");
        tryCompare(item("conflicts"), "count", 3);
        waitForLastRun("failed.last-run.json");
        verify(!item("runErrors").visible, "it is about mesa, and a decision was made about that");
    }

    function test_whatRemovesAPackageIsSelectedByHand() {
        waitForPlan("removals.plan.json");
        verify(item("removalRows").visible);
        compare(details(backend.plan.removals),
                ["Unused and incompatible with software to be installed.", "Unused and incompatible with software to be installed."]);
        const updates = backend.plan.updates;
        compare(choice("example-player"), choice("Updates That Remove a Package") + 1);
        compare(updates.data(updates.index(choice("example-player"), 0), UpdateChoice.DetailRole),
                "example-player can't be updated until example-codec is removed. example-codec looks unused, but that can't be confirmed, and something you use could stop working. If you leave it, everything else still updates and only example-player waits.");
        mouseClick(box("example-player"));
        verify(!item("skipWarning").visible, "it skips no wait");
        verify(item("removalRows").visible);
        open("Ready to Install");
        mouseClick(box("geocode-glib"));
        verify(!item("removalRows").visible, "it goes with what is validated");
        mouseClick(box("geocode-glib"));
        mouseClick(item("installSelected"));
        tryCompare(mock, "calls", ["Install(example-player 2.0-1, geocode-glib 3.26.4-6)"]);
    }

    function test_theLastRunSaysWhatItRemovedAndWhatWasLeftOut() {
        waitForLastRun("removals.last-run.json");
        const sentence = item("lastRunSentence");
        verify(sentence.text.indexOf("Removed <a href=\"removals\">1 package</a> that was in the way.") >= 0, sentence.text);
        compare(details(backend.lastRun.removals), ["Unused and incompatible with software to be installed."]);
        compare(details(backend.lastRun.held), ["It was not selected."]);
        sentence.linkActivated("removals");
        const dialog = item("listDialog");
        tryCompare(dialog, "opened", true);
        compare(dialog.sections[0].packages, backend.lastRun.removals);
        dialog.close();
        tryCompare(dialog, "visible", false);
    }

    function test_theSelectionStaysAfterAFailedPasswordOrAClosedPrompt() {
        waitForPlan("held.plan.json");
        mouseClick(box("example-helper"));
        mock.refuseNext("org.freedesktop.DBus.Error.AccessDenied");
        mouseClick(item("installSelected"));
        tryCompare(item("callError"), "visible", true);
        verify(item("callError").text.startsWith("This needs an administrator's password."), item("callError").text);
        compare(box("example-helper").checkState, Qt.Checked);

        mock.refuseNext("com.gateiron.SaferUpdate1.Error.Cancelled");
        mouseClick(item("installSelected"));
        tryCompare(item("callError"), "visible", false);
        compare(box("example-helper").checkState, Qt.Checked);
    }

    function test_newsLinksOpenOnlyOnTheWeb() {
        waitForPlan("news.plan.json");
        compare(backend.plan.news.map(notice => notice.heading),
                ["<a href=\"https://archlinux.org/news/example-20-requires-manual-intervention/\">Example 2.0 requires manual intervention</a>", "Local &amp; odd"]);
    }

    function test_moreInfoIsCentred() {
        waitForPlan("waiting.plan.json");
        mouseClick(box("qt6"));
        item("skipWarning").linkActivated("more");
        const dialog = item("moreInfo");
        tryCompare(dialog, "opened", true);
        const overlay = dialog.parent;
        verify(dialog.width <= overlay.width * 0.85, "a dialog, not a band across the window");
        verify(dialog.width <= dialog.maximumWidth, "no wider than it allows");
        fuzzyCompare(dialog.x + dialog.width / 2, overlay.width / 2, 1);
        fuzzyCompare(dialog.y + dialog.height / 2, overlay.height / 2, 1);
        dialog.close();
        tryCompare(dialog, "visible", false);
    }

    function test_lastRunLinks() {
        waitForLastRun("installed.last-run.json");
        const sentence = item("lastRunSentence");
        verify(/^Installed <a href="installed">27 updates<\/a>\. Held <a href="held">11 updates<\/a> that depend on <a href="core">1 core component<\/a> that was still being validated at that time\.$/.test(sentence.text),
               sentence.text);
        verify(/^Last update completed on \d{4}\/\d\d\/\d\d at \d\d:\d\d( [AP]M)?:$/.test(item("lastRunHeading").text), item("lastRunHeading").text);

        const dialog = item("listDialog");
        const expected = [["installed", backend.lastRun.installed, 27], ["held", backend.lastRun.held, 11], ["core", backend.lastRun.delayed, 1]];
        for (const [link, packages, count] of expected) {
            sentence.linkActivated(link);
            tryCompare(dialog, "opened", true);
            compare(dialog.sections[0].packages, packages, link);
            compare(packages.count, count, link);
            tryVerify(() => shows(dialog.contentItem, packages.data(packages.index(0, 0), PackageList.NameRole)), 2000, link + " shows its packages");
            tryVerify(() => dialog.contentItem.height > 0, 2000, link + "'s list has room");
            dialog.close();
            tryCompare(dialog, "visible", false);
        }
    }

    function test_running() {
        waitForPlan("ready.plan.json");
        mock.setState("updating");
        tryCompare(backend.status, "kind", Status.Updating);
        const progress = item("progress");
        tryCompare(progress, "visible", true);
        compare(item("step").text, "Starting…");

        mock.emitStep("downloading");
        mock.emitDownload(52428800, 209715200, 3, 10, 2097152);
        tryCompare(item("step"), "text", "Downloading");
        tryVerify(() => item("downloads").text !== "");
        compare(backend.status.summary, "Updating: Downloading");
        verify(!item("leaveOn").visible);
        const cancel = item("cancelButton");
        verify(cancel.enabled);
        mouseClick(cancel);
        tryCompare(mock, "calls", ["Cancel"]);

        mock.emitStep("installing");
        mock.emitPackage("linux-cachyos", 2, 5);
        tryCompare(item("installs"), "text", "2 of 5: linux-cachyos");
        verify(!cancel.enabled, "once packages install, the update finishes");
        verify(item("leaveOn").visible);
        compare(backend.status.summary, "Installing. Do not turn off or restart your computer.");

        mock.setLastRun("installed.last-run.json");
        mock.finish();
        tryCompare(progress, "visible", false);
        tryCompare(item("lastRun"), "visible", true);
    }

    function test_countdown() {
        waitForPlan("ready.plan.json");
        mock.startCountdown(30);
        tryCompare(backend.status, "kind", Status.CountingDown);
        tryCompare(item("countdown"), "visible", true);
        verify(!item("progress").visible);
        tryVerify(() => Number(item("secondsLeft").text) >= 28 && Number(item("secondsLeft").text) <= 30, 2000, item("secondsLeft").text);
        compare(item("secondsUnit").text, "seconds");
        mouseClick(item("postponeButton"));
        tryCompare(mock, "calls", ["Postpone"]);
    }

    function test_finishedWithRestart() {
        waitForLastRun("restart.last-run.json");
        mock.setRestartNeeded(true);
        tryCompare(backend.status, "kind", Status.RestartNeeded);
        compare(backend.status.summary, "Restart to finish the update");
        verify(item("restartMessage").visible);
        verify(item("lastRunSentence").text.indexOf("12 updates") >= 0);
    }

    function test_restartIsNotOfferedOverWhatFailed_data() {
        return [
            {tag: "that night", lastRun: "installed-with-errors.last-run.json", isOfLastRun: true},
            {tag: "that night, when a build failed too", lastRun: "failed-before-restart.last-run.json", isOfLastRun: true, summary: "The last update failed"},
            {tag: "the next", lastRun: "after-errors.last-run.json", isOfLastRun: false}
        ];
    }

    function test_restartIsNotOfferedOverWhatFailed(data) {
        waitForLastRun(data.lastRun);
        mock.setRestartNeeded(true);
        tryCompare(backend.status, "kind", Status.Problem);
        compare(backend.status.summary, data.summary ?? "The last update had problems");
        verify(!item("restartMessage").visible);
        const heading = item("runErrors").text.split("\n")[0];
        verify(/^The update on .* (had problems|failed):$/.test(heading), heading);
        compare(heading.indexOf(backend.lastRun.when) >= 0, data.isOfLastRun, heading);
        item("runErrors").actions[0].trigger();
        tryCompare(item("restartMessage"), "visible", true);
        compare(backend.status.kind, Status.RestartNeeded);
    }

    function test_restartIsOfferedForAServiceThatNeedsIt() {
        waitForLastRun("service-stopped.last-run.json");
        mock.setRestartNeeded(true);
        tryCompare(item("restartMessage"), "visible", true);
        verify(item("runErrors").text.endsWith("\ndocker.service stopped while its files were replaced, and could not be started again."), item("runErrors").text);
    }

    function test_restartIsOfferedAfterACancelledBuild() {
        waitForLastRun("cancelled-before-restart.last-run.json");
        mock.setRestartNeeded(true);
        tryCompare(item("restartMessage"), "visible", true);
        compare(item("runErrors").type, Kirigami.MessageType.Information);
    }

    function test_programsToRestart() {
        const message = item("outdatedMessage");
        verify(!message.visible);
        mock.setServicesOutdated(true);
        tryCompare(message, "visible", true);
        verify(message.actions[0].visible);
        mock.setRestartNeeded(true);
        tryCompare(message, "visible", false);
    }

    // The message, once an update may have replaced more.
    function programsToRestart(count) {
        waitForLastRun("installed.last-run.json");
        const message = item("outdatedMessage");
        tryCompare(message, "visible", true);
        const list = findChild(message, "programsToRestart");
        tryCompare(list, "count", count);
        return {
            message: message,
            list: list,
            button: row => findChild(list.itemAt(row), "restartProgram"),
            notice: row => findChild(list.itemAt(row), "programNotice")
        };
    }

    function test_programRestarts() {
        const editor = programs.start("org.example.edit", "/usr/bin/edit");
        const browser = programs.start("web-browser", "/opt/web/web");
        const shell = programs.startIn(editor, "/usr/bin/bash");
        const helper = programs.startIn(editor, "/usr/share/zsh-theme-powerlevel10k/gitstatusd-linux-x86_64", shell);
        windows.set([editor]);
        const shown = programsToRestart(2);
        verify(!findChild(shown.message, "desktopToRestart").visible);
        verify(!shown.button(1).visible, "it has no window to close");
        verify(shown.notice(1).visible);
        verify(!shown.notice(0).visible);

        mouseClick(shown.button(0));
        compare(windows.closed, [editor]);
        verify(!shown.button(0).enabled);
        windows.set([]);
        programs.end(editor);
        tryVerify(() => programs.opened().length === 1, 5000);
        compare(programs.opened(), ["--application org.example.edit"]);
        tryCompare(shown.list, "count", 1);

        [browser, shell, helper].forEach(process => programs.end(process));
        tryCompare(shown.message, "visible", false);
    }

    function test_programKeptOpen() {
        const editor = programs.start("org.example.edit", "/usr/bin/edit");
        windows.set([editor]);
        const shown = programsToRestart(1);
        mouseClick(shown.button(0));
        tryVerify(() => shown.notice(0).visible, 7000);
        verify(!shown.button(0).visible);
        programs.comeBack();
        tryVerify(() => shown.button(0).visible && shown.button(0).enabled, 3000);

        // Closed by hand, it is about to end.
        windows.set([]);
        tryVerify(() => !shown.button(0).enabled);
        verify(!shown.notice(0).visible);
        programs.end(editor);
        tryCompare(shown.message, "visible", false);
    }

    function test_restartedByHand_data() {
        const editor = ["org.example.edit", "/usr/bin/edit"];
        return [
            { tag: "another program started from it", start: [editor, ["org.example.edit", "/usr/bin/tool"]] },
            { tag: "only another program left of it", start: [["web-browser", "/usr/bin/edit"]] },
            { tag: "only one with no desktop file left of it", start: [["org.example.edit", "/usr/bin/tool"]] },
            { tag: "one in a folder of its own left of it", start: [["org.example.edit", "/opt/web/crash"]] },
            { tag: "a job in its terminal", start: [editor], terminal: ["/usr/bin/bash", "/usr/bin/tool"] },
            { tag: "a program for a shell in its terminal", start: [editor], terminal: ["/usr/bin/tool"] },
            { tag: "another program in its process", start: [editor], application: "web-browser" },
            { tag: "one in no menu in its process", start: [editor], application: "org.example.daemon" },
            { tag: "several files", start: [[...editor, ["a letter.txt", "a letter.txt"]]] },
        ];
    }

    function test_restartedByHand(data) {
        const started = data.start.map(program => programs.start(...program));
        windows.set(started, data.application ?? "");
        let shell = 0;
        for (const program of data.terminal ?? []) {
            shell = programs.startIn(started[0], program, shell);
            started.push(shell);
        }
        const shown = programsToRestart(1);
        verify(!shown.button(0).visible && !shown.notice(0).visible);
        const closed = windows.closed.length;
        backend.running.restart(backend.running.programs[0].name);
        compare(windows.closed.length, closed);

        windows.set([]);
        started.forEach(process => programs.end(process));
        tryCompare(shown.message, "visible", false);
    }

    function test_buildsFromTheAurAreListedForReview() {
        waitForLastRun("restart.last-run.json");
        const sentence = item("lastRunSentence");
        verify(sentence.text.indexOf("<a href=\"reviews\">1 build from the AUR</a>") >= 0, sentence.text);
        sentence.linkActivated("reviews");
        const dialog = item("listDialog");
        tryCompare(dialog, "opened", true);
        compare(dialog.sections[0].packages, backend.lastRun.reviews);
        compare(details(backend.lastRun.reviews), ["/var/lib/saferupdate/aur/example-tool/1.4-1.diff"]);
        dialog.close();
        tryCompare(dialog, "visible", false);
    }

    function test_restartOutlastsLaterRuns() {
        mock.setRestartNeeded(true);
        waitForLastRun("restart.last-run.json");
        tryCompare(backend.status, "kind", Status.RestartNeeded);
        for (const later of ["cancelled.last-run.json", "nothing.last-run.json"]) {
            mock.setLastRun(later);
            tryVerify(() => backend.lastRun.installed.count === 0, 2000, later);
            compare(backend.status.kind, Status.RestartNeeded, later);
        }
        waitForLastRun("refused.last-run.json");
        verify(backend.status.restartNeeded, "a refused run changes nothing installed");
        verify(item("restartMessage").visible);
        mock.setRestartNeeded(false);
        tryCompare(backend.status, "restartNeeded", false);
        tryCompare(item("restartMessage"), "visible", false);
    }

    function test_problem() {
        waitForLastRun("failed.last-run.json");
        compare(backend.status.kind, Status.Problem);
        compare(backend.status.summary, "The last update failed");
        verify(item("lastRunHeading").text.startsWith("Last update stopped on "));
        const errors = item("runErrors");
        verify(errors.visible);
        verify(/^The update on .* failed:\n/.test(errors.text), errors.text);
        verify(errors.text.indexOf("mesa could not be updated") >= 0, errors.text);
    }

    function test_problemClearsOnceALaterCheckPlans() {
        waitForLastRun("failed.last-run.json");
        waitForPlan("ready.plan.json");
        compare(backend.status.kind, Status.Problem, "the check that follows the failed update does not clear it");
        mock.setPlan("after-failure.plan.json");
        tryCompare(backend.status, "kind", Status.UpdatesReady);
        const errors = item("runErrors");
        verify(errors.visible, "the window still shows what failed");

        errors.actions[0].trigger();
        verify(!errors.visible);
        mock.setLastRun("refused.last-run.json");
        tryCompare(errors, "visible", true);
        mock.setLastRun("failed.last-run.json");
        tryCompare(errors, "visible", false);

        // Dismissing another leaves both shown to the other tests.
        mock.setLastRun("nothing.last-run.json");
        tryCompare(backend.lastRun, "outcome", LastRun.NothingToInstall);
        backend.lastRun.dismissErrors();
    }

    function test_updatingItselfIsSaidOverTheWindow() {
        waitForPlan("ready.plan.json");
        const dialog = findChild(window, "selfUpdateDialog");
        verify(!dialog.visible);

        mock.setState("updating_itself");

        tryVerify(() => dialog.opened);
        compare(findChild(dialog.contentItem, "selfUpdateText").text, "Self-updating before handling system updates…");
        keyClick(Qt.Key_Escape);
        verify(dialog.visible, "it goes when it is done, and not before");
        verify(!item("checkAction").enabled);

        mock.setState("idle");
        tryVerify(() => !dialog.visible);
        verify(item("checkAction").enabled);
    }

    function test_refusedAndCancelled() {
        waitForLastRun("refused.last-run.json");
        compare(backend.status.kind, Status.Problem);
        compare(backend.status.summary, "The last update was refused");
        verify(!item("lastRun").visible, "it did nothing to show");
        verify(item("runErrors").text.indexOf("battery") >= 0);
        mock.setLastRun("cancelled.last-run.json");
        tryCompare(item("runErrors"), "visible", false);
        verify(!item("lastRun").visible);
        compare(backend.status.kind, Status.UpToDate);
    }

    function test_cutShort() {
        waitForLastRun("finished.last-run.json");
        compare(backend.status.kind, Status.UpToDate);
        verify(item("lastRunHeading").text.startsWith("Last update completed on "));
        const errors = item("runErrors");
        verify(errors.visible);
        compare(errors.type, Kirigami.MessageType.Information);
        verify(errors.text.indexOf("It was finished at this start") >= 0, errors.text);
        mock.setLastRun("interrupted.last-run.json");
        tryCompare(item("lastRun"), "visible", false);
        verify(errors.visible);
        compare(errors.type, Kirigami.MessageType.Information);
    }

    function test_settingsProblem() {
        waitForPlan("ready.plan.json");
        const problem = "Invalid settings prevented our updates. The config is at /etc/saferupdate.conf if you intended manual edits. (line 3: expected `=`)";
        verify(!item("settingsProblem").visible);
        mock.setSettingsProblem(problem);
        tryCompare(item("settingsProblem"), "visible", true);
        compare(item("settingsProblem").text, problem);
        compare(backend.status.kind, Status.Problem);
        compare(backend.status.summary, "Updates are paused: invalid settings");
        verify(!item("installValidated").enabled);
        verify(item("checkAction").enabled);
        item("checkAction").trigger();
        tryCompare(mock, "calls", ["Check"]);
        tryCompare(backend.client, "pending", false);
        verify(!item("callError").visible, "the reason is shown once, above");
        // Put right by hand, which only reading again finds.
        mock.editSettings("");
        window.hide();
        window.show();
        tryCompare(item("settingsProblem"), "visible", false);
        tryCompare(backend.status, "kind", Status.UpdatesReady);
        verify(item("installValidated").enabled);
    }

    function test_settingsRevertedOrLeft() {
        waitForPlan("ready.plan.json");
        mock.setSettingsProblem("Invalid settings prevented our updates. The config is at /etc/saferupdate.conf if you intended manual edits. (line 3)");
        const message = item("settingsProblem");
        tryCompare(message, "visible", true);
        item("closeProblem").trigger();
        tryCompare(message, "visible", false);
        verify(!item("installValidated").enabled, "closing the message puts nothing right");
        mock.setSettingsProblem("Invalid settings prevented our updates. The config is at /etc/saferupdate.conf if you intended manual edits. (line 4)");
        tryCompare(message, "visible", true);
        item("revertSettings").trigger();
        tryCompare(mock, "calls", ["RevertSettings", "Check"]);
    }

    function test_waitsAreSavedAndReverted() {
        mouseClick(scrollTo(item("openWaits")));
        tryVerify(() => window.pageStack.layers.depth === 2);
        const rows = item("waitRows");
        const wait = name => rows.itemAt(backend.client.waits.findIndex(wait => wait.name === name)).box;
        tryCompare(window.pageStack.layers, "busy", false);
        verify(!item("saveWaits").enabled && !item("revertWaits").enabled, "nothing is changed yet");

        wait("kernels").value = 3;
        wait("kernels").valueModified();
        compare(wait("security_fixes").value, 3, "a security fix never waits longer than another build");
        mock.refuseNext("org.freedesktop.DBus.Error.AccessDenied");
        mouseClick(item("saveWaits"));
        tryCompare(mock, "calls", ['SetWaits({"kernels":3})']);
        tryCompare(item("waitsError"), "visible", true);
        compare(wait("kernels").value, 3, "what was chosen stays, to try again");
        tryCompare(backend.client, "pending", false);

        mock.reset();
        mouseClick(item("saveWaits"));
        tryCompare(mock, "calls", ['SetWaits({"kernels":3})', "Check"]);
        mock.finish();
        tryCompare(item("saveWaits"), "enabled", false);
        tryCompare(item("revertWaits"), "enabled", true);

        mock.reset();
        mock.setWaitDays({ kernels: 3 });
        mouseClick(item("revertWaits"));
        // The rows are made again when the waits change.
        tryVerify(() => wait("kernels")?.value === 14);
        // Else it would reach the next test.
        tryVerify(() => mock.calls.includes("Check"));
    }

    function test_serviceWarnings() {
        const warnings = item("serviceWarnings");
        verify(!warnings.visible);
        mock.emitWarning("This list may be out of date. Click Check Now to refresh it.");
        tryCompare(warnings, "visible", true);
        compare(warnings.text, "This list may be out of date. Click Check Now to refresh it.");
        item("checkAction").trigger();
        tryCompare(warnings, "visible", false);
    }

    function test_about() {
        item("aboutAction").trigger();
        tryVerify(() => window.pageStack.layers.depth === 2);
        const about = window.pageStack.layers.currentItem;
        compare(about.objectName, "aboutPage");
        verify(waitForRendering(about));
    }

    function test_callRefused() {
        mock.refuseNext("org.freedesktop.DBus.Error.AccessDenied");
        item("checkAction").trigger();
        tryCompare(mock, "calls", ["Check"]);
        tryCompare(item("callError"), "visible", true);
        compare(backend.client.error, "This needs an administrator's password. You can try again. If you don't have one, ask someone who manages this computer to enter theirs.");
    }

    function test_failedUpdateIsTheRecordsToTell() {
        waitForPlan("ready.plan.json");
        mouseClick(item("installValidated"));
        tryCompare(item("progress"), "visible", true);
        mock.setLastRun("failed.last-run.json");
        mock.finish("Failed");
        tryCompare(item("runErrors"), "visible", true);
        verify(!item("callError").visible, "the error is shown once, from the record");
    }

    function test_schedule() {
        const toggle = item("scheduleSwitch");
        const time = item("scheduleTime");
        verify(toggle.visible);
        verify(!toggle.checked);
        compare(time.value, 3 * 60);
        compare(time.displayText, new Date(2000, 0, 1, 3, 0).toLocaleTimeString(Qt.locale(), Locale.ShortFormat));

        mouseClick(toggle);
        tryCompare(mock, "calls", ["SetSchedule(true, 03:00)"]);
        tryCompare(toggle, "checked", true);

        time.increase();
        time.valueModified();
        tryCompare(mock, "calls", ["SetSchedule(true, 03:00)", "SetSchedule(true, 03:30)"], 3000);
        tryCompare(backend.client, "scheduleTime", 3 * 60 + 30);
        tryCompare(backend.client, "pending", false);

        mouseClick(toggle);
        tryCompare(mock, "calls", ["SetSchedule(true, 03:00)", "SetSchedule(true, 03:30)", "SetSchedule(false)"]);
        tryCompare(toggle, "checked", false);
        compare(time.value, 3 * 60 + 30, "off keeps the time");
    }

    function test_scheduleTimeRefusedReturns() {
        mock.setScheduleState(true, "03:00");
        tryCompare(backend.client, "scheduleEnabled", true);
        mock.refuseNext("org.freedesktop.DBus.Error.AccessDenied");
        const time = item("scheduleTime");
        time.increase();
        time.valueModified();
        compare(time.value, 3 * 60 + 30);
        tryCompare(mock, "calls", ["SetSchedule(true, 03:30)"], 3000);
        tryCompare(time, "value", 3 * 60, 2000, "the box shows what the service has");
    }

    function test_scheduleChangeRefused() {
        mock.refuseNext("org.freedesktop.DBus.Error.AccessDenied");
        const toggle = item("scheduleSwitch");
        mouseClick(toggle);
        tryCompare(mock, "calls", ["SetSchedule(true, 03:00)"]);
        tryCompare(item("callError"), "visible", true);
        verify(!toggle.checked, "the switch shows what the service has");
    }
}
