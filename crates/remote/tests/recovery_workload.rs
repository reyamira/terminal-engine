//! On-demand, real process and UDP faults. Run scripts/remote-faults.sh.
#![cfg(target_os = "linux")]

use std::{io::Write, process::Stdio, time::Duration};

use iroh::{
    Endpoint, RelayMode, Watcher,
    endpoint::{QuicTransportConfig, presets},
};
use terminal_engine_remote::{
    Access, Client, EndpointAddr, Error, Host, InputStatus, Launch, Lifecycle, NEGOTIATION_ALPN,
    Replica, Request, Response, SecretKey, Server, SessionId, TERMINAL_ALPN, Uuid,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, ChildStdout, Command},
};

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;
const TABLE: &str = "terminal_engine_remote_faults";

fn key() -> SecretKey {
    SecretKey::from_bytes(&[42; 32])
}

fn require_isolation() -> Result<()> {
    let parent = std::env::var_os("TERMINAL_ENGINE_FAULT_PARENT_NETNS")
        .ok_or("run scripts/remote-faults.sh")?;
    if std::fs::read_link("/proc/self/ns/net")?.as_os_str() == parent {
        return Err("refusing faults in the parent network namespace".into());
    }
    // A pre-existing sysfs mount can still expose the parent namespace's links.
    // Query the kernel through ip in this process's network namespace instead.
    let links = std::process::Command::new("ip")
        .args(["-brief", "link"])
        .output()?;
    if !links.status.success() {
        return Err("cannot inspect isolated network interfaces".into());
    }
    let links = String::from_utf8(links.stdout)?;
    if !links
        .lines()
        .any(|line| line.split_whitespace().next() == Some("lo"))
        || links
            .lines()
            .any(|line| line.split_whitespace().next() != Some("lo"))
    {
        return Err("faults require a loopback-only network namespace".into());
    }
    Ok(())
}

