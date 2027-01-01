// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! The model, rules and planning behind SaferUpdate for CachyOS, shared by
//! its service and its command line.

pub mod apply;
pub mod atomic;
pub mod bus;
pub mod conflicts;
mod elf;
mod entries;
mod error;
pub mod failed_build;
mod firmware;
mod foreign;
mod gateiron;
pub mod hardware;
pub mod kept;
mod language;
pub mod learned;
mod modules;
pub mod offered;
pub mod pacman;
mod passive;
pub mod plan;
pub mod planner;
pub mod record;
pub mod rules;
pub mod sources;
pub mod unplanned;
pub mod web;

pub use error::Error;
