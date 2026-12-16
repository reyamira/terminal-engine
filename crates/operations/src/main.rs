use clap::{Arg, ArgAction, Command};
use opcon::{
    Surface,
    clap::{Cli, Invocation},
};
use serde::Deserialize;
use serde_json::{Value, json};
#[cfg(feature = "mcp")]
use terminal_engine_operations::mcp::Server;
use terminal_engine_operations::{
    Client, Permissions,
    contract::{Failure, TerminalContract},
};
#[cfg(all(feature = "persistent", unix))]
use terminal_engine_operations::{local_socket, persistent};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_util::sync::CancellationToken;

#[cfg(feature = "remote")]
mod remote_cli;

enum Target {
    Local(Client),
    #[cfg(all(feature = "persistent", unix))]
    Remote(local_socket::Remote),
}

impl Target {
    fn is_remote(&self) -> bool {
        match self {
            Self::Local(_) => false,
            #[cfg(all(feature = "persistent", unix))]
            Self::Remote(_) => true,
        }
    }

    async fn call(
        &mut self,
        tool: &str,
        arguments: Value,
        cancellation: CancellationToken,
    ) -> Result<Value, Failure> {
        match self {
            Self::Local(client) => {
                client
                    .call(Surface::Cli, tool, arguments, cancellation)
                    .await
            }
            #[cfg(all(feature = "persistent", unix))]
            Self::Remote(remote) => remote.call_cancellable(tool, arguments, cancellation).await,
        }
    }
}

#[cfg(all(feature = "persistent", unix))]
fn session_commands() -> Vec<Command> {
    vec![
        Command::new("list").about("List persistent sessions and input ownership"),
        Command::new("attach")
            .about("Attach a session without claiming input")
            .arg(Arg::new("session").long("session").required(true)),
        Command::new("detach").about("Detach and release input"),
        Command::new("claim").about("Claim exclusive input for the attached session"),
        Command::new("release").about("Release input for the attached session"),
        Command::new("sync")
            .about("Read incremental state, or full state after a gap or host restart")
            .arg(
                Arg::new("cursor")
                    .long("cursor")
                    .value_name("JSON")
                    .help("Cursor from the previous sync response; omit for full state"),
            ),
    ]
}

fn command(cli: &Cli) -> Command {
    let allowed = vec!["spawn", "send", "interact", "resize", "terminate"];
    #[cfg(feature = "remote")]
    let allowed = {
        let mut allowed = allowed;
        allowed.extend(["claim", "history", "checkpoint"]);
        allowed
    };
    let command = Command::new("terminal-engine-operations")
        .about("Host-authorized terminal operations")
        .after_help("Local sessions end with this process. Control operations require --allow or --allow-control.\nConditions use native JSON, for example --condition '{\"visible_text\":\"ready\"}'.")
        .arg(Arg::new("allow-control").long("allow-control").global(true).action(ArgAction::SetTrue)
            .help("Grant every supported operation permission"))
        .arg(Arg::new("allow").long("allow").global(true).action(ArgAction::Append)
            .value_parser(allowed)
            .help("Grant one control operation; repeat to grant more"))
        .subcommand_required(true)
        .subcommands(cli.commands())
        .subcommand(Command::new("batch").about("Run CLI-projected JSON-line calls in one session owner"))
        .subcommand(Command::new("repl").about("Run generated CLI commands, one shell-quoted line at a time; quit exits"))
        .subcommand(Command::new("schema").about("Print independent projected tool definitions")
            .arg(Arg::new("surface").long("surface").value_parser(["cli", "mcp", "rust"]).default_value("mcp")));
    #[cfg(feature = "mcp")]
    let command =
        command.subcommand(Command::new("mcp").about("Serve MCP JSON-RPC over stdin/stdout"));
    #[cfg(all(feature = "persistent", unix))]
    let command = command
        .after_help("serve keeps sessions after clients disconnect. Use serve --socket /absolute/private-dir/host.sock.\nUse connect --socket PATH batch or repl. Spawn attaches but does not claim input.\nClaim input before send, interact, resize, or terminate. EOF does not end hosted sessions.")
        .subcommand(Command::new("serve").about("Host persistent sessions on a private local Unix socket")
            .arg(Arg::new("socket").long("socket").required(true).value_name("ABSOLUTE_PATH")))
        .subcommand(Command::new("connect").about("Connect to a persistent local host")
            .arg(Arg::new("socket").long("socket").required(true).value_name("ABSOLUTE_PATH"))
            .arg(Arg::new("attach").long("attach").value_name("UUID"))
            .arg(Arg::new("input").long("input").action(ArgAction::SetTrue).requires("attach")
                .help("Explicitly claim input for this connection"))
            .subcommand_required(true)
            .subcommands(cli.commands())
            .subcommands(session_commands())
            .subcommand(Command::new("batch").about("Exchange CLI-projected JSON lines with the host"))
            .subcommand(Command::new("repl").about("Run terminal and list, attach, detach, claim, release, sync commands")));
    #[cfg(feature = "typescript")]
    let command = command.subcommand(
        Command::new("typescript")
            .about("Print projected TypeScript argument and result bindings")
            .arg(
                Arg::new("surface")
                    .long("surface")
                    .value_parser(["cli", "mcp", "rust"])
                    .default_value("mcp"),
            ),
    );
    #[cfg(feature = "remote")]
    let command = command.subcommand(remote_cli::command());
    command
}

