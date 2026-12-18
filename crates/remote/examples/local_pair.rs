//! Two independently runnable processes with pinned identities and no relay or lookup.
//! See docs/operations.md for key exchange and commands. This is a local proof,
//! not WAN coverage. The host starts one fixed disposable PTY, never a shell prompt.
use std::{io::Write, path::Path, process::Command, time::Duration};
use terminal_engine_remote::{
    Access, Client, EndpointAddr, EndpointId, Host, InputStatus, Launch, Network, Replica, Request,
    Response, Server, Uuid, generate_key, read_key,
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if let [command, path] = args.as_slice()
        && command == "key"
    {
        println!("{}", generate_key(Path::new(path))?);
        return Ok(());
    }
    let [consent, role, key, peer, value] = args.as_slice() else {
        return Err("usage: local_pair key PATH | --authorized-local host KEY PEER_ID SECONDS | --authorized-local client KEY HOST_ID TARGET.json".into());
    };
    if consent != "--authorized-local" {
        return Err("local network access requires --authorized-local".into());
    }
    let peer: EndpointId = peer.parse()?;
    let secret = read_key(Path::new(key))?;
    if secret.public() == peer {
        return Err("host and client require different keys".into());
    }
    let network = Network::direct(secret);
    match role.as_str() {
        "host" => {
            let seconds: u64 = value.parse()?;
            if !(1..=300).contains(&seconds) {
                return Err("host lifetime must be 1..=300 seconds".into());
            }
            host(network, peer, Duration::from_secs(seconds)).await
        }
        "client" => {
            let target: EndpointAddr = serde_json::from_slice(&std::fs::read(value)?)?;
            if target.id != peer
                || target.addrs.is_empty()
                || target.addrs.iter().any(|route| {
                    !matches!(route,
                    iroh::TransportAddr::Ip(addr) if addr.ip().is_loopback() && addr.port() != 0)
                })
            {
                return Err("target must contain only loopback routes for the pinned host".into());
            }
            let client =
                tokio::time::timeout(Duration::from_secs(5), Client::connect(network, target))
                    .await??;
            let result = tokio::time::timeout(Duration::from_secs(5), exercise(&client)).await;
            client.close().await;
            result?
        }
        _ => Err("role must be host or client".into()),
    }
}

async fn host(network: Network, peer: EndpointId, duration: Duration) -> Result {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", "stty -echo || exit; IFS= read -r value || exit; case \"$value\" in ready) printf 'REMOTE:ready\\n' ;; *) exit 2 ;; esac"]);
    let host = Host::new(vec![Launch {
        command,
        options: Default::default(),
        history: None,
    }])?;
    let server = Server::bind(
        network,
        host,
        [(
            peer,
            Access {
                write: true,
                history: false,
                files: false,
            },
        )]
        .into(),
        None,
    )
    .await?;
    // Bind uses the engine's normal sockets. Publish only local routes. The
    // peer pin still protects every accepted connection on other interfaces.
    let mut target = server.addr();
    target.addrs = target
        .addrs
        .into_iter()
        .filter_map(|route| match route {
            iroh::TransportAddr::Ip(mut addr) => {
                addr.set_ip(if addr.is_ipv4() {
                    std::net::Ipv4Addr::LOCALHOST.into()
                } else {
                    std::net::Ipv6Addr::LOCALHOST.into()
                });
                Some(iroh::TransportAddr::Ip(addr))
            }
            _ => None,
        })
        .collect();
    let result = async {
        if target.addrs.is_empty() {
            return Err("no local target routes".into());
        }
        println!("{}", serde_json::to_string(&target)?);
        std::io::stdout().flush()?;
        tokio::select! {
            _ = tokio::time::sleep(duration) => {}, // Host lifetime, not discovery.
            signal = tokio::signal::ctrl_c() => signal?,
        }
        Ok(())
    }
    .await;
    server.shutdown().await;
    result
}

async fn exercise(client: &Client) -> Result {
    let Response::Sessions(sessions) = client.call(Request::List).await? else {
        return Err("expected session list".into());
    };
    let [session] = sessions.as_slice() else {
        return Err("expected one disposable session".into());
    };
    if !matches!(client.call(Request::Attach { session: *session }).await?, Response::Attached(id) if id == *session)
    {
        return Err("attachment failed".into());
    }
    if !matches!(client.call(Request::Claim).await?, Response::Ok) {
        return Err("writer claim failed".into());
    }
    // An accepted receipt proves admission, not child consumption. Do not retry.
    if !matches!(
        client
            .call(Request::Input {
                id: Uuid::new_v4(),
                bytes: b"ready\n".to_vec(),
            })
            .await?,
        Response::Input(InputStatus::Accepted { .. })
    ) {
        return Err("input admission failed".into());
    }
    let mut replica = Replica::new();
    while !replica.is_complete() {
        replica.watch(client).await?;
    }
    let screen = replica.session()?.read("screen", "plain")?;
    if replica.exit_code() != Some(0)
        || !screen.lines().any(|line| line.trim_end() == "REMOTE:ready")
    {
        return Err("PTY did not return the expected output and drained zero exit".into());
    }
    println!("PASS remote PTY: pinned peer, explicit claim, input, output, drained exit");
    Ok(())
}
