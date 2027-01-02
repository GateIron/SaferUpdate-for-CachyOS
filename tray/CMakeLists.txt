# SPDX-FileCopyrightText: 2026 GateIron, LLC
# SPDX-License-Identifier: GPL-3.0-or-later

set(APP_ID com.gateiron.saferupdate-tray)

add_library(SaferUpdateTray STATIC)
ecm_add_qml_module(SaferUpdateTray URI com.gateiron.saferupdate GENERATE_PLUGIN_SOURCE)
# Qt gives the module's other targets these targets' AUTOMOC include folders,
# and may compile them before AUTOMOC has made the folders; KDE's
# -Wmissing-include-dirs then fails the build.
foreach(target SaferUpdateTray SaferUpdateTrayplugin)
    file(MAKE_DIRECTORY ${CMAKE_CURRENT_BINARY_DIR}/${target}_autogen/include)
endforeach()
ecm_target_qml_sources(SaferUpdateTray SOURCES
    Main.qml
    UpdatePage.qml
    AboutPage.qml
    ButtonRow.qml
    ConflictMessage.qml
    CountdownSection.qml
    ProgressSection.qml
    ProblemMessage.qml
    RestartMessage.qml
    LastRunSection.qml
    ChoiceSection.qml
    InstallBar.qml
    NewsDialog.qml
    PackageRows.qml
    ScheduleRow.qml
    WaitsPage.qml
    PackageListDialog.qml
    SelfUpdateDialog.qml
    UnlockDialog.qml
)

qt_add_dbus_interface(interface_sources ${SAFERUPDATE_INTERFACE} saferupdateinterface)
target_sources(SaferUpdateTray PRIVATE
    about.cpp
    backend.cpp
    clipboard.cpp
    distribution.cpp
    holds.cpp
    lastrun.cpp
    offered.cpp
    openwindows.h
    outdated.cpp
    packagelist.cpp
    plan.cpp
    restarts.cpp
    runningprograms.cpp
    runprogress.cpp
    serviceclient.cpp
    session.cpp
    stamp.cpp
    status.cpp
    unlocking.cpp
    updatechoice.cpp
    ${interface_sources}
)
target_include_directories(SaferUpdateTray PUBLIC ${CMAKE_CURRENT_SOURCE_DIR} PRIVATE ${PROJECT_BINARY_DIR})
target_compile_definitions(SaferUpdateTray PUBLIC TRANSLATION_DOMAIN="saferupdate-tray" PRIVATE APP_ID="${APP_ID}")
target_link_libraries(SaferUpdateTray PUBLIC
    Qt::DBus
    Qt::Quick
    KF6::CoreAddons
    KF6::I18n
    KF6::I18nQml
    PRIVATE
    Qt::Concurrent
    KF6::ConfigCore
)

add_library(SaferUpdateTrayDesktop STATIC notifier.cpp plasmawindows.cpp relaunch.cpp tray.cpp)
qt_generate_wayland_protocol_client_sources(SaferUpdateTrayDesktop FILES
    ${PLASMA_WAYLAND_PROTOCOLS_DIR}/plasma-window-management.xml
)
target_link_libraries(SaferUpdateTrayDesktop PUBLIC
    SaferUpdateTray
    Qt::Widgets
    KF6::DBusAddons
    KF6::Notifications
    KF6::StatusNotifierItem
    PRIVATE
    KF6::WindowSystem
    Qt::WaylandClient
    Wayland::Client
)

add_executable(saferupdate-tray main.cpp)
target_link_libraries(saferupdate-tray PRIVATE
    SaferUpdateTrayDesktop
    SaferUpdateTrayplugin
    KF6::WindowSystem
)

install(TARGETS saferupdate-tray ${KDE_INSTALL_TARGETS_DEFAULT_ARGS})
install(FILES ${APP_ID}.desktop DESTINATION ${KDE_INSTALL_APPDIR})
install(FILES ${APP_ID}.metainfo.xml DESTINATION ${KDE_INSTALL_METAINFODIR})
install(FILES autostart/${APP_ID}.desktop DESTINATION ${KDE_INSTALL_AUTOSTARTDIR})
install(FILES saferupdate-tray.notifyrc DESTINATION ${KDE_INSTALL_KNOTIFYRCDIR})
