use crate::{Access, EndpointAddr, EndpointId, Error, Request, Result, SessionId};
use serde_json::Value;

use super::{Input, Ui};
use crate::device::{Contact, Control, Grant, Identity, now};

pub(super) enum Command {
    Help,
    Exit,
    View(View),
    Run(Control),
    Guide(Guide),
}

#[derive(Clone, Copy)]
pub(super) enum View {
    Status,
    Devices,
    Apps,
    Pending,
    Guests,
    Hosts,
    Active,
    Address,
    Outbound,
    Diagnostics,
    Sessions,
    Discover,
    Tailnet,
}

impl View {
    pub fn control(self) -> Control {
        match self {
            Self::Sessions => Control::Sessions,
            Self::Discover => Control::Discover,
            Self::Tailnet => Control::Tailnet,
            _ => Control::Status,
        }
    }
}

pub(super) enum Role {
    App,
    Publisher,
    Device,
}

pub(super) enum Guide {
    Invite,
    Share(Option<SessionId>),
    Redeem,
    Grant { role: Role, id: EndpointId },
    Remember,
}

pub(super) fn parse(line: &str) -> Result<Command> {
    let line = line.trim();
    if line.starts_with('{') {
        return serde_json::from_str(line)
            .map(Command::Run)
            .map_err(|error| invalid(&format!("invalid control JSON: {error}")));
    }
    let mut words = line.split_whitespace();
    let head = words.next().unwrap_or_default();
    if head == "remote" {
        return remote(line).map(Command::Run);
    }
    Ok(match (head, words.next(), words.next(), words.next()) {
        ("help" | "?", None, None, None) => Command::Help,
        ("quit" | "exit", None, None, None) => Command::Exit,
        ("status" | "refresh", None, None, None) => Command::View(View::Status),
        ("devices", None, None, None) => Command::View(View::Devices),
        ("apps", None, None, None) => Command::View(View::Apps),
        ("pending", None, None, None) => Command::View(View::Pending),
        ("hosts", None, None, None) => Command::View(View::Hosts),
        ("guests", None, None, None) => Command::View(View::Guests),
        ("active", None, None, None) => Command::View(View::Active),
        ("address", None, None, None) => Command::View(View::Address),
        ("outbound", None, None, None) => Command::View(View::Outbound),
        ("diagnostics", None, None, None) => Command::View(View::Diagnostics),
        ("sessions", None, None, None) => Command::View(View::Sessions),
        ("sharing", Some(session), None, None) => Command::Run(Control::Sharing {
            session: session_id(session)?,
        }),
        ("discover", None, None, None) => Command::View(View::Discover),
        ("tailnet", None, None, None) => Command::View(View::Tailnet),
        ("invite", None, None, None) => Command::Guide(Guide::Invite),
        ("share", None, None, None) => Command::Guide(Guide::Share(None)),
        ("share", Some(session), None, None) => {
            Command::Guide(Guide::Share(Some(session_id(session)?)))
        }
        ("redeem", None, None, None) => Command::Guide(Guide::Redeem),
        ("remember", None, None, None) => Command::Guide(Guide::Remember),
        ("grant", Some("app"), Some(id), None) => Command::Guide(Guide::Grant {
            role: Role::App,
            id: endpoint(id)?,
        }),
        ("grant", Some("publisher"), Some(id), None) => Command::Guide(Guide::Grant {
            role: Role::Publisher,
            id: endpoint(id)?,
        }),
        ("grant", Some("device"), Some(id), None) => Command::Guide(Guide::Grant {
            role: Role::Device,
            id: endpoint(id)?,
        }),
        ("approve", Some(id), None, None) => Command::Run(Control::Approve { id: endpoint(id)? }),
        ("deny", Some(id), None, None) => Command::Run(Control::Deny { id: endpoint(id)? }),
        ("approve-control", Some(id), None, None) => Command::Run(Control::ApproveGuestControl {
            id: endpoint(id)?,
            write: true,
        }),
        ("release-control", Some(id), None, None) => Command::Run(Control::ApproveGuestControl {
            id: endpoint(id)?,
            write: false,
        }),
        ("request-control", Some(host), None, None) => Command::Run(Control::RequestGuestControl {
            host: endpoint(host)?,
        }),
        ("revoke", Some("guest"), Some(id), None) => {
            Command::Run(Control::RevokeGuest { id: endpoint(id)? })
        }
        ("revoke", Some("invitation"), Some(ticket), None) => {
            Command::Run(Control::RevokeInvitation {
                ticket: ticket.to_owned(),
            })
        }
        ("revoke", Some("device"), Some(id), None) => {
            Command::Run(Control::RevokeDevice { id: endpoint(id)? })
        }
        ("revoke", Some("app"), Some(id), None) => {
            Command::Run(Control::RevokeApp { id: endpoint(id)? })
        }
        ("forget", Some(id), None, None) => Command::Run(Control::Forget { id: endpoint(id)? }),
        ("disconnect", Some(id), None, None) => Command::Run(Control::Disconnect {
            id: id
                .parse()
                .map_err(|_| invalid("connection ID must be a UUID"))?,
        }),
        _ => return Err(invalid("unknown command or arguments; enter help")),
    })
}