// Test-only transport deadlines make abrupt process death observable in seconds.
// These settings do not measure or change the production transport defaults.
async fn endpoint(secret: SecretKey) -> Result<Endpoint> {
    let endpoint = Endpoint::builder(presets::Minimal)
        .secret_key(secret)
        .alpns(vec![NEGOTIATION_ALPN.to_vec(), TERMINAL_ALPN.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .clear_address_lookup()
        .transport_config(
            QuicTransportConfig::builder()
                .max_idle_timeout(Some(Duration::from_secs(1).try_into()?))
                .keep_alive_interval(Duration::from_millis(100))
                .default_path_max_idle_timeout(Duration::from_secs(1))
                .default_path_keep_alive_interval(Duration::from_millis(100))
                .build(),
        )
        .bind()
        .await?;
    let mut addresses = endpoint.watch_addr();
    while !addresses.get().ip_addrs().any(|addr| addr.port() != 0) {
        addresses.updated().await?;
    }
    Ok(endpoint)
}

fn event(value: serde_json::Value) {
    println!("FAULT_EVENT {value}");
    std::io::stdout().flush().unwrap();
}

struct Process {
    child: Child,
    output: BufReader<ChildStdout>,
}
impl Process {
    fn spawn(role: &str, address: Option<&EndpointAddr>) -> Result<Self> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(["--ignored", "--exact", "fault_child", "--nocapture"])
            .env("TERMINAL_ENGINE_FAULT_ROLE", role)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        if let Some(address) = address {
            command.env(
                "TERMINAL_ENGINE_FAULT_ADDR",
                serde_json::to_string(address)?,
            );
        }
        let mut child = command.spawn()?;
        let output = BufReader::new(child.stdout.take().ok_or("missing child stdout")?);
        Ok(Self { child, output })
    }
    async fn event(&mut self) -> Result<serde_json::Value> {
        loop {
            let mut line = String::new();
            if self.output.read_line(&mut line).await? == 0 {
                return Err("child exited before event".into());
            }
            if let Some((_, json)) = line.split_once("FAULT_EVENT ") {
                return Ok(serde_json::from_str(json)?);
            }
        }
    }
    async fn kill(&mut self) -> Result<()> {
        self.child.kill().await?;
        assert!(!self.child.wait().await?.success());
        Ok(())
    }
}

async fn attach(client: &Client) -> Result<SessionId> {
    let Response::Sessions(sessions) = client.call(Request::List).await? else {
        panic!("missing sessions")
    };
    let session = sessions[0];
    client.call(Request::Attach { session }).await?;
    Ok(session)
}

async fn input(client: &Client, id: Uuid, bytes: &[u8]) -> Result<terminal_engine::InputReceipt> {
    let Response::Input(InputStatus::Accepted { receipt, .. }) = client
        .call(Request::Input {
            id,
            bytes: bytes.to_vec(),
        })
        .await?
    else {
        panic!("missing accepted receipt")
    };
    Ok(receipt)
}

async fn output(replica: &mut Replica, client: &Client, expected: &str) -> Result<()> {
    loop {
        let screen = replica.session()?.read("screen", "plain")?;
        assert!(!screen.contains("BAD-INPUT"));
        if screen.lines().any(|line| line.trim_end() == expected) {
            return Ok(());
        }
        replica.watch(client).await?;
    }
}

fn nft(args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("nft").args(args).output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8(output.stdout)?)
}
struct Blackhole;
impl Blackhole {
    fn start() -> Result<Self> {
        nft(&[
            "add", "rule", "inet", TABLE, "output", "meta", "l4proto", "udp", "counter", "drop",
        ])?;
        Ok(Self)
    }
    fn dropped(&self) -> Result<()> {
        let rules = nft(&["list", "chain", "inet", TABLE, "output"])?;
        let words: Vec<_> = rules.split_whitespace().collect();
        assert!(
            words
                .windows(2)
                .any(|pair| pair[0] == "packets" && pair[1].parse::<u64>().unwrap_or(0) > 0),
            "fault did not drop UDP packets"
        );
        Ok(())
    }
}
impl Drop for Blackhole {
    fn drop(&mut self) {
        let _ = nft(&["flush", "chain", "inet", TABLE, "output"]);
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "subprocess helper; invoked only by real_fault_workload"]
async fn fault_child() -> Result<()> {
    require_isolation()?;
    match std::env::var("TERMINAL_ENGINE_FAULT_ROLE")?.as_str() {
        "host" => {
            let mut command = std::process::Command::new("/bin/sh");
            command.args(["-c", "stty raw -echo || exit; n=0; printf 'READY\\r\\n'; while IFS= read -r line; do case \"$line\" in write) n=$((n+1)); printf 'COUNT=%s\\r\\n' \"$n\" ;; report) printf 'REPORT=%s\\r\\n' \"$n\" ;; *) printf 'BAD-INPUT\\r\\n' ;; esac; done"]);
            let host = std::sync::Arc::new(Host::new(vec![Launch {
                command,
                options: Default::default(),
                history: None,
            }])?);
            let endpoint = endpoint(SecretKey::from_bytes(&[43; 32])).await?;
            let server = Server::on_shared_endpoint(
                endpoint.clone(),
                host,
                [(key().public(), Access::ALL)].into(),
                None,
            )?;
            event(serde_json::json!({"address": server.addr()}));
            std::future::pending::<()>().await;
        }
        "client" => {
            let address = serde_json::from_str(&std::env::var("TERMINAL_ENGINE_FAULT_ADDR")?)?;
            let endpoint = endpoint(key()).await?;
            let client = Client::connect_on(endpoint, address).await?;
            attach(&client).await?;
            client.call(Request::Claim).await?;
            let id = Uuid::new_v4();
            let receipt = input(&client, id, b"write\n").await?;
            let mut replica = Replica::new();
            replica.sync(&client).await?;
            output(&mut replica, &client, "COUNT=1").await?;
            // The client is killed with an actual output watch outstanding.
            let watch = replica.watch(&client);
            tokio::pin!(watch);
            tokio::select! { biased;
                result = &mut watch => panic!("unexpected idle watch: {result:?}"),
                () = std::future::ready(()) => {},
            }
            event(serde_json::json!({"id": id, "receipt": receipt}));
            watch.await?;
        }
        _ => return Err("unknown child role".into()),
    }
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "real local UDP blackholes and SIGKILL; run scripts/remote-faults.sh"]
async fn real_fault_workload() -> Result<()> {
    require_isolation()?;
    tokio::time::timeout(Duration::from_secs(25), async {
        let mut host = Process::spawn("host", None)?;
        let address: EndpointAddr = serde_json::from_value(host.event().await?["address"].clone())?;
        let mut dead_client = Process::spawn("client", Some(&address))?;
        let evidence = dead_client.event().await?;
        let saved_id: Uuid = serde_json::from_value(evidence["id"].clone())?;
        let saved_receipt: terminal_engine::InputReceipt = serde_json::from_value(evidence["receipt"].clone())?;
        let client_endpoint = endpoint(key()).await?;
        let client = Client::connect_on(client_endpoint.clone(), address.clone()).await?;
        attach(&client).await?;
        assert!(client.call(Request::Claim).await.is_err(), "concurrent owner acquired writer");
        let mut room = client.collaboration().await?;
        dead_client.kill().await?;
        while room.writer.is_some() { room = client.watch_collaboration(Some(room.cursor)).await?; }
        client.call(Request::Claim).await?;
        let Response::Input(InputStatus::Accepted { receipt, .. }) = client.call(Request::Receipt { id: saved_id }).await? else { panic!("client death lost host evidence") };
        assert_eq!(receipt, saved_receipt);
        let mut replica = Replica::new();
        replica.sync(&client).await?;
        input(&client, Uuid::new_v4(), b"report\n").await?;
        output(&mut replica, &client, "REPORT=1").await?;
        println!("PASS abrupt_client_death receipt_retained=true writer_released=true");

        let generation = client.generation();
        for round in 0..3 {
            let blackhole = Blackhole::start()?;
            let id = Uuid::new_v4();
            let operation = input(&client, id, b"write\n");
            tokio::pin!(operation);
            // This deadline defines fault duration; it does not poll for progress.
            tokio::select! { biased;
                result = &mut operation => panic!("write crossed UDP blackhole: {result:?}"),
                () = tokio::time::sleep(Duration::from_millis(60)) => {},
            }
            blackhole.dropped()?;
            drop(blackhole);
            let receipt = operation.await?;
            let Response::Input(InputStatus::Accepted { receipt: found, .. }) = client.call(Request::Receipt { id }).await? else { panic!("lost delivered receipt") };
            assert_eq!(receipt, found);
            output(&mut replica, &client, &format!("COUNT={}", round + 2)).await?;
            assert_eq!(client.generation(), generation);
        }
        println!("PASS repeated_udp_interruption rounds=3 exact_child_effects=true");

        let blackhole = Blackhole::start()?;
        let id = Uuid::new_v4();
        assert!(matches!(client.call(Request::Input { id, bytes: b"write\n".to_vec() }).await, Err(Error::Uncertain(_))));
        blackhole.dropped()?;
        drop(blackhole);
        client.resume().await?;
        assert_eq!(client.lifecycle(), Lifecycle::Connected);
        assert_eq!(client.diagnostics().await["commands"]["writer"], "unclaimed");
        assert!(matches!(client.call(Request::Receipt { id }).await?, Response::Input(InputStatus::Unknown)));
        client.call(Request::Claim).await?;
        input(&client, Uuid::new_v4(), b"report\n").await?;
        replica.sync(&client).await?;
        output(&mut replica, &client, "REPORT=4").await?;
        println!("PASS expired_udp_connection uncertain_not_replayed=true attachment_restored=true");

        // Eight configured candidates must share one replacement budget.
        let budget_client = Client::connect_candidates(
            terminal_engine_remote::Network::direct(key()),
            vec![address.clone(); 8],
        ).await?;
        let blackhole = Blackhole::start()?;
        let failure = tokio::time::timeout(
            Duration::from_millis(10_500), budget_client.reconnect(),
        ).await.expect("candidate retries exceeded the total reconnect budget");
        assert!(failure.is_err());
        blackhole.dropped()?;
        drop(blackhole);
        assert_eq!(budget_client.lifecycle(), Lifecycle::Disconnected);
        budget_client.close().await;
        client.resume().await?;
        replica.sync(&client).await?;
        println!("PASS reconnect_budget candidates=8 total_deadline_seconds=10");

        let mut lifecycle = client.subscribe_lifecycle();
        let mut watch = Box::pin(replica.watch(&client));
        tokio::select! { biased;
            result = &mut watch => panic!("unexpected idle watch: {result:?}"),
            () = std::future::ready(()) => {},
        }
        host.kill().await?;
        lifecycle.wait_for(|state| *state == Lifecycle::Disconnected).await?;
        client.close().await;
        assert!(watch.await.is_err());
        assert_eq!(client.lifecycle(), Lifecycle::Closed);
        // Shared endpoint ownership remains with the caller after cancellation.
        assert!(!client_endpoint.is_closed());
        client_endpoint.close().await;
        let mut restarted = Process::spawn("host", None)?;
        let address = serde_json::from_value(restarted.event().await?["address"].clone())?;
        let client_endpoint = endpoint(key()).await?;
        let client = Client::connect_on(client_endpoint.clone(), address).await?;
        attach(&client).await?;
        assert!(matches!(client.call(Request::Receipt { id: saved_id }).await?, Response::Input(InputStatus::Unknown)));
        client.call(Request::Claim).await?;
        let mut replica = Replica::new();
        replica.sync(&client).await?;
        input(&client, Uuid::new_v4(), b"report\n").await?;
        output(&mut replica, &client, "REPORT=0").await?;
        client.close().await;
        client_endpoint.close().await;
        restarted.kill().await?;
        println!("PASS abrupt_host_death cancelled_watch=true restart_has_no_process_or_receipt_continuity=true");
        Ok::<_, Box<dyn std::error::Error>>(())
    }).await??;
    Ok(())
}
