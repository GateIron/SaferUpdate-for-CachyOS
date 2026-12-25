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
    about.setShortDescription(i18nc("@info", "Installs the updates CachyOS offers, holding back those known or likely to stop it starting."));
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
