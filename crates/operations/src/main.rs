use clap::{Arg, ArgAction, Command};
use opcon::{
    Surface,
    clap::{Cli, Invocation},
};
use serde_json::{Value, json};
#[cfg(feature = "mcp")]
use terminal_engine_operations::mcp::Server;
use terminal_engine_operations::{
    Client, Permissions,
    contract::{Failure, TerminalContract},
    policy::{OperationPolicies, OwnerPolicy},
    projection::{self, ProjectedCall},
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
    #[cfg(feature = "remote")]
    Network(terminal_engine_operations::remote::RemoteOperations),
}

impl Target {
    async fn call(
        &mut self,
        tool: &str,
        arguments: Value,
        pin: Option<&Value>,
        cancellation: CancellationToken,
    ) -> Result<Value, Failure> {
        match self {
            Self::Local(client) => {
                client
                    .call_pinned(Surface::Cli, tool, arguments, pin, cancellation)
                    .await
            }
            #[cfg(all(feature = "persistent", unix))]
            Self::Remote(remote) => remote.call_pinned(tool, arguments, pin, cancellation).await,
            #[cfg(feature = "remote")]
            Self::Network(remote) => {
                remote
                    .call_pinned(Surface::Cli, tool, arguments, pin, cancellation)
                    .await
            }
        }
    }
}

