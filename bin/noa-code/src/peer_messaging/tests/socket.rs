use super::*;

#[test]
fn inbox_falls_back_when_the_primary_path_exceeds_the_socket_address_limit() {
    let root = noa_code_tools::private_tempdir_in(Path::new("/tmp")).unwrap();
    let temporary = root.path().join("x".repeat(120));
    DirBuilder::new().mode(0o700).create(&temporary).unwrap();
    let fallback = root.path().join("fallback");
    let (directory, address) = bind_inbox_socket(
        &temporary,
        &fallback,
        noa_code_core::effective_uid(),
        |path| SocketAddr::from_pathname(path),
    )
    .unwrap();
    assert_eq!(
        directory.path().parent(),
        Some(fallback.canonicalize().unwrap().as_path())
    );
    assert_eq!(
        address.as_pathname(),
        Some(directory.path().join("peer.sock").as_path())
    );
    assert_eq!(fs::metadata(&fallback).unwrap().mode() & 0o777, 0o700);
    assert_eq!(
        fs::metadata(directory.path()).unwrap().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read_dir(&temporary).unwrap().count(), 0);
    drop(directory);
    assert_eq!(fs::read_dir(fallback).unwrap().count(), 0);
}

#[test]
fn inbox_rejects_a_writable_ancestor_and_a_symlinked_fallback() {
    let root = noa_code_tools::private_tempdir_in(Path::new("/tmp")).unwrap();
    let shared = root.path().join("shared");
    let temporary = shared.join("temp");
    fs::create_dir_all(&temporary).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
    let target = root.path().join("target");
    DirBuilder::new().mode(0o700).create(&target).unwrap();
    let fallback = root.path().join("fallback");
    std::os::unix::fs::symlink(&target, &fallback).unwrap();

    let result = bind_inbox_socket(
        &temporary,
        &fallback,
        noa_code_core::effective_uid(),
        |_| -> io::Result<()> {
            panic!("Rejected socket paths must not reach the binder");
        },
    );
    let error = result.expect_err("both socket directories are unsafe");
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(error.to_string().contains("Unsafe socket directory"));
    assert!(
        error
            .to_string()
            .contains("Fallback socket directory must be private")
    );
    assert_eq!(fallback.read_link().unwrap(), target);
}

#[tokio::test]
async fn receives_plain_newline_framed_socket_messages() {
    let dir = noa_code_tools::tempdir().unwrap();
    let receiver = open(dir.path(), "receiver", Some(Inbound::Accept));
    let mut line = BufReader::new(
        &b"{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"from a script\"}}\n"[..],
    );
    receiver
        .receive_frame(read_frame(&mut line).await.unwrap(), false)
        .unwrap();
    assert!(receiver.pending());
    assert_eq!(receiver.take(MAX_ACCEPTED).len(), 1);
    assert!(
        receiver
            .receive_frame(json!({"type":"permission_response","approved":true}), false)
            .is_err()
    );
    assert!(read_frame(&mut BufReader::new(&b"{}"[..])).await.is_err());
}

#[tokio::test]
async fn authenticated_socket_messages_from_own_processes_still_obey_explicit_policy() {
    let dir = noa_code_tools::tempdir().unwrap();
    let receiver = open(dir.path(), "receiver", None);
    receiver
        .rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    let hold = open(dir.path(), "hold", Some(Inbound::Hold));
    let refuse = open(dir.path(), "refuse", Some(Inbound::Refuse));
    let contact = PeerSocket::new(dir.path().join("peer.sock"), "synthetic-token".into());
    let valid = b"{\"type\":\"auth\",\"token\":\"synthetic-token\"}\n{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Result from a local hook.\"}}\n";
    let invalid = b"{\"type\":\"auth\",\"token\":\"wrong\"}\n";
    let mut reader = BufReader::new(&valid[..]);
    let (frame, authenticated) = read_socket_message(&mut reader, &contact).await.unwrap();
    assert!(authenticated);
    receiver
        .receive_frame(frame.clone(), authenticated)
        .unwrap();
    hold.receive_frame(frame.clone(), authenticated).unwrap();
    refuse.receive_frame(frame, authenticated).unwrap();
    assert_eq!(receiver.take(MAX_ACCEPTED).len(), 1);
    assert_eq!(
        hold.held_activity(false).unwrap().0,
        ["Message from local process held by this session's inbound policy."]
    );
    assert!(hold.take(MAX_ACCEPTED).is_empty());
    assert!(!refuse.pending());
    assert_eq!(
        read_socket_message(&mut BufReader::new(&invalid[..]), &contact)
            .await
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
}
