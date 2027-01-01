// SPDX-FileCopyrightText: 2026 GateIron, LLC
// SPDX-License-Identifier: GPL-3.0-or-later

//! Whether the caller may do what it asks, as polkit decides from the
//! actions in `polkit/com.gateiron.saferupdate.policy`.

use crate::error::Error;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use zbus::message::{Flags, Header};
use zbus::proxy::CacheProperties;
use zbus::zvariant::{Type, Value};
use zbus::{Connection, proxy};

/// What a caller asks to do: a polkit action for each method, but for
/// `Install`, which asks for `Update` or `InstallSetAside`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Check,
    Update,
    Cancel,
    SetSchedule,
    Postpone,
    UpdateItself,
    RunSchedule,
    RankMirrors,
    TestMirrors,
    KeepWaiting,
    AcknowledgeNews,
    InstallSetAside,
    Finish,
    Discard,
    RevertSettings,
    SetWaits,
}

impl Action {
    fn id(self) -> &'static str {
        match self {
            Self::Check => "com.gateiron.saferupdate.check",
            Self::Update => "com.gateiron.saferupdate.update",
            Self::Cancel => "com.gateiron.saferupdate.cancel",
            Self::SetSchedule => "com.gateiron.saferupdate.set-schedule",
            Self::Postpone => "com.gateiron.saferupdate.postpone",
            Self::UpdateItself => "com.gateiron.saferupdate.update-itself",
            Self::RunSchedule => "com.gateiron.saferupdate.run-schedule",
            Self::RankMirrors => "com.gateiron.saferupdate.rank-mirrors",
            Self::TestMirrors => "com.gateiron.saferupdate.test-mirrors",
            Self::KeepWaiting => "com.gateiron.saferupdate.keep-waiting",
            Self::AcknowledgeNews => "com.gateiron.saferupdate.acknowledge-news",
            Self::InstallSetAside => "com.gateiron.saferupdate.install-set-aside",
            Self::Finish => "com.gateiron.saferupdate.finish",
            Self::Discard => "com.gateiron.saferupdate.discard",
            Self::RevertSettings => "com.gateiron.saferupdate.revert-settings",
            Self::SetWaits => "com.gateiron.saferupdate.set-waits",
        }
    }
}

/// Asks polkit whether the sender of the call `header` heads may do `action`.
/// It may ask the person for a password only when the call allows it, and says
/// what for with `message`, if there is one, in place of the action's own.
pub async fn authorize(
    connection: &Connection,
    header: &Header<'_>,
    action: Action,
    message: Option<&str>,
) -> Result<(), Error> {
    let sender = header
        .sender()
        .ok_or_else(|| Error::AccessDenied("the call has no sender".to_owned()))?;
    let interactive = header
        .primary()
        .flags()
        .contains(Flags::AllowInteractiveAuth);
    let authority = AuthorityProxy::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    let result = authority
        .check_authorization(
            &Subject::bus_name(sender),
            action.id(),
            message
                .map(|message| ("polkit.message", message))
                .into_iter()
                .collect(),
            u32::from(interactive) * ALLOW_USER_INTERACTION,
            "",
        )
        .await?;
    if result.is_authorized {
        Ok(())
    } else if result
        .details
        .get("polkit.dismissed")
        .is_some_and(|value| value == "true")
    {
        // Closing the prompt is the person's choice, not a refusal.
        Err(Error::Cancelled)
    } else if result.is_challenge && !interactive {
        Err(Error::InteractiveAuthorizationRequired(format!(
            "{} needs authorization",
            action.id()
        )))
    } else {
        Err(Error::AccessDenied(format!(
            "{} is not allowed",
            action.id()
        )))
    }
}

/// polkit's `CheckAuthorizationFlags`: it may ask the person.
const ALLOW_USER_INTERACTION: u32 = 1;

/// Who asks, as polkit names a subject: here by the caller's unique name
/// on the bus, which polkit resolves to its process and user itself.
#[derive(Serialize, Type)]
struct Subject<'a> {
    kind: &'a str,
    details: HashMap<&'a str, Value<'a>>,
}

impl<'a> Subject<'a> {
    fn bus_name(name: &'a str) -> Self {
        Self {
            kind: "system-bus-name",
            details: HashMap::from([("name", Value::from(name))]),
        }
    }
}

#[derive(Deserialize, Type)]
struct AuthorizationResult {
    is_authorized: bool,
    is_challenge: bool,
    details: HashMap<String, String>,
}

#[proxy(
    interface = "org.freedesktop.PolicyKit1.Authority",
    default_service = "org.freedesktop.PolicyKit1",
    default_path = "/org/freedesktop/PolicyKit1/Authority",
    gen_blocking = false
)]
trait Authority {
    fn check_authorization(
        &self,
        subject: &Subject<'_>,
        action_id: &str,
        details: HashMap<&str, &str>,
        flags: u32,
        cancellation_id: &str,
    ) -> zbus::Result<AuthorizationResult>;
}

#[cfg(test)]
mod tests {
    use super::Action;
    use roxmltree::{Document, ParsingOptions};

    const POLICY: &str = include_str!("../../../polkit/com.gateiron.saferupdate.policy");

    #[test]
    fn the_policy_defines_each_action_and_no_other() {
        let options = ParsingOptions {
            allow_dtd: true,
            ..ParsingOptions::default()
        };
        let policy = Document::parse_with_options(POLICY, options).unwrap();
        let mut defined: Vec<&str> = policy
            .descendants()
            .filter(|node| node.has_tag_name("action"))
            .filter_map(|node| node.attribute("id"))
            .collect();
        defined.sort_unstable();
        let mut asked: Vec<&str> = [
            Action::Check,
            Action::Update,
            Action::Cancel,
            Action::SetSchedule,
            Action::Postpone,
            Action::UpdateItself,
            Action::RunSchedule,
            Action::RankMirrors,
            Action::TestMirrors,
            Action::KeepWaiting,
            Action::AcknowledgeNews,
            Action::InstallSetAside,
            Action::Finish,
            Action::Discard,
            Action::RevertSettings,
            Action::SetWaits,
        ]
        .into_iter()
        .map(Action::id)
        .collect();
        asked.sort_unstable();

        assert_eq!(defined, asked);
    }
}
