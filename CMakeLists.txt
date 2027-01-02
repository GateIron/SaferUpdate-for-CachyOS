# SPDX-FileCopyrightText: 2026 GateIron, LLC
# SPDX-License-Identifier: GPL-3.0-or-later

cmake_minimum_required(VERSION 3.16)

project(saferupdate)

# Plasma 6.8's own minimums
set(QT_MIN_VERSION "6.11.0")
# QML compiled ahead calls Qt's private symbols, which another version of Qt
# need not have.
set(QT_QML_NO_CACHEGEN ON)
set(KF6_MIN_VERSION "6.30.0")

find_package(ECM ${KF6_MIN_VERSION} REQUIRED NO_MODULE)
set(CMAKE_MODULE_PATH ${ECM_MODULE_PATH})

include(KDEInstallDirs)
include(KDECMakeSettings)
include(KDECompilerSettings NO_POLICY_SCOPE)
include(KDEClangFormat)
include(ECMDeprecationSettings)
include(ECMFindQmlModule)
include(ECMQmlModule)
include(ECMSetupVersion)

# The Cargo workspace's version. project(VERSION) takes only numbers, and so no
# pre-release (0.2.0-rc.1).
file(STRINGS Cargo.toml version_line REGEX "^version = \"[^\"]+\"$" LIMIT_COUNT 1)
string(REGEX REPLACE "^version = \"([^\"]+)\"$" "\\1" version "${version_line}")
set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS Cargo.toml)
ecm_setup_version(${version} VARIABLE_PREFIX SAFERUPDATE VERSION_HEADER saferupdate_version.h)

find_package(Qt6 ${QT_MIN_VERSION} CONFIG REQUIRED COMPONENTS Concurrent DBus Quick WaylandClient Widgets)
find_package(KF6 ${KF6_MIN_VERSION} REQUIRED COMPONENTS
    Config
    CoreAddons
    DBusAddons
    I18n
    Notifications
    StatusNotifierItem
    WindowSystem
)
find_package(PlasmaWaylandProtocols REQUIRED)
find_package(Wayland REQUIRED COMPONENTS Client)
ecm_find_qmlmodule(org.kde.coreaddons REQUIRED)
ecm_find_qmlmodule(org.kde.kirigami REQUIRED)

ecm_set_disabled_deprecation_versions(
    QT ${QT_MIN_VERSION}
    KF ${KF6_MIN_VERSION}
)

set(SAFERUPDATE_INTERFACE "${PROJECT_SOURCE_DIR}/dbus/com.gateiron.SaferUpdate1.xml")
install(FILES ${SAFERUPDATE_INTERFACE} DESTINATION ${KDE_INSTALL_DBUSINTERFACEDIR})

add_subdirectory(tray)

if(BUILD_TESTING)
    find_package(Qt6 ${QT_MIN_VERSION} CONFIG REQUIRED COMPONENTS QuickTest Test)
    add_subdirectory(autotests)
endif()

file(GLOB_RECURSE ALL_CLANG_FORMAT_SOURCE_FILES tray/*.cpp tray/*.h autotests/*.cpp autotests/*.h)
kde_clang_format(${ALL_CLANG_FORMAT_SOURCE_FILES})
