use clap::{Arg, ArgAction, Command};
use opcon::{Surface, clap::Cli};
use serde_json::json;
use terminal_engine_operations::{
    Permissions, projection,
    remote::{RemoteOperations, contract::RemoteContract},
};
use terminal_engine_remote::{EndpointAddr, Network, read_key};
use tokio_util::sync::CancellationToken;

pub fn command() -> Command {
    Command::new("remote")
        .about("Connect to an explicitly authorized remote terminal host")
        .defer(configure)
}

fn cli() -> &'static Cli {
    static CLI: std::sync::LazyLock<Cli> = std::sync::LazyLock::new(|| {
        Cli::new(RemoteContract::registry()).expect("valid remote CLI schema")
    });
    &CLI
}

fn configure(command: Command) -> Command {
    let command = command
        .after_help("The key file contains exactly 32 raw secret bytes. The endpoint file contains the host's JSON EndpointAddr.\nOnly direct addresses and explicitly supplied self-hosted relays are used. No public discovery is enabled.\nUse --attach UUID to select a session. --claim explicitly claims input and requires --allow claim.\nUse batch or repl to keep one connection and its input ownership. EOF closes the connection, not the remote session.\nInput requires an explicit UUID. After uncertain delivery, query receipt; never resend with a new UUID.")
        .arg(Arg::new("key-file").long("key-file").value_name("PATH")
            .help("Private identity file, required for connections; never supply secret key bytes as an argument"))
        .arg(Arg::new("endpoint-file").long("endpoint-file").value_name("PATH")
            .help("Host JSON EndpointAddr file, required for connections"))
        .arg(Arg::new("relay").long("relay").value_name("URL").action(ArgAction::Append)
            .help("Explicit self-hosted relay URL; repeat for multiple relays"))
        .arg(Arg::new("attach").long("attach").value_name("UUID"))
        .arg(Arg::new("claim").long("claim").action(ArgAction::SetTrue).requires("attach"))
        .subcommand_required(true)
        .subcommands(cli().commands())
        .subcommand(Command::new("batch").about("Exchange projected JSON-line calls on one remote connection"))
        .subcommand(Command::new("repl").about("Run remote commands, one shell-quoted line at a time"))
        .subcommand(Command::new("schema").about("Print remote Opcon tool definitions")
            .arg(Arg::new("surface").long("surface").value_parser(["cli", "mcp", "rust"]).default_value("mcp")))
        .subcommand(Command::new("manifest").about("Print a remote adapter manifest and fingerprint")
            .arg(Arg::new("surface").long("surface").value_parser(["cli", "mcp", "rust"]).default_value("mcp")));
    #[cfg(feature = "typescript")]
    let command = command.subcommand(
        Command::new("typescript")
            .about("Print pinned remote TypeScript bindings")
            .arg(
                Arg::new("surface")
                    .long("surface")
                    .value_parser(["cli", "mcp", "rust"])
                    .default_value("mcp"),
            ),
    );
    #[cfg(feature = "mcp")]
    let command = command.subcommand(
        Command::new("mcp")
            .about("Serve remote operations as MCP over stdin/stdout")
            .arg(
                Arg::new("require-contract-pin")
                    .long("require-contract-pin")
                    .action(ArgAction::SetTrue),
            ),
    );
    command
}

pub async fn run(
    options: &clap::ArgMatches,
    permissions: Permissions,
    cancellation: CancellationToken,
) -> Result<(), Box<dyn std::error::Error>> {
    let (mode, settings) = options.subcommand().expect("required remote mode");
    if matches!(mode, "schema" | "manifest") {
        let manifest = RemoteContract::manifest(super::surface(settings));
        if mode == "manifest" {
            println!("{}", serde_json::to_string(&manifest)?);
        } else {
            println!("{}", serde_json::Value::Array(manifest.tools));
        }
        return Ok(());
    }
    #[cfg(feature = "typescript")]
    if mode == "typescript" {
        print!(
            "{}",
            terminal_engine_operations::typescript::generate_remote(super::surface(settings))?
        );
        return Ok(());
    }
    let pin = super::contract_pin(options)?;
    projection::verify_pin(
        RemoteContract::registry(),
        if mode == "mcp" {
            Surface::Mcp
        } else {
            Surface::Cli
        },
        pin.as_ref(),
    )?;
    // Pin verification precedes network attachment, input ownership and all mutations.
    let key = read_key(std::path::Path::new(
        options
            .get_one::<String>("key-file")
            .ok_or("Remote connections require --key-file.")?,
    ))?;
    let address: EndpointAddr = serde_json::from_reader(std::fs::File::open(
        options
            .get_one::<String>("endpoint-file")
            .ok_or("Remote connections require --endpoint-file.")?,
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
            let server = terminal_engine_operations::mcp::Server::new_remote(remote.clone())?;
            let server = if settings.get_flag("require-contract-pin") {
                server.require_contract_pin()
            } else {
                server
            };
            return server.serve_stdio().await;
        }
        if matches!(mode, "batch" | "repl") {
            super::lines(
                &mut super::Target::Network(remote.clone()),
                (mode == "repl").then(cli),
                pin.as_ref(),
                cancellation.clone(),
            )
            .await
        } else {
            let (tool, arguments) = super::invocation(cli(), options)?;
            let result = remote
                .call_pinned(
                    Surface::Cli,
                    &tool,
                    arguments,
                    pin.as_ref(),
                    cancellation.clone(),
                )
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
