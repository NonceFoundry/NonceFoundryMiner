use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn refused_primary_reaches_backup_with_user_login() {
    check_login("VARV", "big1qn8m4xh5tdsgyekk59njcpczjr4ky75yxry0qxv");
}
#[test]
fn bi3_reaches_backup_with_user_login() {
    check_login("BI3", "bi31qehd42s7vgzf2e6lqfvxhh4y2scrx8xykm6mcde");
}
fn check_login(coin: &str, address: &str) {
    // Reserve a primary port and drop each connection before the handshake.
    let primary = TcpListener::bind("127.0.0.1:0").unwrap();
    let backup = TcpListener::bind("127.0.0.1:0").unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_noncefoundryminer"))
        .args([
            "--coin",
            coin,
            "--threads",
            "1",
            "--address",
            address,
            "--worker",
            "local",
            "-o",
            &primary.local_addr().unwrap().to_string(),
            "--backup-pool",
            &backup.local_addr().unwrap().to_string(),
            "--retries",
            "1",
            "--retry-pause",
            "1",
            "--seconds",
            "8",
        ])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(7);
    let accept = |listener: &TcpListener| {
        listener.set_nonblocking(true).unwrap();
        loop {
            if let Ok((socket, _)) = listener.accept() {
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                return socket;
            }
            assert!(Instant::now() < deadline, "pool connection timed out");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    drop(accept(&primary));
    drop(accept(&primary));
    let mut stream = BufReader::new(accept(&backup));
    let mut line = String::new();
    stream.read_line(&mut line).unwrap();
    assert!(line.contains("mining.subscribe"));
    writeln!(stream.get_mut(), r#"{{"id":1,"result":[[],"01020304",4]}}"#).unwrap();
    line.clear();
    stream.read_line(&mut line).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let request: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["method"], "mining.authorize");
    assert_eq!(request["params"][0], format!("{address}.local"));
}
