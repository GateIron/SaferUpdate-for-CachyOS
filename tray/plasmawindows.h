// SPDX-FileCopyrightText: 2027 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

#pragma once

#include "openwindows.h"

#include <memory>

// As Plasma tells its taskbar of them, which its desktop file asks for.
class PlasmaWindows : public OpenWindows
{
    Q_OBJECT

public:
    explicit PlasmaWindows(QObject *parent = nullptr);
    ~PlasmaWindows() override;

    void follow() override;
    bool canClose() const override;
    QList<OpenWindow> all() const override;
    void close(quint64 id) override;
    void activate(quint64 id) override;

private:
    class Management;
    std::unique_ptr<Management> m_management;
};
