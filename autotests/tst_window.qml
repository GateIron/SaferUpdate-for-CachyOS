// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

import QtQuick
import QtQuick.Controls as QQC2
import QtTest
import org.kde.kirigami as Kirigami
import com.gateiron.saferupdate

// The window in each of its states, against the mock service (mock and
// backend come from windowtest.cpp).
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

    function test_notChecked() {
        compare(backend.status.kind, Status.NotChecked);
        verify(item("notChecked").visible);
        verify(!item("remaining").visible);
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
        verify(item("remainingHeading").text.endsWith("Up to Date"), item("remainingHeading").text);
        verify(!item("lastRun").visible, "a run that found nothing says no more than the plan");
        verify(!item("updateButton").visible);
        verify(!item("skipWait").visible);
    }

    function test_updatesReady() {
        waitForPlan("ready.plan.json");
        compare(backend.status.kind, Status.UpdatesReady);
        compare(backend.status.summary, "3 updates ready");
        verify(item("remainingHeading").text.endsWith("3 Updates Ready"), item("remainingHeading").text);
        compare(backend.plan.ready.count, 3);
        verify(item("readyRows").visible);
        verify(!item("skipWait").visible);
        const update = item("updateButton");
        verify(update.visible);
        verify(update.enabled);
        mouseClick(update);
        tryCompare(mock, "calls", ["Update(false)"]);
        tryCompare(item("progress"), "visible", true);
        verify(!item("remaining").visible);
    }

    function test_heldWithReasons() {
        waitForPlan("held.plan.json");
        compare(backend.status.kind, Status.UpdatesReady);
        compare(backend.plan.readyCount, 6, "two upgrades, the archived kernel, two from the AUR and one from GateIron");
        compare(backend.plan.held.count, 13);
        compare(backend.plan.delayed.count, 2, "the new kernel and the new Qt series");
        compare(backend.plan.reported.count, 1);
        compare(backend.plan.liftedBySkip, 7, "all but the reported kernel");
        verify(item("delayedRows").visible);
        verify(item("reportedRows").visible);
        compare(backend.plan.dependent.count, 5);
        compare(backend.plan.other.count, 5);
        compare(item("heldSentence").text, "<a href=\"dependent\">5 additional updates</a> are held as dependent on components under safety validation hold. "
                + "<a href=\"other\">5 updates</a> are held for other reasons.");

        const reasons = details(backend.plan.held);
        compare(reasons.length, 13);
        const kinds = ["new_boot_build", "same_source", "reported_boot_build", "new_series", "same_group", "depends_on_held", "unsupported_gpu", "no_builder", "maintainer_changed", "new_from_aur", "base_devel", "unsigned_release", "no_signature"];
        for (const reason of reasons) {
            verify(reason !== "", "every package says why it waits");
            verify(!kinds.some(kind => reason.indexOf(kind) >= 0), "a reason shows a kind's raw name: " + reason);
        }
        verify(details(backend.plan.delayed).some(reason => reason.startsWith("The core OS. Held for safety validation until ")));
        const reported = details(backend.plan.reported)[0];
        verify(reported.startsWith("The core OS. Skipped due to reports of system-breaking failure, issues "), reported);
        for (const issue of [1199, 1203]) {
            const link = "<a href=\"https://github.com/CachyOS/linux-cachyos/issues/%1\">#%1</a>".arg(issue);
            verify(reported.indexOf(link) >= 0, reported);
        }
        verify(details(backend.plan.delayed).some(reason => reason.startsWith("A significant update that impacts many programs. Held for safety validation until ")));
        verify(reasons.some(reason => reason === "Blocked because this driver no longer supports your graphics card, which needs the nvidia-dkms-580xx driver instead."));
        verify(reasons.some(reason => reason.startsWith("SaferUpdate cannot proceed due to one or more missing components.")));
        verify(reasons.some(reason => reason.startsWith(helperWaits)), reasons);
        verify(reasons.indexOf("A dependency of example-tool. To be installed automatically with the next update.") >= 0, reasons);
        compare(details(backend.plan.foreign), ["", ""]);
        verify(versions(backend.plan.foreign).some(version => version.endsWith(" (rebuilt)")), "a rebuild says why its version stays");
        compare(backend.plan.gateiron.count, 1);
        verify(item("gateironRows").visible);
        verify(reasons.some(reason => reason.startsWith("Blocked because we could not verify the publisher.")));

        const dialog = item("listDialog");
        for (const [link, title, packages] of [["dependent", "Held as Dependent", backend.plan.dependent],
                                               ["other", "Held for Other Reasons", backend.plan.other]]) {
            item("heldSentence").linkActivated(link);
            tryCompare(dialog, "opened", true);
            compare(dialog.title, title);
            compare(dialog.sections.length, 1);
            compare(dialog.sections[0].packages, packages);
            dialog.close();
            tryCompare(dialog, "visible", false);
        }
    }

    function test_theHeadingTellsWhatIsBlockedFromWhatIsPending() {
        waitForPlan("many-held.plan.json");
        compare(backend.plan.held.count, 135);
        verify(item("remainingHeading").text.endsWith("No Updates Ready, 124 Pending Validation, 11 Blocked"), item("remainingHeading").text);
        compare(backend.status.summary, "No updates ready, 124 pending validation, 11 blocked");
        // One of them needs a library that only a waiting package has.
        compare(backend.plan.dependent.count, 122);
        verify(names(backend.plan.dependent).includes("blas"));
        compare(backend.plan.other.count, 12);
        compare(backend.plan.liftedBySkip, 123);
    }

    function test_aLongListScrollsToItsEnd() {
        waitForPlan("many-held.plan.json");
        item("heldSentence").linkActivated("dependent");
        const dialog = item("listDialog");
        tryCompare(dialog, "opened", true);
        verify(dialog.height <= window.height, "it fits in the window");
        const view = dialog.contentItem;
        const list = dialog.dialogChildren[0];
        tryVerify(() => list.implicitHeight > 122 * 20);
        tryCompare(view, "contentHeight", list.implicitHeight);
        tryCompare(view.QQC2.ScrollBar.vertical, "visible", true);
        view.QQC2.ScrollBar.vertical.position = 1 - view.QQC2.ScrollBar.vertical.size;
        const last = Array.from(list.children[0].children).find(row => row.name === names(backend.plan.dependent)[121]);
        const bottom = last.mapToItem(view, 0, last.height).y;
        verify(bottom <= view.height && bottom > view.height / 2, "the last package is in sight at " + bottom);
        dialog.close();
        tryCompare(dialog, "visible", false);
        item("heldSentence").linkActivated("dependent");
        tryCompare(dialog, "opened", true);
        compare(view.QQC2.ScrollBar.vertical.position, 0, "it opens at its start");
        dialog.close();
        tryCompare(dialog, "visible", false);
    }

    // What is on the clipboard, by pasting it.
    function pasted(): string {
        clipboard.clear();
        clipboard.paste();
        return clipboard.text;
    }

    function test_copyAllTakesTheWholeList() {
        waitForPlan("held.plan.json");
        item("heldSentence").linkActivated("other");
        const dialog = item("listDialog");
        tryCompare(dialog, "opened", true);
        dialog.customFooterActions[0].trigger();
        const lines = pasted().split("\n");
        verify(/^SaferUpdate \d+\.\d+\.\d+$/.test(lines[0]), lines[0]);
        compare(lines[2], "Held for Other Reasons");
        for (const name of names(backend.plan.other)) {
            verify(lines.some(line => line.startsWith("  " + name + "  ")), name);
        }
        dialog.close();
        tryCompare(dialog, "visible", false);
    }

    function test_copyAllTakesWhatTheWindowShows() {
        waitForPlan("held.plan.json");
        waitForLastRun("installed.last-run.json");
        item("copyAction").trigger();
        const text = pasted();
        verify(/^SaferUpdate \d+\.\d+\.\d+\n/.test(text), text);
        const inOrder = ["2 AUR updates are on hold.", "Update Installed", "Installed 27 updates.", "6 Updates Ready, 13 Pending Validation",
            "Delayed for safety validation:\n  linux-cachyos  7.3.9-1\n      The core OS. Held for safety validation until ",
            "reports of system-breaking failure, issues #1199", "5 additional updates are held as dependent on components", "From CachyOS and Arch:\n  firefox  146.0-1 → 146.0.1-1",
            "An unrecognized setting in /etc/saferupdate.conf is ignored"];
        let at = 0;
        for (const part of inOrder) {
            const found = text.indexOf(part, at);
            verify(found >= 0, part + " comes next in: " + text);
            at = found;
        }
        verify(text.indexOf("<") < 0, "plain text: " + text);
        for (const control of ["Install Now", "Skip the safety waiting period", "Update\n", "Update automatically"]) {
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

    function test_newsHoldsUntilAcknowledged() {
        waitForPlan("news.plan.json");
        const news = item("news");
        verify(news.visible);
        verify(news.text.indexOf(">Example 2.0 requires manual intervention</a>") >= 0, news.text);
        verify(details(backend.plan.held).every(reason => reason.indexOf(">Example 2.0 requires manual intervention</a>") >= 0));
        verify(news.text.startsWith("Arch Linux news specifies manual steps with this update."), news.text);
        verify(!item("updateButton").visible, "nothing installs until it is acknowledged");
        item("acknowledgeNews").trigger();
        tryCompare(mock, "calls", ["AcknowledgeNews(https://archlinux.org/news/example-20-requires-manual-intervention/, local-odd)", "Check"]);
        tryCompare(news, "visible", false);
    }

    readonly property string helperWaits: "Its maintainer has changed, which is a recurring malware risk factor. "

    function test_setAsideSaysHowLongAndInstallsNow() {
        waitForPlan("held.plan.json");
        const message = item("setAside");
        verify(message.visible);
        verify(message.text.startsWith("2 AUR updates are on hold. They will install automatically once validated, or you can install them now.<br/>"
                + "• example-helper — " + helperWaits), message.text);
        verify(message.text.endsWith("<br/>• example-codec — A dependency of example-tool. To be installed automatically with the next update."), message.text);
        item("installSetAside").trigger();
        tryCompare(mock, "calls", ["InstallSetAside(example-helper 1.1-1, example-codec 0.3-1)"]);
    }

    function test_whatIsInTheWayIsListedOrOffered() {
        waitForPlan("removals.plan.json");
        verify(item("removalRows").visible);
        compare(details(backend.plan.removals),
                ["Unused and incompatible with software to be installed.", "Unused and incompatible with software to be installed."]);
        verify(!item("setAside").visible, "it does not install by itself");
        const offers = item("removalOffers");
        const offer = offers.itemAt(0);
        compare(offer.text, "example-player — Requires removal of example-codec, which appears to have nothing depending on it. But we cannot confirm it is unused.");
        offer.actions[1].trigger();
        tryCompare(offers, "count", 0);
        backend.plan.changed();
        compare(offers.count, 0, "kept, until what it offers changes");
        window.pageStack.currentItem.skipped = [];
        tryCompare(offers, "count", 1);
        offers.itemAt(0).actions[0].trigger();
        tryCompare(mock, "calls", ["InstallSetAside(example-player 2.0-1)"]);
    }

    function test_theLastRunSaysWhatItRemoved() {
        waitForLastRun("removals.last-run.json");
        const sentence = item("lastRunSentence");
        verify(sentence.text.indexOf("Removed <a href=\"removals\">1 package</a> that was in the way.") >= 0, sentence.text);
        compare(details(backend.lastRun.removals), ["Unused and incompatible with software to be installed."]);
        sentence.linkActivated("removals");
        const dialog = item("listDialog");
        tryCompare(dialog, "opened", true);
        compare(dialog.sections[0].packages, backend.lastRun.removals);
        dialog.close();
        tryCompare(dialog, "visible", false);
    }

    function test_setAsideStaysAfterAFailedPasswordOrAClosedPrompt() {
        waitForPlan("held.plan.json");
        mock.refuseNext("org.freedesktop.DBus.Error.AccessDenied");
        item("installSetAside").trigger();
        tryCompare(item("callError"), "visible", true);
        verify(item("callError").text.startsWith("This needs an administrator's password."), item("callError").text);
        verify(item("setAside").visible);

        mock.refuseNext("com.gateiron.SaferUpdate1.Error.Cancelled");
        item("installSetAside").trigger();
        tryCompare(item("callError"), "visible", false);
        verify(item("setAside").visible, "a closed prompt is not Not Now");
    }

    function test_setAsideByTheLastRunWithNoPlan() {
        waitForLastRun("set-aside.last-run.json");
        compare(backend.plan.valid, false);
        const message = item("setAside");
        verify(message.visible);
        verify(message.text.indexOf("• example-codec — A dependency of example-viewer. To be installed automatically with the next update.") >= 0, message.text);
    }

    function test_notNowPutsOffOnlyWhatWasShown() {
        waitForPlan("held.plan.json");
        const message = item("setAside");
        item("notNow").trigger();
        tryCompare(message, "visible", false);
        compare(mock.calls, []);
        waitForLastRun("set-aside.last-run.json");
        mock.setPlan("");
        tryCompare(backend.plan, "valid", false);
        verify(message.visible, "example-codec, needed by another update in the record, is asked again");
        item("notNow").trigger();
        tryCompare(message, "visible", false);
    }

    function test_newsLinksOpenOnlyOnTheWeb() {
        waitForPlan("news.plan.json");
        const news = item("news");
        verify(news.text.indexOf("<a href=\"https://") >= 0, news.text);
        verify(news.text.indexOf("file:") < 0, news.text);
        verify(news.text.indexOf("Local &amp; odd") >= 0, news.text);
    }

    function test_skipGatesUpdate() {
        waitForPlan("waiting.plan.json");
        compare(backend.status.kind, Status.Waiting);
        verify(item("remainingHeading").text.endsWith("No Updates Ready, 3 Pending Validation"), item("remainingHeading").text);
        const skip = item("skipWait");
        const box = item("skipBox");
        const update = item("updateButton");
        verify(skip.visible);
        verify(update.visible);
        verify(!update.enabled, "nothing installs unless the wait is skipped");
        mouseMove(update);
        tryCompare(item("updateBlocked"), "visible", true);
        verify(item("updateBlocked").text.indexOf("Tick the box") >= 0);
        mouseMove(item("skipWarning"));
        tryCompare(item("updateBlocked"), "visible", false);
        mouseClick(box);
        verify(box.checked);
        verify(update.enabled);
        mouseClick(update);
        tryCompare(mock, "calls", ["Update(true)"]);
        verify(!box.checked, "skipping is chosen for one update at a time");
    }

    function test_skipIsForgottenWithItsPlan() {
        waitForPlan("waiting.plan.json");
        const box = item("skipBox");
        mouseClick(box);
        verify(box.checked);
        mock.setPlan("held.plan.json");
        tryCompare(box, "checked", false);
        // The held plan is long enough that the box can be scrolled out of
        // sight, where a mouse cannot reach it.
        box.click();
        verify(box.checked);
        mock.setPlan("ready.plan.json");
        tryCompare(item("skipWait"), "visible", false);
        verify(!box.checked, "hidden, it is forgotten");
    }

    function test_skipIsNotOfferedWhenNothingWaitsForTime() {
        waitForPlan("ready.plan.json");
        verify(!item("skipWait").visible);
        mouseClick(item("updateButton"));
        tryCompare(mock, "calls", ["Update(false)"]);
    }

    function test_moreInfoIsCentred() {
        waitForPlan("waiting.plan.json");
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
        verify(item("lastRunHeading").text.endsWith("Update Installed"), item("lastRunHeading").text);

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
        verify(item("lastRunHeading").text.endsWith("Update Failed"));
        const errors = item("runErrors");
        verify(errors.visible);
        verify(errors.text.indexOf("mesa could not be updated") >= 0, errors.text);
    }

    function test_problemClearsOnceALaterCheckPlans() {
        waitForLastRun("failed.last-run.json");
        waitForPlan("ready.plan.json");
        compare(backend.status.kind, Status.Problem, "the check that follows the failed update does not clear it");
        mock.setPlan("after-failure.plan.json");
        tryCompare(backend.status, "kind", Status.UpdatesReady);
        verify(item("runErrors").visible, "the window still shows what failed");
    }

    function test_refusedAndCancelled() {
        waitForLastRun("refused.last-run.json");
        compare(backend.status.kind, Status.Problem);
        compare(backend.status.summary, "The last update was refused");
        verify(item("lastRunHeading").text.endsWith("Update Refused"));
        verify(item("runErrors").text.indexOf("battery") >= 0);
        mock.setLastRun("cancelled.last-run.json");
        tryVerify(() => item("lastRunHeading").text.endsWith("Update Cancelled"));
        compare(backend.status.kind, Status.UpToDate);
    }

    function test_cutShort() {
        waitForLastRun("finished.last-run.json");
        compare(backend.status.kind, Status.UpToDate);
        verify(item("lastRunHeading").text.endsWith("Interrupted Update Finished"));
        const errors = item("runErrors");
        verify(errors.visible);
        compare(errors.type, Kirigami.MessageType.Information);
        verify(errors.text.indexOf("It was finished at this start") >= 0, errors.text);
        mock.setLastRun("interrupted.last-run.json");
        tryVerify(() => item("lastRunHeading").text.endsWith("Interrupted Update, Nothing Changed"));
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
        verify(!item("updateButton").enabled);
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
        verify(item("updateButton").enabled);
    }

    function test_settingsRevertedOrLeft() {
        waitForPlan("ready.plan.json");
        mock.setSettingsProblem("Invalid settings prevented our updates. The config is at /etc/saferupdate.conf if you intended manual edits. (line 3)");
        const message = item("settingsProblem");
        tryCompare(message, "visible", true);
        item("closeProblem").trigger();
        tryCompare(message, "visible", false);
        verify(!item("updateButton").enabled, "closing the message puts nothing right");
        mock.setSettingsProblem("Invalid settings prevented our updates. The config is at /etc/saferupdate.conf if you intended manual edits. (line 4)");
        tryCompare(message, "visible", true);
        item("revertSettings").trigger();
        tryCompare(mock, "calls", ["RevertSettings", "Check"]);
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
        mouseClick(item("updateButton"));
        tryCompare(mock, "calls", ["Update(false)"]);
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
