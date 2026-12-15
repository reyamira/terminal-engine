use clap::{Arg, ArgAction, Command};
use opcon::{
    Surface,
    clap::{Cli, Invocation},
};
use serde::Deserialize;
use serde_json::{Value, json};
use terminal_engine_operations::{
    Client, Permissions,
    contract::{Failure, TerminalContract},
    mcp::Server,
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_util::sync::CancellationToken;

fn command(cli: &Cli) -> Command {
    Command::new("terminal-engine-operations")
        .about("Optional CLI and stdio MCP front ends for the terminal engine")
        .after_help("Sessions live only in this process. Use batch or repl for multiple operations. Omit --session (MCP: id) to use the latest session.\nBatch reads JSON lines: {\"tool\":\"spawn\",\"arguments\":{\"executable\":\"/bin/sh\"}}\nThen: {\"tool\":\"send\",\"arguments\":{\"text\":\"printf ready\\n\"}}\nControl operations are denied unless granted with --allow or --allow-control. EOF closes every session.")
        .arg(Arg::new("allow-control").long("allow-control").global(true).action(ArgAction::SetTrue)
            .help("Grant spawn, send, resize, and terminate authority"))
        .arg(Arg::new("allow").long("allow").global(true).action(ArgAction::Append)
            .value_parser(["spawn", "send", "resize", "terminate"])
            .help("Grant one control operation; repeat to grant more"))
        .subcommand_required(true)
        .subcommands(cli.commands())
        .subcommand(Command::new("batch").about("Run CLI-projected JSON-line calls in one persistent session owner"))
        .subcommand(Command::new("repl").about("Run generated CLI commands, one shell-quoted line at a time; quit exits"))
        .subcommand(Command::new("mcp").about("Serve MCP JSON-RPC over stdin/stdout"))
        .subcommand(Command::new("schema").about("Print independent projected tool definitions")
            .arg(Arg::new("surface").long("surface").value_parser(["cli", "mcp", "rust"]).default_value("mcp")))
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
    client: &Client,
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
                Some(arguments) => match Command::new("terminal")
                    .subcommands(cli.commands())
                    .try_get_matches_from(std::iter::once("terminal".into()).chain(arguments))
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
            serde_json::from_str::<BatchCall>(&line)
                .map(|call| (call.tool, call.arguments))
                .map_err(Into::into)
        };
        match call {
            Ok((tool, arguments)) => output(
                client
                    .call(Surface::Cli, &tool, arguments, cancellation.clone())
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
    let cli = Cli::new(TerminalContract::try_registry()?)?;
    let matches = command(&cli).get_matches();
    let (mode, options) = matches.subcommand().expect("required subcommand");
    if mode == "schema" {
        let surface = match options.get_one::<String>("surface").map(String::as_str) {
            Some("cli") => Surface::Cli,
            Some("rust") => Surface::Rust,
            _ => Surface::Mcp,
        };
        println!("{}", TerminalContract::registry().tools(surface));
        return Ok(());
    }
    let client = Client::new(permissions(&matches)?)?;
    if mode == "mcp" {
        return Server::new(client)?.serve_stdio().await;
    }
    let cancellation = CancellationToken::new();
    let stop = cancellation.clone();
    let signal = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            stop.cancel();
        }
    });
    let result = if matches!(mode, "batch" | "repl") {
        lines(&client, &cli, mode == "repl", cancellation).await
    } else {
        let (tool, arguments) = invocation(&cli, &matches)?;
        let result = client
            .call(Surface::Cli, &tool, arguments, cancellation)
            .await;
        let failed = result.is_err();
        output(result);
        if failed {
            Err("The operation failed.".into())
        } else {
            Ok(())
        }
    };
    signal.abort();
    result
}
