use std::{
    borrow::Cow,
    io::{self, IsTerminal, Write},
};

use serde_json::Value;

use super::commands::View;
use crate::{Result, device::now};

pub(super) struct Ui {
    interactive: bool,
    color: bool,
}

impl Ui {
    pub fn new() -> Self {
        let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
        let color = interactive
            && std::env::var_os("NO_COLOR").is_none()
            && std::env::var("TERM").is_ok_and(|term| term != "dumb");
        Self { interactive, color }
    }

    pub fn banner(&self) -> Result<()> {
        self.heading("TERMINAL ENGINE / DEVICE PANEL")?;
        self.line("Local owner control. Exit leaves the device service running.")?;
        self.line("Enter help for commands. Use full IDs for authorization changes.")
    }

    pub fn line(&self, text: &str) -> Result<()> {
        writeln!(io::stdout().lock(), "{}", safe(text))?;
        Ok(())
    }

    pub fn prompt(&self, text: &str) -> Result<()> {
        if self.interactive {
            let mut out = io::stdout().lock();
            if self.color {
                write!(out, "\x1b[36m{}\x1b[0m", safe(text))?;
            } else {
                write!(out, "{}", safe(text))?;
            }
            out.flush()?;
        }
        Ok(())
    }

    pub fn heading(&self, text: &str) -> Result<()> {
        let mut out = io::stdout().lock();
        if self.color {
            writeln!(out, "\n\x1b[1;36m{}\x1b[0m", safe(text))?;
        } else {
            writeln!(out, "\n{}", safe(text))?;
        }
        Ok(())
    }

    pub fn error(&self, text: &str) -> Result<()> {
        let mut out = io::stdout().lock();
        if self.color {
            writeln!(out, "\x1b[31m! {}\x1b[0m", safe(text))?;
        } else {
            writeln!(out, "! {}", safe(text))?;
        }
        Ok(())
    }

    pub fn json(&self, value: &Value) -> Result<()> {
        let text = serde_json::to_string_pretty(value)
            .map_err(|error| crate::Error::Invalid(error.to_string()))?;
        let mut shown = 0;
        for line in text.lines() {
            shown += line.len();
            if shown > 64 * 1024 {
                return self.line("[Output exceeds 64 KiB. Remaining data is not displayed.]");
            }
            self.line(line)?;
        }
        Ok(())
    }

    pub fn help(&self) -> Result<()> {
        self.heading("LOOK AROUND")?;
        self.line("  status / refresh        Local identity and authorization summary")?;
        self.line("  address                 Local endpoint address JSON for a trusted peer")?;
        self.line("  sessions                Local terminal session UUIDs")?;
        self.line("  sharing SESSION_UUID    Current device and guest grants for one session")?;
        self.line("  devices / apps          Approved identities, scopes, and expiry")?;
        self.line("  pending                 Requests that need approval")?;
        self.line("  guests                  Temporary guests, permissions, and control requests")?;
        self.line("  hosts                   Saved remote hosts and addresses")?;
        self.line("  active                  Live connections and their connection UUIDs")?;
        self.line("  outbound                Shared outbound clients and writer ownership")?;
        self.line("  diagnostics             Network state and lookup configuration")?;
        self.line("  discover / tailnet      Private discovery and configured tailnet peers")?;
        self.heading("PAIR AND AUTHORIZE")?;
        self.line(
            "  invite                  Guided one-use invitation; manual approval by default",
        )?;
        self.line("  share [SESSION_UUID]    Guided, expiring share for one session")?;
        self.line("  redeem                  Pair with a trusted host using its ticket")?;
        self.line(
            "  approve ENDPOINT_ID     Approve the pending identity and its requested grant",
        )?;
        self.line("  deny ENDPOINT_ID        Remove a pending request")?;
        self.line("  grant device ID         Set a device name, permissions, scope, and expiry")?;
        self.line("  grant app ID            Set an app name, permissions, scope, and expiry")?;
        self.line(
            "  grant publisher ID      Authorize a dedicated local app key to publish sessions",
        )?;
        self.line("  revoke device ID        Remove device authorization")?;
        self.line("  revoke app ID           Remove app or publisher authorization")?;
        self.line("  revoke guest ID         Remove a guest and close all its watches")?;
        self.line("  revoke invitation TICKET  Invalidate an unused ticket")?;
        self.line("  request-control HOST    Ask a shared host for input permission")?;
        self.line(
            "  approve-control ID      Approve a guest request; release the prior guest writer",
        )?;
        self.line("  release-control ID      Withdraw a guest's input permission")?;
        self.line("Guests can use terminal-engine-device guest without a device directory.")?;
        self.line("  disconnect UUID         Close one active connection")?;
        self.heading("HOSTS AND ADVANCED CONTROL")?;
        self.line("  remember                Save a host address; this grants no access")?;
        self.line("  forget ENDPOINT_ID      Remove a saved host and its pooled connection")?;
        self.line("  remote HOST SESSION|- REQUEST_JSON")?;
        self.line(
            "                          Send one request to a saved host; '-' means no session",
        )?;
        self.line("  {\"op\":\"status\"}       Send a complete control JSON object directly")?;
        self.line("  help / ?                Show this guide")?;
        self.line("  quit / exit             Close the panel, not the device service")?;
        self.heading("SECURITY")?;
        self.line("Unscoped read access includes screens and scrollback. Scoped access without history shows only the visible screen.")?;
        self.line("Input permission gives shell access with the session user's OS rights. History and files need separate permission.")?;
        self.line("Review pending grants before approval. An automatic invitation authorizes whoever holds its ticket.")?;
        self.line(
            "Guided changes need a final yes. Direct commands and JSON take effect immediately.",
        )?;
        self.line("Use :cancel during a guide. Ctrl-C or end-of-input closes the panel.")
    }

