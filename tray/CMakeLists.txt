# SPDX-FileCopyrightText: 2026 GateIron, LLC
# SPDX-License-Identifier: GPL-3.0-or-later

add_executable(saferupdate-tray)

ecm_add_qml_module(saferupdate-tray URI com.gateiron.saferupdate)
ecm_target_qml_sources(saferupdate-tray SOURCES Main.qml)

qt_add_dbus_interface(interface_sources ${SAFERUPDATE_INTERFACE} saferupdateinterface)
target_sources(saferupdate-tray PRIVATE main.cpp ${interface_sources})
target_include_directories(saferupdate-tray PRIVATE ${PROJECT_BINARY_DIR})
target_link_libraries(saferupdate-tray PRIVATE
    Qt::DBus
    Qt::Quick
    Qt::Widgets
    KF6::CoreAddons
    KF6::I18n
    KF6::I18nQml
    KF6::StatusNotifierItem
)

install(TARGETS saferupdate-tray ${KDE_INSTALL_TARGETS_DEFAULT_ARGS})
