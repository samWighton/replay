use anyhow::Result;
use std::{
    os::unix::net::UnixDatagram,
    process::{Command, Stdio},
    time::Duration,
};

#[test]
fn cli_rejects_error_text_broken_json_and_wrong_acknowledgements() -> Result<()> {
    let session = tempfile::tempdir_in("/dev/shm")?;
    let socket = UnixDatagram::bind(session.path().join("control"))?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    for (verb, reply, success) in [
        ("status", "response too large", false),
        ("metrics", "{\"programme\":", false),
        ("status", r#"{"epoch":"\uD800"}"#, false),
        ("status", "{} trailing", false),
        ("metrics", "[]", false),
        ("stop", "accepted", false),
        ("stop", "stopping", true),
        ("status", "{\"epoch\":123}", true),
    ] {
        let child = Command::new(env!("CARGO_BIN_EXE_replay"))
            .env_remove("REPLAY_EXPECT_EPOCH")
            .arg(verb)
            .arg(session.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut packet = [0; 512];
        let (n, client) = socket.recv_from(&mut packet)?;
        assert_eq!(&packet[..n], verb.as_bytes());
        socket.send_to_addr(reply.as_bytes(), &client)?;
        let output = child.wait_with_output()?;
        assert_eq!(output.status.success(), success, "{verb}: {reply}");
        if success {
            assert_eq!(output.stdout, format!("{reply}\n").as_bytes());
        } else {
            assert!(output.stdout.is_empty() && !output.stderr.is_empty());
        }
    }
    Ok(())
}