    pub fn view(&self, view: View, value: &Value) -> Result<()> {
        match view {
            View::Status => self.status(value),
            View::Devices => self.identities("APPROVED DEVICES", value.get("devices")),
            View::Apps => {
                self.identities("APPROVED APPS", value.get("apps"))?;
                self.identities("SESSION PUBLISHERS", value.get("publishers"))?;
                if let Some(active) = value.get("publications").filter(|v| count(Some(v)) != 0) {
                    self.heading("PUBLISHED SESSION IDS BY APP")?;
                    self.json(active)?;
                }
                Ok(())
            }
            View::Pending => {
                self.identities("PENDING APPROVAL", value.get("pending"))?;
                self.line("Inspect the full identity and grant before using approve ID or deny ID.")
            }
            View::Guests => {
                self.heading("TEMPORARY GUESTS")?;
                if let Some(guests) = value.get("guests") {
                    self.json(guests)?;
                }
                self.line(
                    "Review control_requested before approve-control ID. Files are always blocked.",
                )
            }
            View::Hosts => {
                self.heading("SAVED HOSTS")?;
                if let Some(hosts) = value
                    .get("hosts")
                    .and_then(Value::as_object)
                    .filter(|hosts| !hosts.is_empty())
                {
                    for (id, host) in hosts {
                        self.line(&format!("  {}", text(host.get("name"))))?;
                        self.line(&format!("    id: {id}"))?;
                        self.line(&format!("    address: {}", text(host.get("addr"))))?;
                    }
                    Ok(())
                } else {
                    self.line("  No saved hosts. Use discover, redeem, or remember.")
                }
            }
            View::Active => {
                self.heading("ACTIVE CONNECTIONS")?;
                match value
                    .get("active")
                    .filter(|active| count(Some(active)) != 0)
                {
                    Some(active) => self.json(active),
                    None => self.line("  No active connections."),
                }
            }
            View::Address => {
                self.heading("LOCAL ENDPOINT ADDRESS")?;
                self.json(value.get("address").unwrap_or(&Value::Null))
            }
            View::Outbound => {
                self.heading("OUTBOUND CLIENTS")?;
                self.json(value.get("outbound").unwrap_or(&Value::Null))
            }
            View::Diagnostics => {
                self.heading("NETWORK DIAGNOSTICS")?;
                self.json(value.get("diagnostics").unwrap_or(&Value::Null))
            }
            View::Sessions => {
                self.heading("LOCAL SESSIONS")?;
                match value.as_array() {
                    Some(sessions) if sessions.is_empty() => self.line("  No terminal sessions."),
                    Some(sessions) => {
                        for session in sessions {
                            self.line(&format!("  {}", text(Some(session))))?;
                        }
                        self.line("Use share SESSION_UUID to create a scoped invitation.")
                    }
                    None => self.json(value),
                }
            }
            View::Discover | View::Tailnet => {
                self.heading(if matches!(view, View::Discover) {
                    "PRIVATE DISCOVERY"
                } else {
                    "TAILNET PEERS"
                })?;
                self.json(value)
            }
        }
    }

