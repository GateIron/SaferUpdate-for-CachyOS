// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "about.h"

#include "saferupdate_version.h"

#include <KLocalizedString>

#include <QIcon>

using namespace Qt::StringLiterals;

KAboutData aboutSaferUpdate()
{
    KAboutData about(u"saferupdate-tray"_s, i18nc("@title", "SaferUpdate"), QString::fromLatin1(SAFERUPDATE_VERSION_STRING));
    // All of it here: Kirigami's page shows no other text.
    about.setShortDescription(
        i18nc("@info",
              "An update manager for Arch-based Linux distros, including CachyOS, designed to support the fast continuous update cycle Arch distros are known "
              "for, while preventing the occasional system-breaking updates that have historically come with it.\n\n"
              "Long story short, breaking problems are usually reported within days. And it is possible to programmatically check for such reports. So, simply "
              "holding updates for a short period while we make sure no such reports come in will avoid the vast majority of issues. Most updates can still "
              "happen within days. The more risky ones, or edge cases, can take a few weeks.\n\n"
              "Since we decided to build this, we also thought we should make it a world-class software update manager. I mean, why not?"));
    about.setLicense(KAboutLicense::GPL_V3, KAboutLicense::OrLaterVersions);
    about.setCopyrightStatement(i18nc("@info:credit", "© 2026 GateIron, LLC"));
    about.setProgramLogo(QIcon::fromTheme(u"system-software-update"_s));
    about.setHomepage(u"https://gateiron.com"_s);
    // KAboutData's own default is KDE's bug tracker.
    about.setBugAddress("https://github.com/GateIron/SaferUpdate-for-CachyOS/issues"_ba);
    about.setOrganizationDomain("gateiron.com"_ba);
    about.setDesktopFileName(QStringLiteral(APP_ID));
    return about;
}