fn remote(line: &str) -> Result<Control> {
    let (_, rest) = word(line)?;
    let (host, rest) = word(rest)?;
    let (session, json) = word(rest)?;
    let request: Request = serde_json::from_str(json)
        .map_err(|error| invalid(&format!("invalid request JSON: {error}")))?;
    Ok(Control::Remote {
        host: endpoint(host)?,
        session: if session == "-" {
            None
        } else {
            Some(session_id(session)?)
        },
        request,
    })
}

fn word(input: &str) -> Result<(&str, &str)> {
    let input = input.trim_start();
    let end = input.find(char::is_whitespace).unwrap_or(input.len());
    if end == 0 || input.is_empty() {
        return Err(invalid("use remote HOST SESSION|- REQUEST_JSON"));
    }
    Ok((&input[..end], input[end..].trim_start()))
}

pub(super) async fn guided(guide: Guide, input: &mut Input, ui: &Ui) -> Result<Option<Control>> {
    ui.line("Enter :cancel at any prompt to stop without changes.")?;
    let control = match guide {
        Guide::Invite => {
            ui.heading("CREATE AN INVITATION")?;
            ui.line("Manual approval is the default. Tickets can be used once.")?;
            let name = name(input.ask(ui, "Name for the invited device", None).await?)?;
            let grant = grant(input, ui, false).await?;
            let ttl = lifetime(input, ui, "Ticket lifetime", "5m").await?;
            if ttl > 300 {
                return Err(invalid(
                    "ticket redemption lifetime cannot exceed five minutes",
                ));
            }
            let automatic = input
                .yes(ui, "Approve the ticket holder automatically?", false)
                .await?;
            if automatic {
                ui.line(
                    "Anyone with this ticket can receive this grant before the ticket expires.",
                )?;
            }
            Control::Invite {
                name,
                grant,
                ttl,
                automatic,
            }
        }
        Guide::Share(session) => {
            ui.heading("SHARE ONE SESSION")?;
            ui.line("By default, the guest sees only this session's current visible screen.")?;
            ui.line("Access expires after the share lifetime. Redeem within five minutes.")?;
            let session = match session {
                Some(session) => session,
                None => session_id(&input.ask(ui, "Session UUID (see sessions)", None).await?)?,
            };
            let name = name(input.ask(ui, "Name for this share", None).await?)?;
            let history = input
                .yes(
                    ui,
                    "Allow retained terminal history? Files stay blocked.",
                    false,
                )
                .await?;
            let write = input
                .yes(ui, "Allow requests for terminal input?", false)
                .await?;
            if write {
                ui.line("Input permission gives shell access with the session user's OS rights.")?;
                ui.line("A guest must request control. Use approve-control ID to approve it.")?;
            }
            let ttl = lifetime(input, ui, "Share lifetime", "10m").await?;
            Control::ShareHistory {
                name,
                session,
                write,
                history,
                ttl,
            }
        }
        Guide::Redeem => {
            ui.heading("REDEEM AN INVITATION")?;
            ui.line("Only pair with a trusted host. Its terminal data is untrusted.")?;
            let ticket = input.ask(ui, "Invitation ticket", None).await?;
            if ticket.is_empty() {
                return Err(invalid("a ticket is required"));
            }
            let name = name(input.ask(ui, "Name for the saved host", None).await?)?;
            Control::Redeem { ticket, name }
        }
        Guide::Grant { role, id } => {
            ui.heading(match role {
                Role::App => "SET APP AUTHORIZATION",
                Role::Publisher => "AUTHORIZE A LOCAL SESSION PUBLISHER",
                Role::Device => "SET DEVICE AUTHORIZATION",
            })?;
            ui.line("This replaces the name and full grant for this identity.")?;
            ui.line(&format!("Identity: {id}"))?;
            let name = name(input.ask(ui, "Name", None).await?)?;
            let identity = Identity {
                name,
                grant: grant(input, ui, matches!(role, Role::Publisher)).await?,
            };
            match role {
                Role::App => Control::SetApp { id, identity },
                Role::Publisher => Control::SetPublisher { id, identity },
                Role::Device => Control::SetDevice { id, identity },
            }
        }
        Guide::Remember => {
            ui.heading("SAVE A HOST")?;
            ui.line("Saving a host does not authorize it or this device.")?;
            let name = name(input.ask(ui, "Host name", None).await?)?;
            let addr: EndpointAddr = serde_json::from_str(
                &input
                    .ask(ui, "Endpoint address JSON (from trusted discovery)", None)
                    .await?,
            )
            .map_err(|error| invalid(&format!("invalid endpoint address: {error}")))?;
            Control::Remember {
                id: addr.id,
                contact: Contact { name, addr },
            }
        }
    };
    ui.heading("REVIEW")?;
    let mut preview =
        serde_json::to_value(&control).map_err(|error| invalid(&error.to_string()))?;
    if let Some(ticket) = preview.get_mut("ticket") {
        *ticket = Value::String("[ticket omitted]".into());
    }
    ui.json(&preview)?;
    if input.yes(ui, "Send this request?", false).await? {
        Ok(Some(control))
    } else {
        ui.line("Cancelled. No changes were sent.")?;
        Ok(None)
    }
}

