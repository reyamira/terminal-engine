use super::*;

#[tokio::test]
async fn partial_uploads_are_connection_scoped_and_disconnect_removes_them() {
    let root = tempfile::tempdir().unwrap();
    let files = Files::new(root.path().to_owned(), 32).unwrap();
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let request = |name: &str, offset, bytes: &[u8], finish| Request::Upload {
        name: name.into(),
        offset,
        bytes: bytes.to_vec(),
        finish,
    };
    files
        .call(first, request("same", 0, b"first", false))
        .await
        .unwrap();
    assert!(
        files
            .call(second, request("same", 5, b"stolen", true))
            .await
            .is_err()
    );
    files
        .call(second, request("same", 0, b"second", true))
        .await
        .unwrap();
    assert!(
        files
            .call(first, request("same", 5, b"tail", true))
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(root.path().join("same")).unwrap(), b"second");

    files
        .call(first, request("unfinished", 0, b"partial", false))
        .await
        .unwrap();
    files.disconnect(first).await;
    let names = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    assert_eq!(names, ["same"]);
    assert!(
        files
            .call(second, request("unfinished", 7, b"tail", true))
            .await
            .is_err()
    );
    files.disconnect(second).await;
}