fn permissions(matches: &clap::ArgMatches) -> Result<Permissions, Failure> {
    let mut permissions = if matches.get_flag("allow-control") {
        Permissions::all()
    } else {
        Permissions::read_only()
    };
    if let Some(allowed) = matches.get_many::<String>("allow") {
        for operation in allowed {
            permissions = permissions.allow(operation)?;
        }
    }
    Ok(permissions)
}

fn invocation(
    cli: &Cli,
    matches: &clap::ArgMatches,
) -> Result<(String, Value), Box<dyn std::error::Error>> {
    #[cfg(all(feature = "persistent", unix))]
    match matches.subcommand() {
        Some(("attach", options)) => {
            return Ok((
                "attach".into(),
                json!({"session":options.get_one::<String>("session")}),
            ));
        }
        Some(("sync", options)) => {
            let cursor = options
                .get_one::<String>("cursor")
                .map(|cursor| serde_json::from_str::<Value>(cursor))
                .transpose()?;
            return Ok(("sync".into(), json!({"cursor":cursor})));
        }
        Some((tool @ ("list" | "detach" | "claim" | "release"), _)) => {
            return Ok((tool.into(), empty_arguments()));
        }
        _ => {}
    }
    let Invocation {
        tool,
        mut arguments,
        json_files,
        ..
    } = cli.parse(matches)?;
    for (field, path) in json_files {
        let value = serde_json::from_reader(std::fs::File::open(path)?)?;
        arguments
            .as_object_mut()
            .expect("CLI arguments object")
            .insert(field, value);
    }
    Ok((tool, arguments))
}

fn surface(options: &clap::ArgMatches) -> Surface {
    match options.get_one::<String>("surface").map(String::as_str) {
        Some("cli") => Surface::Cli,
        Some("rust") => Surface::Rust,
        _ => Surface::Mcp,
    }
}

