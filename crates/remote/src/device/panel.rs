//! Line-oriented local administration. No terminal mode changes or public listener.
mod commands;
mod input;
mod render;
mod stdin;

use std::path::Path;

use commands::{Command, View};
use input::Input;
use render::Ui;

use super::{Control, control};
use crate::{Error, Result};

/// Open the local owner panel. Closing it does not stop the device service.
pub async fn run(dir: &Path) -> Result<()> {
    let ui = Ui::new();
    let mut input = Input::new()?;
    ui.banner()?;
    ui.line(&format!("State directory: {}", dir.display()))?;
    if let Err(error) = show(dir, &ui, View::Status).await {
        ui.error(&error.to_string())?;
        ui.line("Service status is unavailable. Enter status to try again.")?;
    }
    while !input.closed {
        ui.prompt("device> ")?;
        let line = match input.line().await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(Error::Invalid(message)) => {
                ui.error(&message)?;
                continue;
            }
            Err(error) => return Err(error),
        };
        if line.trim().is_empty() {
            continue;
        }
        let command = match commands::parse(&line) {
            Ok(command) => command,
            Err(error) => {
                ui.error(&error.to_string())?;
                continue;
            }
        };
        let result = match command {
            Command::Help => ui.help(),
            Command::Exit => break,
            Command::View(view) => show(dir, &ui, view).await,
            Command::Run(command) => send(dir, &ui, command).await,
            Command::Guide(guide) => match commands::guided(guide, &mut input, &ui).await {
                Ok(Some(command)) => send(dir, &ui, command).await,
                Ok(None) => Ok(()),
                Err(_) if input.closed => break,
                Err(error) => Err(error),
            },
        };
        if let Err(error) = result {
            // Local transport errors can follow a committed mutation. Never retry it.
            ui.error(&error.to_string())?;
            if matches!(
                error,
                Error::Uncertain(_) | Error::Disconnected(_) | Error::Io(_)
            ) {
                ui.line(
                    "The request may have taken effect. Check status before you repeat a change.",
                )?;
            }
        }
    }
    ui.line("Panel closed. The device service keeps running.")
}

async fn show(dir: &Path, ui: &Ui, view: View) -> Result<()> {
    let value = control(dir, view.control()).await?;
    ui.view(view, &value)
}

async fn send(dir: &Path, ui: &Ui, command: Control) -> Result<()> {
    enum Output {
        View(View),
        Ticket,
        Pairing,
        Remote,
        Mutation,
    }
    let output = match &command {
        Control::Status => Output::View(View::Status),
        Control::Sessions => Output::View(View::Sessions),
        Control::Discover => Output::View(View::Discover),
        Control::Tailnet => Output::View(View::Tailnet),
        Control::Invite { .. } | Control::Share { .. } => Output::Ticket,
        Control::Redeem { .. } => Output::Pairing,
        Control::Remote { .. } => Output::Remote,
        _ => Output::Mutation,
    };
    let value = control(dir, command).await?;
    match output {
        Output::View(view) => ui.view(view, &value),
        Output::Ticket => {
            ui.heading("PRIVATE ONE-USE TICKET")?;
            ui.line("Share only with the intended peer. Do not paste this ticket in public logs.")?;
            ui.line("Redeem within five minutes, or sooner if its lifetime is shorter.")?;
            match value.as_str() {
                Some(ticket) => ui.line(ticket),
                None => ui.json(&value),
            }
        }
        Output::Pairing => {
            ui.heading("PAIRING RESULT")?;
            ui.json(&value)?;
            if value.get("approved").and_then(serde_json::Value::as_bool) == Some(false) {
                ui.line("Approval is pending. Ask the host owner to review the request.")
            } else {
                Ok(())
            }
        }
        Output::Remote => {
            ui.heading("REMOTE RESULT")?;
            ui.json(&value)
        }
        Output::Mutation if value.as_bool() == Some(true) => {
            ui.line("Done. Enter status to see the current state.")
        }
        Output::Mutation => ui.json(&value),
    }
}
