use clap::{Arg, ArgAction, Command};
use opcon::{Surface, clap::Cli};
use serde_json::{Value, json};
use terminal_engine_operations::{
    Permissions,
    remote::{RemoteOperations, contract::RemoteContract},
};
use terminal_engine_remote::{EndpointAddr, Network, read_key};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_util::sync::CancellationToken;

pub fn command() -> Command {
    let cli = Cli::new(RemoteContract::registry()).expect("valid remote CLI schema");
    let command = Command::new("remote")
        .about("Connect to an explicitly authorized remote terminal host")
        .after_help("The key file contains exactly 32 raw secret bytes. The endpoint file contains the host's JSON EndpointAddr.\nOnly direct addresses and explicitly supplied self-hosted relays are used. No public discovery is enabled.\nUse --attach UUID to select a session. --claim explicitly claims input and requires --allow claim.\nUse batch or repl to keep one connection and its input ownership. EOF closes the connection, not the remote session.\nInput requires an explicit UUID. After uncertain delivery, query receipt; never resend with a new UUID.")
        .arg(Arg::new("key-file").long("key-file").value_name("PATH").required(true)
            .help("Private identity file; never supply secret key bytes as an argument"))
        .arg(Arg::new("endpoint-file").long("endpoint-file").value_name("PATH").required(true)
            .help("Host JSON EndpointAddr file"))
        .arg(Arg::new("relay").long("relay").value_name("URL").action(ArgAction::Append)
            .help("Explicit self-hosted relay URL; repeat for multiple relays"))
        .arg(Arg::new("attach").long("attach").value_name("UUID"))
        .arg(Arg::new("claim").long("claim").action(ArgAction::SetTrue).requires("attach"))
        .subcommand_required(true)
        .subcommands(cli.commands())
        .subcommand(Command::new("batch").about("Exchange projected JSON-line calls on one remote connection"))
        .subcommand(Command::new("repl").about("Run remote commands, one shell-quoted line at a time"))
        .subcommand(Command::new("schema").about("Print remote Opcon tool definitions")
            .arg(Arg::new("surface").long("surface").value_parser(["cli", "mcp", "rust"]).default_value("mcp")));
    #[cfg(feature = "mcp")]
    let command = command
        .subcommand(Command::new("mcp").about("Serve remote operations as MCP over stdin/stdout"));
    command
}

fn invocation(
    cli: &Cli,
    matches: &clap::ArgMatches,
) -> Result<(String, Value), Box<dyn std::error::Error>> {
    let mut invocation = cli.parse(matches)?;
    for (field, path) in invocation.json_files {
        let value = serde_json::from_reader(std::fs::File::open(path)?)?;
        invocation
            .arguments
            .as_object_mut()
            .expect("CLI argument object")
            .insert(field, value);
    }
    Ok((invocation.tool, invocation.arguments))
}

async fn lines(
    remote: &RemoteOperations,
    cli: &Cli,
    repl: bool,
    cancellation: CancellationToken,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        if repl {
            eprint!("remote> ");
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
                Some(arguments) => match Command::new("remote")
                    .subcommands(cli.commands())
                    .try_get_matches_from(std::iter::once("remote".into()).chain(arguments))
                {
                    Ok(matches) => invocation(cli, &matches),
                    Err(error) => {
                        eprint!("{error}");
                        continue;
                    }
                },
                None => Err("Unclosed command quote.".into()),
            }
        } else {
            serde_json::from_str::<super::BatchCall>(&line)
                .map(|call| (call.tool, call.arguments))
                .map_err(Into::into)
        };
        match call {
            Ok((tool, arguments)) => super::output(
                remote
                    .call(Surface::Cli, &tool, arguments, cancellation.clone())
                    .await,
            ),
            Err(error) => super::output(Err(terminal_engine_operations::contract::Failure {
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

pub async fn run(
    options: &clap::ArgMatches,
    permissions: Permissions,
    cancellation: CancellationToken,
) -> Result<(), Box<dyn std::error::Error>> {
    let (mode, settings) = options.subcommand().expect("required remote mode");
    if mode == "schema" {
        println!(
            "{}",
            RemoteContract::registry().tools(super::surface(settings))
        );
        return Ok(());
    }
    let key = read_key(std::path::Path::new(
        options
            .get_one::<String>("key-file")
            .expect("required key file"),
    ))?;
    let address: EndpointAddr = serde_json::from_reader(std::fs::File::open(
        options
            .get_one::<String>("endpoint-file")
            .expect("required endpoint file"),
    )?)?;
    let mut network = Network::direct(key);
    if let Some(relays) = options.get_many::<String>("relay") {
        network.relays = relays.map(|url| url.parse()).collect::<Result<_, _>>()?;
    }
    let remote = RemoteOperations::connect(network, address, permissions).await?;
    let result = async {
        if let Some(id) = options.get_one::<String>("attach") {
            remote
                .call(
                    Surface::Cli,
                    "attach",
                    json!({"session":id}),
                    cancellation.clone(),
                )
                .await?;
            if options.get_flag("claim") {
                remote
                    .call(Surface::Cli, "claim", json!({}), cancellation.clone())
                    .await?;
            }
        }
        #[cfg(feature = "mcp")]
        if mode == "mcp" {
            return terminal_engine_operations::mcp::Server::new_remote(remote.clone())?
                .serve_stdio()
                .await;
        }
        let cli = Cli::new(RemoteContract::try_registry()?)?;
        if matches!(mode, "batch" | "repl") {
            lines(&remote, &cli, mode == "repl", cancellation.clone()).await
        } else {
            let (tool, arguments) = invocation(&cli, options)?;
            let result = remote
                .call(Surface::Cli, &tool, arguments, cancellation.clone())
                .await;
            let failed = result.is_err();
            super::output(result);
            if failed {
                Err("The remote operation failed.".into())
            } else {
                Ok(())
            }
        }
    }
    .await;
    remote.close().await;
    result
}
