// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#include "privatebus.h"

#include <QFile>

using namespace Qt::StringLiterals;

namespace
{
// A session bus's policy with no service folders: anyone may own any name
// and call anything, and nothing is started on demand.
constexpr auto config = R"(<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir=%1</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
)";
}

PrivateBus::PrivateBus()
{
    const QString configPath = m_dir.filePath(u"bus.conf"_s);
    QFile file(configPath);
    if (!m_dir.isValid() || !file.open(QIODevice::WriteOnly) || file.write(QString::fromLatin1(config).arg(m_dir.path()).toUtf8()) < 0) {
        qFatal("cannot write the private bus's configuration");
    }
    file.close();

    m_daemon.start(u"dbus-daemon"_s, {u"--config-file=%1"_s.arg(configPath), u"--nofork"_s, u"--print-address=1"_s});
    if (!m_daemon.waitForStarted() || !m_daemon.waitForReadyRead()) {
        qFatal("cannot start dbus-daemon: %s", qPrintable(m_daemon.errorString()));
    }
    m_address = QString::fromUtf8(m_daemon.readLine().trimmed());
    qputenv("DBUS_SESSION_BUS_ADDRESS", m_address.toUtf8());
    qputenv("DBUS_SYSTEM_BUS_ADDRESS", m_address.toUtf8());
}

PrivateBus::~PrivateBus()
{
    m_daemon.terminate();
    m_daemon.waitForFinished();
}

QString PrivateBus::address() const
{
    return m_address;
}