async fn grant(input: &mut Input, ui: &Ui, publisher: bool) -> Result<Grant> {
    if publisher {
        ui.line("This key can publish selected sessions to paired devices. Without history, only the visible screen is shared.")?;
    } else {
        ui.line("Unscoped read access includes the live screen and retained scrollback.")?;
    }
    let scope = input.ask(ui, "Session UUID, or all", Some("all")).await?;
    let session = if scope == "all" {
        None
    } else {
        Some(session_id(&scope)?)
    };
    let write = input.yes(ui, "Allow terminal input?", false).await?;
    if write {
        ui.line("Input permission gives shell access with the session user's OS rights.")?;
    }
    let history = input
        .yes(ui, "Allow saved history and exports?", false)
        .await?;
    if session.is_some() && !history {
        ui.line("This scoped grant shows only the current visible screen, without scrollback.")?;
    }
    let files = if !publisher && session.is_none() {
        input.yes(ui, "Allow host file transfers?", false).await?
    } else {
        false
    };
    let lifetime = input
        .ask(
            ui,
            "Grant lifetime (seconds, 10m, 1h, 1d, or never)",
            Some("1h"),
        )
        .await?;
    let expires = if lifetime == "never" {
        None
    } else {
        Some(
            now()
                .checked_add(duration(&lifetime)?)
                .ok_or_else(|| invalid("expiry is too large"))?,
        )
    };
    Ok(Grant {
        access: Access {
            write,
            history,
            files,
        },
        session,
        expires,
    })
}

async fn lifetime(input: &mut Input, ui: &Ui, label: &str, default: &str) -> Result<u64> {
    duration(
        &input
            .ask(
                ui,
                &format!("{label} (seconds, 10m, 1h, 1d)"),
                Some(default),
            )
            .await?,
    )
}

fn duration(value: &str) -> Result<u64> {
    let value = value.trim();
    let (number, factor) = match value.as_bytes().last() {
        Some(b's') => (&value[..value.len() - 1], 1),
        Some(b'm') => (&value[..value.len() - 1], 60),
        Some(b'h') => (&value[..value.len() - 1], 3600),
        Some(b'd') => (&value[..value.len() - 1], 86400),
        _ => (value, 1),
    };
    number
        .parse::<u64>()
        .ok()
        .and_then(|number| number.checked_mul(factor))
        .filter(|seconds| *seconds > 0)
        .ok_or_else(|| invalid("use a positive duration, such as 600, 10m, 1h, or 1d"))
}

fn name(value: String) -> Result<String> {
    if value.is_empty()
        || value.chars().count() > 128
        || value.chars().any(super::render::unsafe_char)
    {
        return Err(invalid(
            "use a visible name of 1 to 128 characters without control characters",
        ));
    }
    Ok(value)
}

fn session_id(value: &str) -> Result<SessionId> {
    serde_json::from_value(Value::String(value.into()))
        .map_err(|_| invalid("session ID must be a UUID"))
}

fn endpoint(value: &str) -> Result<EndpointId> {
    value
        .parse()
        .map_err(|_| invalid("invalid endpoint ID; use the full ID from status"))
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_cannot_wrap_or_disable_expiry() {
        assert_eq!(duration("10m").unwrap(), 600);
        for value in ["0", "0h", "-1", "never", "18446744073709551615d"] {
            assert!(duration(value).is_err(), "{value}");
        }
    }

    #[test]
    fn remote_request_keeps_quoted_json_intact() {
        let host = crate::SecretKey::from_bytes(&[7; 32]).public();
        let command = parse(&format!(
            "remote {host} - {{\"download\":{{\"name\":\"a b\",\"offset\":0}}}}"
        ));
        assert!(matches!(command, Ok(Command::Run(Control::Remote {
            session: None, request: Request::Download { name, offset: 0 }, ..
        })) if name == "a b"));
    }
}