fn output(result: Result<Value, Failure>) {
    let value = match result {
        Ok(value) => json!({"ok": true, "result": value}),
        Err(error) => json!({"ok": false, "error": error}),
    };
    println!("{value}");
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchCall {
    tool: String,
    #[serde(default = "empty_arguments")]
    arguments: Value,
}
fn empty_arguments() -> Value {
    json!({})
}

async fn lines(
    client: &mut Target,
    cli: &Cli,
    repl: bool,
    cancellation: CancellationToken,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        if repl {
            eprint!("terminal> ");
        }
        let line = tokio::select! {
            _ = cancellation.cancelled() => break,
            line = lines.next_line() => match line? { Some(line) => line, None => break },
        };
        if line.trim().is_empty() {
            continue;
        }
        if repl && matches!(line.trim(), "quit" | "exit") {
            break;
        }
        let call: Result<(String, Value), Box<dyn std::error::Error>> = if repl {
            match shlex::split(&line) {
                Some(arguments) => match {
                    let command = Command::new("terminal").subcommands(cli.commands());
                    #[cfg(all(feature = "persistent", unix))]
                    let command = if client.is_remote() {
                        command.subcommands(session_commands())
                    } else {
                        command
                    };
                    command
                        .try_get_matches_from(std::iter::once("terminal".into()).chain(arguments))
                } {
                    Ok(matches) => invocation(cli, &matches),
                    Err(error) => {
                        eprint!("{error}");
                        continue;
                    }
                },
                None => Err("Unclosed command quote.".into()),
            }
        } else {
            serde_json::from_str::<BatchCall>(&line)
                .map(|call| (call.tool, call.arguments))
                .map_err(Into::into)
        };
        match call {
            Ok((tool, arguments)) => {
                output(client.call(&tool, arguments, cancellation.clone()).await)
            }
            Err(error) => output(Err(Failure {
                code: "invalid_input".into(),
                message: error.to_string(),
            })),
        }
        if cancellation.is_cancelled() {
            break;
        }
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::new(TerminalContract::try_registry()?)?;
    let matches = command(&cli).get_matches();
    let (mode, options) = matches.subcommand().expect("required subcommand");
    if mode == "schema" {
        println!("{}", TerminalContract::registry().tools(surface(options)));
        return Ok(());
    }
    #[cfg(feature = "typescript")]
    if mode == "typescript" {
        print!(
            "{}",
            terminal_engine_operations::typescript::generate(surface(options))?
        );
        return Ok(());
    }
    #[cfg(feature = "mcp")]
    if mode == "mcp" {
        return Server::new(Client::new(permissions(&matches)?)?)?
            .serve_stdio()
            .await;
    }
    let cancellation = CancellationToken::new();
    let stop = cancellation.clone();
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let signal = tokio::spawn(async move {
        tokio::select! { _ = interrupt.recv() => {}, _ = terminate.recv() => {} }
        stop.cancel();
    });
    let result = async {
        #[cfg(all(feature = "persistent", unix))]
        if mode == "serve" {
            let path = options
                .get_one::<String>("socket")
                .expect("required socket");
            return persistent::serve(
                Client::new(permissions(&matches)?)?,
                path.as_ref(),
                cancellation,
            )
            .await;
        }
        #[cfg(feature = "remote")]
        if mode == "remote" {
            return remote_cli::run(options, permissions(&matches)?, cancellation).await;
        }
        #[cfg(all(feature = "persistent", unix))]
        let (mut target, mode) = if mode == "connect" {
            let path = options
                .get_one::<String>("socket")
                .expect("required socket");
            let mut remote = local_socket::Remote::new(path.as_ref()).await?;
            if let Some(id) = options.get_one::<String>("attach") {
                remote.call("attach", json!({"session":id})).await?;
                if options.get_flag("input") {
                    remote.call("claim", empty_arguments()).await?;
                }
            }
            let (mode, _) = options.subcommand().expect("required connection mode");
            (Target::Remote(remote), mode)
        } else {
            (Target::Local(Client::new(permissions(&matches)?)?), mode)
        };
        #[cfg(not(all(feature = "persistent", unix)))]
        let (mut target, mode) = (Target::Local(Client::new(permissions(&matches)?)?), mode);
        let result = if matches!(mode, "batch" | "repl") {
            lines(&mut target, &cli, mode == "repl", cancellation.clone()).await
        } else {
            let parent = if matches.subcommand_name() == Some("connect") {
                matches
                    .subcommand_matches("connect")
                    .expect("connect options")
            } else {
                &matches
            };
            let (tool, arguments) = invocation(&cli, parent)?;
            let result = target.call(&tool, arguments, cancellation.clone()).await;
            let failed = result.is_err();
            output(result);
            if failed {
                Err("The operation failed.".into())
            } else {
                Ok(())
            }
        };
        if target.is_remote() && !cancellation.is_cancelled() {
            target
                .call("detach", empty_arguments(), cancellation)
                .await?;
        }
        result
    }
    .await;
    signal.abort();
    result
}