fn parse() -> Result<(clap::ArgMatches, Option<Cli>), Box<dyn std::error::Error>> {
    let allowed = vec![
        "spawn",
        "send",
        "interact",
        "resize",
        "terminate",
        "document",
        "workflow",
    ];
    #[cfg(feature = "remote")]
    let allowed = {
        let mut allowed = allowed;
        allowed.extend(["claim", "history", "checkpoint"]);
        allowed
    };
    let surfaces = vec!["cli", "mcp", "rust"];
    #[cfg(all(feature = "persistent", unix))]
    let surfaces = {
        let mut surfaces = surfaces;
        surfaces.push("socket");
        surfaces
    };
    let command = Command::new("terminal-engine-operations")
        .about("Host-authorized terminal operations")
        .after_help("Local sessions end with this process. Control operations require --allow or --allow-control.\nDocument commands require --allow document. Capture also requires explicit consent and retention limits.\nConditions use native JSON, for example --condition '{\"visible_text\":\"ready\"}'.")
        .arg(Arg::new("allow-control").long("allow-control").global(true).action(ArgAction::SetTrue)
            .help("Grant every supported operation permission"))
        .arg(Arg::new("allow").long("allow").global(true).action(ArgAction::Append)
            .value_parser(allowed)
            .help("Grant one control operation; repeat to grant more"))
        .arg(Arg::new("contract-pin").long("contract-pin").global(true).value_name("JSON")
            .help("Require this identity or manifest before any operation changes state"))
        .arg(Arg::new("launch-policy").long("launch-policy").global(true).value_name("JSON")
            .help("Trusted host launch policy, including capture consent and retention"))
        .arg(Arg::new("owner-policy").long("owner-policy").global(true).value_name("JSON")
            .help("Standalone scheduler mailbox and dispatch policy"))
        .arg(Arg::new("document-policy").long("document-policy").global(true).value_name("JSON")
            .help("Trusted host document capture ceilings and screen permission"))
        .arg(Arg::new("workflow-policy").long("workflow-policy").global(true).value_name("JSON")
            .help("Trusted host workflow validation ceilings and deadline policy"))
        .arg(Arg::new("pending-limit").long("pending-limit").global(true)
            .value_parser(clap::value_parser!(std::num::NonZeroUsize))
            .help("Maximum concurrent pending operations; default 128"))
        .subcommand_required(true);

    // Let clap consume global options and their values first. The real parse below
    // still owns validation, suggestions and help, including `help connect ...`.
    let probe = command
        .clone()
        .allow_external_subcommands(true)
        .try_get_matches()
        .ok();
    let mode = probe.as_ref().and_then(clap::ArgMatches::subcommand_name);
    let cli = match mode {
        #[cfg(all(feature = "persistent", unix))]
        Some("serve" | "connect") => None,
        #[cfg(feature = "remote")]
        Some("remote") => None,
        #[cfg(feature = "mcp")]
        Some("mcp") => None,
        #[cfg(feature = "typescript")]
        Some("typescript") => None,
        Some("batch" | "schema" | "manifest") => None,
        _ => Some(Cli::new(TerminalContract::try_registry()?)?),
    };
    let command = command
        .subcommands(cli.iter().flat_map(Cli::commands))
        .subcommand(
            Command::new("batch").about("Run CLI-projected JSON-line calls in one session owner"),
        )
        .subcommand(
            Command::new("repl")
                .about("Run generated CLI commands, one shell-quoted line at a time; quit exits"),
        )
        .subcommand(
            Command::new("schema")
                .about("Print independent projected tool definitions")
                .arg(
                    Arg::new("surface")
                        .long("surface")
                        .value_parser(surfaces.clone())
                        .default_value("mcp"),
                ),
        )
        .subcommand(
            Command::new("manifest")
                .about("Print a surface manifest and fingerprint")
                .arg(
                    Arg::new("surface")
                        .long("surface")
                        .value_parser(surfaces.clone())
                        .default_value("mcp"),
                ),
        );
    #[cfg(feature = "mcp")]
    let command = command.subcommand(
        Command::new("mcp")
            .about("Serve MCP JSON-RPC over stdin/stdout")
            .arg(
                Arg::new("require-contract-pin")
                    .long("require-contract-pin")
                    .action(ArgAction::SetTrue),
            ),
    );
    #[cfg(all(feature = "persistent", unix))]
    let socket_cli = if matches!(mode, Some("connect" | "help") | None) {
        let registry = persistent::contract::SocketContract::try_registry()?;
        let surface = persistent::contract::surface();
        Some(Cli::from_metadata(
            registry.operations(surface.clone()),
            registry.tools(surface),
        )?)
    } else {
        None
    };
    #[cfg(all(feature = "persistent", unix))]
    let command = command
        .after_help("serve keeps sessions after clients disconnect. Use serve --socket /absolute/private-dir/host.sock.\nUse connect --socket PATH batch or repl. Spawn attaches but does not claim input.\nClaim input before changing the session or document capture. EOF does not end hosted sessions.\nDocument commands require --allow document. Starting capture also requires explicit consent and retention limits.\nCapture continues until document_stop, document_clear, or termination. Use schema --surface socket for socket definitions.")
        .subcommand(Command::new("serve").about("Host persistent sessions on a private local Unix socket")
            .arg(Arg::new("socket").long("socket").required(true).value_name("ABSOLUTE_PATH"))
            .arg(Arg::new("service-policy").long("service-policy").value_name("JSON")
                .help("Persistent client admission, queue and transport deadline policy")))
        .subcommand(Command::new("connect").about("Connect to a persistent local host")
            .arg(Arg::new("socket").long("socket").required(true).value_name("ABSOLUTE_PATH"))
            .arg(Arg::new("attach").long("attach").value_name("UUID"))
            .arg(Arg::new("input").long("input").action(ArgAction::SetTrue).requires("attach")
                .help("Explicitly claim input for this connection"))
            .subcommand_required(true)
            .subcommands(socket_cli.iter().flat_map(Cli::commands))
            .subcommand(Command::new("batch").about("Exchange socket-projected JSON lines with the host"))
            .subcommand(Command::new("repl").about("Run generated socket commands; quit disconnects")));
    #[cfg(feature = "typescript")]
    let command = command.subcommand(
        Command::new("typescript")
            .about("Print projected TypeScript argument and result bindings")
            .arg(
                Arg::new("surface")
                    .long("surface")
                    .value_parser(surfaces)
                    .default_value("mcp"),
            ),
    );
    #[cfg(feature = "remote")]
    let command = command.subcommand(remote_cli::command());
    #[cfg(all(feature = "persistent", unix))]
    let cli = cli.or(socket_cli);
    Ok((command.get_matches(), cli))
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

fn policy<T: serde::de::DeserializeOwned + Default>(
    matches: &clap::ArgMatches,
    name: &str,
) -> Result<T, Failure> {
    matches
        .get_one::<String>(name)
        .map(|value| {
            serde_json::from_str(value).map_err(|error| Failure {
                code: "invalid_policy".into(),
                message: format!("--{name}: {error}"),
            })
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

fn local_client(matches: &clap::ArgMatches) -> Result<Client, Failure> {
    let mut policies = OperationPolicies {
        launch: policy(matches, "launch-policy")?,
        document: policy(matches, "document-policy")?,
        workflow: policy(matches, "workflow-policy")?,
        ..OperationPolicies::default()
    };
    if let Some(limit) = matches.get_one::<std::num::NonZeroUsize>("pending-limit") {
        policies.pending_limit = *limit;
    }
    Client::with_policies(
        permissions(matches)?,
        policies,
        policy::<OwnerPolicy>(matches, "owner-policy")?,
    )
}

fn invocation(
    cli: &Cli,
    matches: &clap::ArgMatches,
) -> Result<(String, Value), Box<dyn std::error::Error>> {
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
        Some("socket") => Surface::Named("socket".into()),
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

fn contract_pin(matches: &clap::ArgMatches) -> Result<Option<Value>, Failure> {
    matches
        .get_one::<String>("contract-pin")
        .map(|pin| {
            serde_json::from_str(pin)
                .map_err(|_| Failure::from(opcon::ContractError::contract_mismatch()))
        })
        .transpose()
}
#[cfg(all(feature = "persistent", unix))]
fn empty_arguments() -> Value {
    json!({})
}

async fn lines(
    client: &mut Target,
    repl: Option<&Cli>,
    pin: Option<&Value>,
    cancellation: CancellationToken,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        if repl.is_some() {
            eprint!("terminal> ");
        }
        let line = tokio::select! {
            _ = cancellation.cancelled() => break,
            line = lines.next_line() => match line? { Some(line) => line, None => break },
        };
        if line.trim().is_empty() {
            continue;
        }
        if repl.is_some() && matches!(line.trim(), "quit" | "exit") {
            break;
        }
        let call: Result<ProjectedCall, Box<dyn std::error::Error>> = if let Some(cli) = repl {
            match shlex::split(&line) {
                Some(arguments) => match Command::new("terminal")
                    .subcommands(cli.commands())
                    .try_get_matches_from(std::iter::once("terminal".into()).chain(arguments))
                {
                    Ok(matches) => {
                        invocation(cli, &matches).map(|(tool, arguments)| ProjectedCall {
                            tool,
                            arguments,
                            contract: None,
                        })
                    }
                    Err(error) => {
                        eprint!("{error}");
                        continue;
                    }
                },
                None => Err("Unclosed command quote.".into()),
            }
        } else {
            serde_json::from_str::<ProjectedCall>(&line).map_err(Into::into)
        };
        match call {
            Ok(call) => output(
                client
                    .call(
                        &call.tool,
                        call.arguments,
                        call.contract.as_ref().or(pin),
                        cancellation.clone(),
                    )
                    .await,
            ),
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
    let (matches, cli) = parse()?;
    let (mode, options) = matches.subcommand().expect("required subcommand");
    if matches!(mode, "schema" | "manifest") {
        let manifest = projection::manifest(surface(options))?;
        if mode == "manifest" {
            println!("{}", serde_json::to_string(&manifest)?);
        } else {
            // Preserve the existing schema command's array output.
            println!("{}", Value::Array(manifest.tools));
        }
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
    let pin = contract_pin(&matches)?;
    if matches!(mode, "remote" | "connect")
        && ([
            "launch-policy",
            "owner-policy",
            "document-policy",
            "workflow-policy",
        ]
        .iter()
        .any(|name| matches.get_one::<String>(name).is_some())
            || matches
                .get_one::<std::num::NonZeroUsize>("pending-limit")
                .is_some())
    {
        return Err("Host policy flags configure local owners, not remote connections.".into());
    }
    if !matches!(mode, "remote" | "connect") {
        let selected = if mode == "mcp" {
            Surface::Mcp
        } else {
            Surface::Cli
        };
        #[cfg(all(feature = "persistent", unix))]
        let selected = if mode == "serve" {
            persistent::contract::surface()
        } else {
            selected
        };
        projection::verify_pin(projection::registry(&selected)?, selected, pin.as_ref())?;
    }
    #[cfg(feature = "mcp")]
    if mode == "mcp" {
        let server = Server::new(local_client(&matches)?)?;
        let server = if options.get_flag("require-contract-pin") {
            server.require_contract_pin()
        } else {
            server
        };
        return server.serve_stdio().await;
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
            return persistent::serve_with_config(
                local_client(&matches)?,
                path.as_ref(),
                cancellation,
                policy::<persistent::PersistentServiceConfig>(options, "service-policy")?,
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
                remote
                    .call_pinned(
                        "attach",
                        json!({"session":id}),
                        pin.as_ref(),
                        cancellation.clone(),
                    )
                    .await?;
                if options.get_flag("input") {
                    remote
                        .call_pinned(
                            "claim",
                            empty_arguments(),
                            pin.as_ref(),
                            cancellation.clone(),
                        )
                        .await?;
                }
            }
            let (mode, _) = options.subcommand().expect("required connection mode");
            (Target::Remote(remote), mode)
        } else {
            (Target::Local(local_client(&matches)?), mode)
        };
        #[cfg(not(all(feature = "persistent", unix)))]
        let (mut target, mode) = (Target::Local(local_client(&matches)?), mode);
        let cli = || cli.as_ref().expect("generated CLI for this command");
        if matches!(mode, "batch" | "repl") {
            lines(
                &mut target,
                (mode == "repl").then(cli),
                pin.as_ref(),
                cancellation.clone(),
            )
            .await
        } else {
            let parent = if matches.subcommand_name() == Some("connect") {
                matches
                    .subcommand_matches("connect")
                    .expect("connect options")
            } else {
                &matches
            };
            let (tool, arguments) = invocation(cli(), parent)?;
            let result = target
                .call(&tool, arguments, pin.as_ref(), cancellation.clone())
                .await;
            let failed = result.is_err();
            output(result);
            if failed {
                Err("The operation failed.".into())
            } else {
                Ok(())
            }
        }
    }
    .await;
    signal.abort();
    result
}
