use std::{
    fs,
    net::{SocketAddr, TcpListener},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{ExitStatus, Output, Stdio},
    time::Duration,
};

use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    process::{Child, ChildStdout, Command},
    time::timeout,
};

const DEADLINE: Duration = Duration::from_secs(10);

pub struct Pem {
    pub certificate: String,
    pub key: String,
}

pub struct Fixture {
    pub root: tempfile::TempDir,
    pub state: PathBuf,
    ca: CertifiedIssuer<'static, KeyPair>,
    http: SocketAddr,
    https: SocketAddr,
    reservations: Option<[TcpListener; 2]>,
}

pub fn command(operation: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_terminal-engine-device"));
    command
        .args(["relay", "manage", operation])
        .kill_on_drop(true);
    command
}

pub async fn output(command: &mut Command) -> Output {
    timeout(DEADLINE, command.output())
        .await
        .expect("relay management CLI deadline")
        .expect("start relay management CLI")
}

pub async fn success(command: &mut Command) -> Value {
    let output = output(command).await;
    assert!(
        output.status.success(),
        "CLI failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).expect("single JSON result");
    assert!(result.is_object(), "CLI result must be an object: {result}");
    result
}

pub async fn failure(command: &mut Command) -> String {
    let output = output(command).await;
    assert!(
        !output.status.success(),
        "CLI unexpectedly succeeded: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let diagnostic = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!diagnostic.contains("BEGIN PRIVATE KEY"));
    diagnostic
}

pub fn endpoint(byte: u8) -> String {
    terminal_engine_remote::SecretKey::from_bytes(&[byte; 32])
        .public()
        .to_string()
}

pub fn read_json(path: impl AsRef<Path>) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

pub fn write_json(path: impl AsRef<Path>, value: Value) {
    private_file(path, serde_json::to_vec(&value).unwrap());
}

pub fn private_file(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) {
    fs::write(&path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

impl Fixture {
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("state");
        fs::create_dir(&state).unwrap();
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
        private_file(root.path().join("ca.crt"), ca.pem());
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        let https = TcpListener::bind("127.0.0.1:0").unwrap();
        Self {
            root,
            state,
            ca,
            http: http.local_addr().unwrap(),
            https: https.local_addr().unwrap(),
            reservations: Some([http, https]),
        }
    }

    pub fn certificate(&self, name: &str, expired: bool) -> Pem {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
        params.not_before = time::OffsetDateTime::from_unix_timestamp(946_684_800).unwrap();
        params.not_after = time::OffsetDateTime::from_unix_timestamp(if expired {
            978_307_200
        } else {
            4_102_444_800
        })
        .unwrap();
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        Pem {
            certificate: params.signed_by(&key, &self.ca).unwrap().pem(),
            key: key.serialize_pem(),
        }
    }

    pub fn command(&self, operation: &str) -> Command {
        let mut command = command(operation);
        command.arg(&self.state);
        command
    }

    pub fn renew(&self, pem: &Pem, offline: bool) -> Command {
        let certificate = self.root.path().join("replacement.crt");
        let key = self.root.path().join("replacement.key");
        private_file(&certificate, &pem.certificate);
        private_file(&key, &pem.key);
        let mut command = self.command("renew");
        command
            .arg("--certificate")
            .arg(certificate)
            .arg("--private-key")
            .arg(key);
        if offline {
            command.arg("--offline");
        }
        command
    }

    pub fn acme_or_renew(&self, pem: &Pem, offline: bool) -> Command {
        if rustix::process::geteuid().is_root() {
            return self.renew(pem, offline);
        }
        let lineage = self.root.path().join("lineage");
        fs::create_dir_all(&lineage).unwrap();
        private_file(lineage.join("fullchain.pem"), &pem.certificate);
        private_file(lineage.join("privkey.pem"), &pem.key);
        let mut command = self.command("acme");
        command.arg(lineage).env_remove("RELAY_OFFLINE");
        if offline {
            command.arg("--offline");
        }
        command
    }

    pub async fn stage(&self, pem: &Pem, approved: &[String]) -> String {
        private_file(self.root.path().join("source.crt"), &pem.certificate);
        private_file(self.root.path().join("source.key"), &pem.key);
        let config = self.root.path().join("source.json");
        write_json(
            &config,
            json!({
                "enabled": true,
                "http_bind": self.http,
                "https_bind": self.https,
                "certificate": "source.crt",
                "private_key": "source.key",
                "approved": approved,
            }),
        );
        let result = success(
            self.command("stage")
                .arg(config)
                .arg("--probe-url")
                .arg(format!("https://{}/healthz", self.https))
                .arg("--ca-file")
                .arg(self.root.path().join("ca.crt")),
        )
        .await;
        let id = result["release"].as_str().unwrap();
        assert_eq!(id.len(), 32);
        assert!(
            id.bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        );
        id.to_owned()
    }

    pub async fn bootstrap(&self, id: &str) {
        let report = success(self.command("bootstrap").arg(id)).await;
        assert_eq!(report, json!({"release": id, "offline": true}));
    }

    pub fn release(&self, id: &str) -> PathBuf {
        self.state.join("releases").join(id)
    }

    pub fn current(&self) -> String {
        let target = fs::read_link(self.state.join("current")).unwrap();
        assert_eq!(target.parent(), Some(Path::new("releases")));
        target.file_name().unwrap().to_str().unwrap().to_owned()
    }

    pub fn pending(&self, old: &str, new: &str) {
        write_json(
            self.state.join("pending.json"),
            json!({"old": old, "new": new}),
        );
    }

    pub fn release_ports(&mut self) {
        self.reservations.take();
    }

    pub async fn health(&self, release: &str, approved: usize) -> Value {
        let health = success(&mut self.command("health")).await;
        assert_eq!(health["release"], release);
        assert_eq!(health["healthy"], true);
        assert_eq!(health["running"], true);
        assert_eq!(health["approved_endpoints"], approved);
        health
    }

    pub async fn control(&self, request: Value) -> Value {
        timeout(DEADLINE, async {
            let mut stream = UnixStream::connect(self.state.join("control.sock"))
                .await
                .unwrap();
            let mut bytes = serde_json::to_vec(&request).unwrap();
            bytes.push(b'\n');
            stream.write_all(&bytes).await.unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).await.unwrap();
            serde_json::from_str(&line).unwrap()
        })
        .await
        .expect("legacy control protocol deadline")
    }
}

pub struct Running {
    child: Child,
    _stdout: BufReader<ChildStdout>,
}

impl Running {
    pub async fn start(fixture: &mut Fixture) -> Self {
        fixture.release_ports();
        let mut child = fixture
            .command("serve")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        timeout(DEADLINE, stdout.read_line(&mut line))
            .await
            .expect("supervisor ready deadline")
            .unwrap();
        let ready: Value = serde_json::from_str(&line).expect("supervisor startup JSON");
        assert_eq!(ready, json!({"ready": true, "release": fixture.current()}));
        Self {
            child,
            _stdout: stdout,
        }
    }

    pub async fn exited(&mut self) -> ExitStatus {
        timeout(DEADLINE, self.child.wait())
            .await
            .expect("supervisor exit deadline")
            .unwrap()
    }

    pub async fn stop(mut self) {
        let pid = rustix::process::Pid::from_raw(self.child.id().unwrap() as i32).unwrap();
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
        assert!(
            self.exited().await.success(),
            "supervisor graceful shutdown failed"
        );
    }
}
