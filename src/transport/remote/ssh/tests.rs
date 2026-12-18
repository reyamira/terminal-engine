use super::*;

#[test]
fn remote_arguments_remain_literal_after_posix_shell_parsing() {
    let arguments = [
        "",
        "plain",
        "a'b",
        "two words",
        "$(printf injected)",
        "`printf injected`",
        "; exit 42",
        "line\nbreak",
        "--option",
    ];
    let mut target = Ssh::new("localhost");
    target.argv = ["/usr/bin/printf", "%s\\n"]
        .into_iter()
        .chain(arguments)
        .map(str::to_owned)
        .collect();
    let command = target.command().unwrap();
    let remote = command.get_args().last().unwrap();
    let output = Command::new("/bin/sh")
        .arg("-c")
        .arg(remote)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{}\n", arguments.join("\n"))
    );
}

#[test]
fn rejects_ssh_option_and_config_injection() {
    for host in [
        "-oProxyCommand=bad",
        "user@host",
        "ssh://host",
        "host\nProxyCommand bad",
        "host;bad",
        "",
    ] {
        assert!(Ssh::new(host).command().is_err(), "{host:?}");
    }
    let mut target = Ssh::new("::1");
    for user in ["-oProxyCommand=bad", "user\nHost *", "user@host", ""] {
        target.user = Some(user.into());
        assert!(target.command().is_err(), "{user:?}");
    }
    target.user = None;
    for path in ["relative", "/tmp/%h", "/tmp/${HOME}", "/tmp/file\nHost *"] {
        target.known_hosts_file = Some(path.into());
        assert!(target.command().is_err(), "{path:?}");
    }
    target.known_hosts_file = None;
    target.argv = vec!["-option".into()];
    assert!(target.command().is_err());
    target.argv = vec!["/bin/echo".into(), "nul\0argument".into()];
    assert!(target.command().is_err());
}

#[test]
fn trusted_client_policy_does_not_relax_host_authentication() {
    let mut target = Ssh::new("localhost");
    target.policy.config_file = Some("relative.conf".into());
    assert!(target.command().is_err());
    target.policy.config_file = Some("/trusted/client config".into());
    target.policy.interactive_auth = true;
    target.policy.forward_agent = true;
    target.policy.allow_configured_forwards = true;
    target.policy.connect_timeout_secs = 25;
    target.policy.connection_attempts = 3;
    let command = target.command().unwrap();
    for expected in [
        "/trusted/client config",
        "BatchMode=no",
        "ForwardAgent=yes",
        "ClearAllForwardings=no",
        "StrictHostKeyChecking=yes",
        "ConnectTimeout=25",
        "ConnectionAttempts=3",
    ] {
        assert!(command.get_args().any(|arg| arg == expected), "{expected}");
    }
    target.policy.connection_attempts = 0;
    assert!(target.command().is_err());
}

#[test]
#[ignore = "requires an isolated loopback sshd fixture and TEST_SSH_* paths"]
fn loopback_sshd_input_resize_exit_and_trust() {
    let mut target = Ssh::new("127.0.0.1");
    target.port = std::env::var("TEST_SSH_PORT").unwrap().parse().unwrap();
    target.user = Some(std::env::var("TEST_SSH_USER").unwrap());
    target.identity_file = Some(std::env::var_os("TEST_SSH_IDENTITY").unwrap().into());
    target.known_hosts_file = Some(std::env::var_os("TEST_SSH_KNOWN_HOSTS").unwrap().into());
    target.argv = super::super::tests::interaction_argv();
    super::super::tests::exercise(target.spawn(SessionOptions::default()).unwrap());

    // An empty trust file must fail without prompting or accepting the host key.
    let empty = tempfile::NamedTempFile::new().unwrap();
    target.known_hosts_file = Some(empty.path().to_owned());
    let mut rejected = target.spawn(SessionOptions::default()).unwrap();
    super::super::tests::wait_for_exit(&mut rejected);
    assert_eq!(rejected.info().exit_code, Some(255));
    assert!(
        rejected
            .screen_text()
            .unwrap()
            .contains("Host key verification failed")
    );
    assert_eq!(empty.as_file().metadata().unwrap().len(), 0);

    // A bad identity must also fail without an authentication prompt.
    target.known_hosts_file = Some(std::env::var_os("TEST_SSH_KNOWN_HOSTS").unwrap().into());
    target.identity_file = Some(empty.path().to_owned());
    let mut command = target.command().unwrap();
    command.env_remove("SSH_AUTH_SOCK");
    let mut rejected = Session::spawn_command(SessionOptions::default(), command).unwrap();
    super::super::tests::wait_for_exit(&mut rejected);
    assert_eq!(rejected.info().exit_code, Some(255));
    assert!(
        rejected
            .screen_text()
            .unwrap()
            .contains("Permission denied")
    );
}
