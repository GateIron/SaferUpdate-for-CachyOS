# SPDX-FileCopyrightText: 2026 GateIron, LLC
# SPDX-License-Identifier: GPL-3.0-or-later

include(ECMAddTests)

# The service the window talks to, on a bus of the tests' own.
qt_add_dbus_adaptor(adaptor_sources ${SAFERUPDATE_INTERFACE} mockservice.h MockService saferupdateadaptor SaferUpdateAdaptor)
add_library(mockservice STATIC mockservice.cpp privatebus.cpp ${adaptor_sources})
target_include_directories(mockservice PUBLIC ${CMAKE_CURRENT_SOURCE_DIR} ${CMAKE_CURRENT_BINARY_DIR})
target_link_libraries(mockservice PUBLIC Qt::DBus)
target_compile_definitions(mockservice PUBLIC TEST_DATA_DIR="${CMAKE_CURRENT_SOURCE_DIR}/data")

ecm_add_test(windowtest.cpp tst_window.qml
    TEST_NAME windowtest
    LINK_LIBRARIES mockservice SaferUpdateTray SaferUpdateTrayplugin Qt::QuickTest KF6::I18nQml
)
target_compile_definitions(windowtest PRIVATE QUICK_TEST_SOURCE_DIR="${CMAKE_CURRENT_SOURCE_DIR}")

# Each state of the window, light and dark, at 100% and 200%; the renders go
# to renders/ beside the test.
add_executable(windowrender windowrender.cpp)
target_link_libraries(windowrender PRIVATE mockservice SaferUpdateTray SaferUpdateTrayplugin Qt::Widgets KF6::I18nQml)
add_test(NAME windowrender COMMAND windowrender --out ${CMAKE_CURRENT_BINARY_DIR}/renders)
set_tests_properties(windowrender PROPERTIES TIMEOUT 600)

# The tray's icon and the notifications, with the desktop's notification
# server played by the test.
ecm_add_test(traytest.cpp
    TEST_NAME traytest
    LINK_LIBRARIES mockservice SaferUpdateTrayDesktop Qt::Test
)
target_compile_definitions(traytest PRIVATE NOTIFYRC="${PROJECT_SOURCE_DIR}/tray/saferupdate-tray.notifyrc")