    fn status(&self, value: &Value) -> Result<()> {
        self.heading("OVERVIEW")?;
        self.line(&format!("  Endpoint  {}", text(value.get("id"))))?;
        self.line(&format!(
            "  Approved  {} device(s) / {} app(s) / {} publisher(s)",
            count(value.get("devices")),
            count(value.get("apps")),
            count(value.get("publishers"))
        ))?;
        self.line(&format!(
            "  Activity  {} connection(s) / {} saved host(s)",
            count(value.get("active")),
            count(value.get("hosts"))
        ))?;
        self.line(&format!(
            "  Approval  {} pending request(s)",
            count(value.get("pending"))
        ))?;
        if count(value.get("pending")) != 0 {
            self.identities("NEEDS YOUR REVIEW", value.get("pending"))?;
        }
        self.line("")?;
        self.line("  Pair: invite / redeem     Inspect: devices / apps / active")?;
        self.line("  Share: sessions           Network: discover / diagnostics")
    }

    fn identities(&self, title: &str, value: Option<&Value>) -> Result<()> {
        self.heading(title)?;
        let Some(identities) = value
            .and_then(Value::as_object)
            .filter(|identities| !identities.is_empty())
        else {
            return self.line("  None.");
        };
        for (id, identity) in identities {
            self.line(&format!("  {}", text(identity.get("name"))))?;
            self.line(&format!("    id: {id}"))?;
            let grant = identity.get("grant").unwrap_or(&Value::Null);
            let scope = grant.get("session").filter(|scope| !scope.is_null());
            self.line(&format!(
                "    scope: {}",
                scope.map_or_else(|| "all sessions".into(), |scope| text(Some(scope)))
            ))?;
            let access = grant.get("access");
            let allowed = |field| {
                access
                    .and_then(|access| access.get(field))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            };
            let mut permissions = String::from(if scope.is_some() && !allowed("history") {
                "current visible screen only"
            } else {
                "live screen + scrollback"
            });
            for (field, label) in [
                ("write", ", input"),
                ("history", ", history + exports"),
                ("files", ", host files"),
            ] {
                if allowed(field) {
                    permissions.push_str(label);
                }
            }
            self.line(&format!("    access: {permissions}"))?;
            let expiry = match grant.get("expires").and_then(Value::as_u64) {
                Some(expiry) if expiry <= now() => format!("EXPIRED (unix {expiry})"),
                Some(expiry) => format!("in {}s (unix {expiry})", expiry.saturating_sub(now())),
                None => "no expiry".into(),
            };
            self.line(&format!("    expiry: {expiry}"))?;
        }
        Ok(())
    }
}

fn count(value: Option<&Value>) -> usize {
    match value {
        Some(Value::Object(object)) => object.len(),
        Some(Value::Array(array)) => array.len(),
        _ => 0,
    }
}

fn text(value: Option<&Value>) -> Cow<'_, str> {
    match value {
        Some(Value::String(text)) => Cow::Borrowed(text),
        Some(Value::Null) | None => Cow::Borrowed("-"),
        Some(value) => Cow::Owned(value.to_string()),
    }
}

// Escape terminal controls and invisible direction changes from remote identities,
// responses, diagnostics, and error messages. Only Ui's own style codes reach the TTY.
pub(super) fn unsafe_char(character: char) -> bool {
    character.is_control()
        || matches!(character, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

fn safe(text: &str) -> Cow<'_, str> {
    if !text.chars().any(unsafe_char) {
        return Cow::Borrowed(text);
    }
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            '\x1b' => escaped.push_str("\\x1b"),
            character if unsafe_char(character) => {
                use std::fmt::Write;
                let _ = write!(escaped, "\\u{{{:x}}}", character as u32);
            }
            character => escaped.push(character),
        }
    }
    Cow::Owned(escaped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_text_cannot_inject_terminal_controls_or_fake_rows() {
        let text = "host\x1b]52;c;c2VjcmV0\x07\rAPPROVED\nnext\u{202e}abc\u{009b}2J";
        let escaped = safe(text);
        assert!(!escaped.chars().any(unsafe_char));
        assert!(escaped.contains("\\x1b]52"));
        assert!(escaped.contains("\\rAPPROVED\\nnext\\u{202e}"));
        assert_eq!(safe("日本語 host"), "日本語 host");
    }
}
