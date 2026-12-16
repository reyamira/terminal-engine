use std::{collections::HashMap, fs, path::Path};

use terminal_engine_remote::{
    Access, CHUNK, Client, Files, Host, Network, Request, Response, SecretKey, Server,
};

async fn start(root: &Path, max_bytes: u64, access: Access) -> (Server, Client) {
    let secret = SecretKey::generate();
    let server = Server::bind(
        Network::direct(SecretKey::generate()),
        Host::new(Vec::new()).unwrap(),
        HashMap::from([(secret.public(), access)]),
        Some(Files::new(root.to_owned(), max_bytes).unwrap()),
    )
    .await
    .unwrap();
    let client = Client::connect(Network::direct(secret), server.addr())
        .await
        .unwrap();
    (server, client)
}

fn upload(name: &str, offset: u64, bytes: &[u8], finish: bool) -> Request {
    Request::Upload {
        name: name.into(),
        offset,
        bytes: bytes.to_vec(),
        finish,
    }
}

fn download(name: &str, offset: u64) -> Request {
    Request::Download {
        name: name.into(),
        offset,
    }
}

fn names(root: &Path) -> Vec<String> {
    let mut names = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[tokio::test]
async fn real_multichunk_and_empty_transfers_never_overwrite() {
    let shared = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let data = (0..CHUNK * 2 + 31)
        .map(|i| (i % 251) as u8)
        .collect::<Vec<_>>();
    let source = local.path().join("source");
    let destination = local.path().join("download");
    fs::write(&source, &data).unwrap();
    let (server, client) = start(shared.path(), data.len() as u64, Access::ALL).await;
    client.upload(&source, "payload").await.unwrap();
    assert_eq!(fs::read(shared.path().join("payload")).unwrap(), data);
    client.download("payload", &destination).await.unwrap();
    assert_eq!(fs::read(&destination).unwrap(), data);

    fs::write(&source, b"replacement").unwrap();
    assert!(client.upload(&source, "payload").await.is_err());
    assert_eq!(fs::read(shared.path().join("payload")).unwrap(), data);
    assert!(client.download("payload", &destination).await.is_err());
    assert_eq!(fs::read(&destination).unwrap(), data);
    let missing = local.path().join("missing");
    assert!(client.download("absent", &missing).await.is_err());
    assert!(!missing.exists());

    fs::write(&source, []).unwrap();
    client.upload(&source, "empty").await.unwrap();
    client.download("empty", &missing).await.unwrap();
    assert_eq!(fs::read(&missing).unwrap(), b"");
    assert_eq!(names(shared.path()), ["empty", "payload"]);
    assert_eq!(names(local.path()), ["download", "missing", "source"]);
    client.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn names_limits_offsets_and_disconnect_cleanup_are_enforced() {
    let shared = tempfile::tempdir().unwrap();
    let (server, client) = start(shared.path(), 8, Access::ALL).await;
    for name in [
        "",
        ".",
        "..",
        "../escape",
        "/escape",
        "a/b",
        "a\\b",
        "a\0b",
        ".terminal-engine-transfer-secret",
    ] {
        assert!(client.call(upload(name, 0, b"x", true)).await.is_err());
        assert!(client.call(download(name, 0)).await.is_err());
    }
    assert!(
        client
            .call(upload("too-big", 0, b"123456789", true))
            .await
            .is_err()
    );
    assert!(
        client
            .call(upload("too-wide", 0, &vec![0; CHUNK + 1], true))
            .await
            .is_err()
    );
    assert!(client.call(upload("absent", 1, b"x", true)).await.is_err());
    assert!(
        client
            .call(upload("overflow", u64::MAX, b"x", true))
            .await
            .is_err()
    );
    assert!(names(shared.path()).is_empty());

    assert!(matches!(
        client
            .call(upload("resume", 0, b"abc", false))
            .await
            .unwrap(),
        Response::Uploaded { offset: 3 }
    ));
    assert!(!shared.path().join("resume").exists());
    assert!(matches!(
        client
            .call(upload("resume", 3, b"def", true))
            .await
            .unwrap(),
        Response::Uploaded { offset: 6 }
    ));
    assert_eq!(fs::read(shared.path().join("resume")).unwrap(), b"abcdef");
    assert!(
        matches!(client.call(download("resume", 3)).await.unwrap(), Response::Chunk { offset: 3, bytes, eof: true } if bytes == b"def")
    );
    assert!(client.call(download("resume", 7)).await.is_err());

    client
        .call(upload("bad-offset", 0, b"a", false))
        .await
        .unwrap();
    assert!(
        client
            .call(upload("bad-offset", 0, b"b", true))
            .await
            .is_err()
    );
    assert_eq!(names(shared.path()), ["resume"]);
    client
        .call(upload("budget", 0, b"12345678", false))
        .await
        .unwrap();
    assert!(client.call(upload("other", 0, b"x", false)).await.is_err());
    client.close().await;
    server.shutdown().await;
    assert_eq!(names(shared.path()), ["resume"]);
}

#[tokio::test]
async fn files_require_separate_explicit_permission() {
    let shared = tempfile::tempdir().unwrap();
    fs::write(shared.path().join("private"), b"private").unwrap();
    let (server, client) = start(
        shared.path(),
        64,
        Access {
            write: true,
            history: true,
            files: false,
        },
    )
    .await;
    assert!(client.call(download("private", 0)).await.is_err());
    assert!(client.call(upload("new", 0, b"new", true)).await.is_err());
    assert_eq!(names(shared.path()), ["private"]);
    client.close().await;
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_special_files_and_root_replacement_cannot_escape() {
    use rustix::fs::{CWD, Mode, mkfifoat};
    use std::os::unix::fs::symlink;

    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("shared");
    let old_root = base.path().join("original");
    let outside = base.path().join("outside");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret"), b"secret").unwrap();
    symlink(outside.join("secret"), root.join("link")).unwrap();
    fs::create_dir(root.join("directory")).unwrap();
    mkfifoat(CWD, root.join("pipe"), Mode::RUSR | Mode::WUSR).unwrap();
    fs::write(root.join("regular"), b"regular").unwrap();
    let (server, client) = start(&root, 64, Access::ALL).await;
    for name in ["link", "directory", "pipe"] {
        assert!(client.call(download(name, 0)).await.is_err());
        assert!(
            client
                .call(upload(name, 0, b"changed", true))
                .await
                .is_err()
        );
    }
    assert!(
        client
            .upload(&root.join("link"), "copied-link")
            .await
            .is_err()
    );
    symlink(outside.join("secret"), outside.join("destination-link")).unwrap();
    assert!(
        client
            .download("regular", &outside.join("destination-link"))
            .await
            .is_err()
    );
    assert_eq!(fs::read(outside.join("secret")).unwrap(), b"secret");
    fs::rename(&root, &old_root).unwrap();
    symlink(&outside, &root).unwrap();
    assert!(Files::new(root.clone(), 64).is_err());
    assert!(client.call(download("secret", 0)).await.is_err());
    client
        .call(upload("anchored", 0, b"safe", true))
        .await
        .unwrap();
    assert_eq!(fs::read(old_root.join("anchored")).unwrap(), b"safe");
    assert!(!outside.join("anchored").exists());
    client.close().await;
    server.shutdown().await;
}
