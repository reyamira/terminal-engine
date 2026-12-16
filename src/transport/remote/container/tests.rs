use super::*;

#[test]
fn container_values_cannot_add_runtime_options() {
    let mut target = Container::new(ContainerRuntime::Docker, "owned-container", "/bin/echo");
    target.user = Some("root --privileged".into());
    target.workdir = Some("/tmp/with spaces;literal".into());
    target.argv.extend([
        "$(printf injected)".into(),
        "--privileged".into(),
        "".into(),
    ]);
    let command = target.command().unwrap();
    let args = command
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect::<Vec<_>>();
    let boundary = args.iter().position(|arg| *arg == "--").unwrap();
    assert_eq!(
        &args[boundary + 1..],
        [
            "owned-container",
            "/bin/echo",
            "$(printf injected)",
            "--privileged",
            ""
        ]
    );
    assert!(args[..boundary].contains(&"--user=root --privileged"));
    assert!(args[..boundary].contains(&"--workdir=/tmp/with spaces;literal"));
    assert!(!args[..boundary].contains(&"--privileged"));
}

#[test]
fn rejects_container_option_injection_and_invalid_executables() {
    for container in ["--privileged", "name\n--user=root", "name;bad", ""] {
        let target = Container::new(ContainerRuntime::Podman, container, "/bin/sh");
        assert!(target.command().is_err(), "{container:?}");
    }
    let mut target = Container::new(ContainerRuntime::Podman, "owned", "");
    assert!(target.command().is_err());
    target.argv = vec!["/bin/echo".into(), "nul\0argument".into()];
    assert!(target.command().is_err());
    target.argv = vec!["/bin/sh".into()];
    target.workdir = Some("relative".into());
    assert!(target.command().is_err());
}

#[test]
#[ignore = "requires an owned local Docker container named by TEST_DOCKER_CONTAINER"]
fn local_docker_input_resize_exit() {
    let name = std::env::var("TEST_DOCKER_CONTAINER").unwrap();
    let mut target = Container::new(ContainerRuntime::Docker, name, "/bin/sh");
    target.argv = super::super::tests::interaction_argv();
    super::super::tests::exercise(target.spawn(SessionOptions::default()).unwrap());
}
