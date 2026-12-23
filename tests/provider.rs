use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::{Command, Stdio},
};
use tempfile::tempdir;

#[test]
fn bridges_frames_and_fails_pending_actions_on_disconnect() {
    let dir = tempdir().unwrap();
    let socket = UnixListener::bind(dir.path().join("ipc.sock")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_omniwm-connect"))
        .env("OMNIWM_CONNECT_HOME", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(Result::unwrap);
    let mut stream = BufReader::new(socket.accept().unwrap().0);
    assert_eq!(output.next().unwrap(), r#"["state","connected",true]"#);
    let state = r#"["state","devices",[{"battery":84}]]"#;
    writeln!(stream.get_mut(), "{state}").unwrap();
    assert_eq!(output.next().unwrap(), state);
    let mut line = String::new();
    let action = r#"["action","r42","ring",{"device":"test"}]"#;
    writeln!(stdin, "{action}").unwrap();
    stream.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), action);
    let response = r#"["result","r42",true,true]"#;
    writeln!(stream.get_mut(), "{response}").unwrap();
    assert_eq!(output.next().unwrap(), response);
    writeln!(stdin, r#"["action","r43","status",{{}}]"#).unwrap();
    stream.read_line(&mut line).unwrap();
    drop(stream);
    assert_eq!(
        output.next().unwrap(),
        r#"["result","r43",false,"connection lost"]"#
    );
    assert_eq!(output.next().unwrap(), r#"["state","connected",false]"#);
    assert_eq!(output.next().unwrap(), r#"["state","devices",[]]"#);
    assert_eq!(output.next().unwrap(), r#"["state","notifications",[]]"#);
    let _next = socket.accept().unwrap();
    assert_eq!(output.next().unwrap(), r#"["state","connected",true]"#);
    drop(stdin);
    assert!(child.wait().unwrap().success());
}
